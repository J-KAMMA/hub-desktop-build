//! Native window (system) menu for the frameless main window: right-click on the
//! drag area and Alt+Space show the same menu a standard Windows title bar has.

#[cfg(windows)]
fn show(window: &tauri::Window, x: i32, y: i32) -> Result<(), String> {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMenu, PostMessageW, SetForegroundWindow, TrackPopupMenu, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_SYSCOMMAND,
    };
    let hwnd = window.hwnd().map_err(|_| "window_handle_unavailable")?.0 as windows_sys::Win32::Foundation::HWND;
    // SAFETY: the handle belongs to this live window; the menu is owned by the system and not freed here.
    unsafe {
        let menu = GetSystemMenu(hwnd, 0);
        if menu.is_null() { return Err("system_menu_unavailable".into()); }
        SetForegroundWindow(hwnd);
        let command = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, hwnd, std::ptr::null());
        if command != 0 { PostMessageW(hwnd, WM_SYSCOMMAND, command as usize, 0); }
    }
    Ok(())
}

#[cfg(not(windows))]
fn show(_window: &tauri::Window, _x: i32, _y: i32) -> Result<(), String> { Ok(()) }

/// `x`/`y` are physical screen pixels (the page sends screenX/screenY scaled by devicePixelRatio).
#[tauri::command]
pub fn window_system_menu(window: tauri::Window, x: i32, y: i32) -> Result<(), String> {
    if window.label() != "main" { return Err("system_menu_main_only".into()); }
    show(&window, x, y)
}
