//! Picture-in-picture and a screenshot of the visible page to the clipboard, for the shown tab only.
//! Both run a fixed DevTools call; nothing from the page is read except the PNG and a one-word result.
use super::*;

const PIP_EXPRESSION: &str = "(()=>{try{if(document.pictureInPictureElement){document.exitPictureInPicture();return 'off'}const v=[...document.querySelectorAll('video')].filter(v=>v.readyState>0&&!v.disablePictureInPicture&&v.clientWidth>0).sort((a,b)=>b.clientWidth*b.clientHeight-a.clientWidth*a.clientHeight)[0];if(!v)return 'none';v.requestPictureInPicture().catch(()=>{});return 'on'}catch(e){return 'none'}})()";
/// The PNG a capture may return, base64 included. Larger pages are refused rather than truncated.
const MAX_PNG_BASE64: usize = 48 * 1024 * 1024;

#[cfg(windows)]
async fn devtools_call(app: &AppHandle, method: &'static str, params: String) -> Result<String, String> {
    let (tx, rx) = tokio::sync::oneshot::channel::<Result<String, ()>>();
    let tx = Arc::new(Mutex::new(Some(tx)));
    with_active_core(app, move |core| unsafe {
        use webview2_com::CallDevToolsProtocolMethodCompletedHandler;
        use windows_core::HSTRING;
        let done = tx.clone();
        let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |result, json| {
            if let Some(sender) = done.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = sender.send(result.map(|_| json).map_err(|_| ()));
            }
            Ok(())
        }));
        if core.CallDevToolsProtocolMethod(&HSTRING::from(method), &HSTRING::from(params), &handler).is_err() {
            if let Some(sender) = tx.lock().unwrap_or_else(|e| e.into_inner()).take() { let _ = sender.send(Err(())); }
        }
    })?;
    let answer = tokio::time::timeout(Duration::from_secs(10), rx).await;
    answer.map_err(|_| "browser_capture_unavailable")?.map_err(|_| "browser_capture_unavailable")?.map_err(|_| "browser_capture_unavailable".to_owned())
}

/// Toggles picture-in-picture for the largest video on the shown page. Returns "on", "off" or "none".
#[tauri::command]
pub async fn browser_picture_in_picture(app: AppHandle, webview: tauri::Webview) -> Result<String, String> {
    browser_media_guard(&webview)?;
    #[cfg(windows)]
    {
        let params = serde_json::json!({ "expression": PIP_EXPRESSION, "userGesture": true, "returnByValue": true }).to_string();
        let json = devtools_call(&app, "Runtime.evaluate", params).await?;
        Ok(pip_result(&json).to_owned())
    }
    #[cfg(not(windows))]
    { let _ = app; Err("browser_capture_unavailable".to_owned()) }
}

fn pip_result(json: &str) -> &'static str {
    let value: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    match value.pointer("/result/value").and_then(|v| v.as_str()) { Some("on") => "on", Some("off") => "off", _ => "none" }
}

/// Copies the visible part of the shown page to the clipboard as PNG and bitmap.
#[tauri::command]
pub async fn browser_copy_screenshot(app: AppHandle, webview: tauri::Webview) -> Result<(), String> {
    browser_media_guard(&webview)?;
    #[cfg(windows)]
    {
        let json = devtools_call(&app, "Page.captureScreenshot", r#"{"format":"png"}"#.to_owned()).await?;
        let png = screenshot_png(&json)?;
        let dib = png_to_dib(&png)?;
        tauri::async_runtime::spawn_blocking(move || clipboard::put(&png, &dib)).await.map_err(|_| "browser_clipboard_failed")?
    }
    #[cfg(not(windows))]
    { let _ = app; Err("browser_capture_unavailable".to_owned()) }
}

fn screenshot_png(json: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    if json.len() > MAX_PNG_BASE64 + 64 { return Err("browser_capture_too_large".into()); }
    let value: serde_json::Value = serde_json::from_str(json).map_err(|_| "browser_capture_unavailable")?;
    let data = value.get("data").and_then(|v| v.as_str()).ok_or("browser_capture_unavailable")?;
    let png = base64::engine::general_purpose::STANDARD.decode(data).map_err(|_| "browser_capture_unavailable")?;
    if !png.starts_with(b"\x89PNG\r\n\x1a\n") { return Err("browser_capture_unavailable".into()); }
    Ok(png)
}

/// 32-bit bottom-up CF_DIB (BITMAPINFOHEADER + BGRA rows) for apps that do not take PNG.
fn png_to_dib(png: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().map_err(|_| "browser_capture_unavailable")?;
    let (w, h) = (reader.info().width as usize, reader.info().height as usize);
    if w == 0 || h == 0 || w > 16384 || h > 16384 { return Err("browser_capture_too_large".into()); }
    let mut buf = vec![0; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buf).map_err(|_| "browser_capture_unavailable")?;
    let channels = match frame.color_type { png::ColorType::Rgba => 4, png::ColorType::Rgb => 3, png::ColorType::GrayscaleAlpha => 2, png::ColorType::Grayscale => 1, _ => return Err("browser_capture_unavailable".into()) };
    let stride = frame.line_size;
    let mut out = Vec::with_capacity(40 + w * h * 4);
    let header: [i32; 3] = [40, w as i32, h as i32];
    for v in header { out.extend_from_slice(&v.to_le_bytes()); }
    out.extend_from_slice(&1u16.to_le_bytes()); out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]); // BI_RGB, size 0, resolution, palette
    for row in (0..h).rev() {
        let line = &buf[row * stride..row * stride + w * channels];
        for px in line.chunks_exact(channels) {
            let (r, g, b, a) = match channels { 4 => (px[0], px[1], px[2], px[3]), 3 => (px[0], px[1], px[2], 255), 2 => (px[0], px[0], px[0], px[1]), _ => (px[0], px[0], px[0], 255) };
            out.extend_from_slice(&[b, g, r, a]);
        }
    }
    Ok(out)
}

#[cfg(windows)]
mod clipboard {
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData};
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_DIB: u32 = 8;
    unsafe fn global(bytes: &[u8]) -> Option<*mut core::ffi::c_void> {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if handle.is_null() { return None; }
        let target = GlobalLock(handle) as *mut u8;
        if target.is_null() { GlobalFree(handle); return None; }
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        GlobalUnlock(handle);
        Some(handle)
    }
    pub(super) fn put(png: &[u8], dib: &[u8]) -> Result<(), String> {
        unsafe {
            let mut opened = false;
            for _ in 0..10 { if OpenClipboard(core::ptr::null_mut()) != 0 { opened = true; break; } std::thread::sleep(std::time::Duration::from_millis(20)); }
            if !opened { return Err("browser_clipboard_failed".into()); }
            let name: Vec<u16> = "PNG\0".encode_utf16().collect();
            let png_format = RegisterClipboardFormatW(name.as_ptr());
            let mut ok = EmptyClipboard() != 0;
            for (format, bytes) in [(CF_DIB, dib), (png_format, png)] {
                if !ok || format == 0 { continue; }
                match global(bytes) {
                    Some(handle) => if SetClipboardData(format, handle).is_null() { GlobalFree(handle); ok = format != CF_DIB; },
                    None => ok = false,
                }
            }
            CloseClipboard();
            if ok { Ok(()) } else { Err("browser_clipboard_failed".into()) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pip_result_is_one_of_three_words() {
        assert_eq!(pip_result(r#"{"result":{"type":"string","value":"on"}}"#), "on");
        assert_eq!(pip_result(r#"{"result":{"type":"string","value":"off"}}"#), "off");
        assert_eq!(pip_result(r#"{"result":{"type":"string","value":"<script>"}}"#), "none");
        assert_eq!(pip_result("not json"), "none");
    }
    #[test]
    fn screenshot_accepts_only_png_and_converts_to_bottom_up_bgra() {
        use base64::Engine;
        let mut png = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut png, 2, 2);
            enc.set_color(png::ColorType::Rgba); enc.set_depth(png::BitDepth::Eight);
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 10, 11, 12, 128]).unwrap();
        }
        let json = format!(r#"{{"data":"{}"}}"#, base64::engine::general_purpose::STANDARD.encode(&png));
        let decoded = screenshot_png(&json).unwrap();
        let dib = png_to_dib(&decoded).unwrap();
        assert_eq!(dib.len(), 40 + 16);
        assert_eq!(&dib[40..44], &[9, 8, 7, 255]); // bottom row first, BGRA
        assert_eq!(&dib[48..52], &[3, 2, 1, 255]);
        let not_png = format!(r#"{{"data":"{}"}}"#, base64::engine::general_purpose::STANDARD.encode(b"GIF89a"));
        assert!(screenshot_png(&not_png).is_err());
        assert!(screenshot_png("{}").is_err());
    }
}
