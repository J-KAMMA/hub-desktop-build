use std::{env, fs, path::{Path, PathBuf}};

fn main() {
    for source in ["../scripts/build-content-share.mjs", "../../hub/lib/content-share.ts", "../../hub/lib/social-post-limits.ts", "../../hub/lib/research-workspace.ts"] { println!("cargo:rerun-if-changed={source}"); }
    assert!(std::process::Command::new("node").arg("../scripts/build-content-share.mjs").status().expect("bundle public share reference").success(), "public share reference bundle failed");
    for source in ["../scripts/build-thread-reader.mjs", "../ui/thread-reader.src.mjs", "../../hub/lib/thread-search.ts", "../../hub/lib/thread-tree.ts", "../../hub/lib/spotlight-posts.ts", "../../hub/lib/thread-knowledge.ts"] {
        println!("cargo:rerun-if-changed={source}");
    }
    let bundle = std::process::Command::new("node")
        .arg("../scripts/build-thread-reader.mjs")
        .status().expect("bundle the shared Web thread reader");
    assert!(bundle.success(), "shared Web thread reader bundle failed");
    let peer_source="../../hub/lib/hub-peer-catalog.mjs";
    println!("cargo:rerun-if-changed={peer_source}");
    let bytes=std::fs::read(peer_source).expect("shared public post transport");
    let target="../ui/hub-peer-catalog.mjs";
    if std::fs::read(target).ok().as_deref()!=Some(bytes.as_slice()) {
        std::fs::write(target,bytes).expect("bundle public post transport");
    }
    for source in ["../scripts/build-research-git-import.mjs", "../../hub/lib/research-git-import.ts", "../../hub/lib/research-git-application.ts", "../../hub/lib/research-git-browse.ts", "../../hub/lib/research-git-proposals.ts"] {
        println!("cargo:rerun-if-changed={source}");
    }
    let import_contract = std::process::Command::new("node")
        .arg("../scripts/build-research-git-import.mjs")
        .status().expect("bundle the shared Git import contract");
    assert!(import_contract.success(), "shared Git import contract bundle failed");
    for source in ["../scripts/build-external-media-contract.mjs", "../../hub/lib/video-source.ts", "../../hub/lib/video-context.ts", "../../hub/lib/music-source.ts"] {
        println!("cargo:rerun-if-changed={source}");
    }
    let media_contract = std::process::Command::new("node")
        .arg("../scripts/build-external-media-contract.mjs")
        .status().expect("bundle the shared external media contract");
    assert!(media_contract.success(), "shared external media contract bundle failed");
    for source in ["../vendor/browser-reader/build-reader-extract.mjs", "../vendor/browser-reader/reader-extract.src.mjs"] {
        println!("cargo:rerun-if-changed={source}");
    }
    let reader = std::process::Command::new("node")
        .arg("../vendor/browser-reader/build-reader-extract.mjs")
        .status().expect("bundle the fixed Reader extractor");
    assert!(reader.success(), "fixed Reader extractor bundle failed");
    for source in ["../scripts/build-research-public-package.mjs", "../../hub/lib/research-fork-package.ts", "../../hub/lib/hub-network-client.ts"] {
        println!("cargo:rerun-if-changed={source}");
    }
    let public_package = std::process::Command::new("node")
        .arg("../scripts/build-research-public-package.mjs")
        .status().expect("bundle the shared public research package contract");
    assert!(public_package.success(), "shared public research package contract bundle failed");
    stage_ui_without_dex();
    tauri_build::build();
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Tests link native handlers too; TaskDialogIndirect needs v6 controls.
        // rustc-link-arg-tests does not cover the --lib unittest target, so the
        // universal form is required. Without /MANIFEST:EMBED the generated
        // manifest lands as <exe>.manifest beside the binary: test binaries
        // (which have no embedded manifest) pick it up, while bins keep the
        // manifest tauri-build embeds via resource.lib and ignore the file.
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
}

/// File names that exist only for DEX (RealDEX swap and bridge). Keep in step with `scripts/dex-files.mjs`.
const DEX_FILE_PREFIXES: [&str; 4] = ["realdex", "rail-swap", "swap-view", "swap-nav"];

fn copy_without_dex(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if DEX_FILE_PREFIXES.iter().any(|prefix| name.to_string_lossy().starts_with(prefix)) {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type()?.is_dir() {
            copy_without_dex(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// DEX is development-only (2026-12-12, owner decision). Without the Cargo feature `dex` the window assets are embedded from a
/// copy of `ui/` that has no DEX file (realdex*.mjs, realdex-hosts.json, rail-swap*, swap-view*): a public binary does not
/// carry the swap code at all, instead of hiding it. The copy replaces `build.frontendDist` for both tauri-build and the
/// `generate_context!` macro (which only sees `TAURI_CONFIG` through `cargo:rustc-env`), merged over any config the CLI passed.
fn stage_ui_without_dex() {
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_DEX");
    if env::var_os("CARGO_FEATURE_DEX").is_some() {
        return;
    }
    println!("cargo:rerun-if-changed=../ui");
    let staged = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR")).join("ui-without-dex");
    let _ = fs::remove_dir_all(&staged);
    copy_without_dex(Path::new("../ui"), &staged).expect("stage the window assets without DEX");
    let mut config: serde_json::Value = match env::var("TAURI_CONFIG") {
        Ok(text) => serde_json::from_str(&text).expect("TAURI_CONFIG is JSON"),
        Err(_) => serde_json::json!({}),
    };
    if !config.is_object() {
        config = serde_json::json!({});
    }
    let build = config.as_object_mut().expect("object").entry("build").or_insert_with(|| serde_json::json!({}));
    if !build.is_object() {
        *build = serde_json::json!({});
    }
    build["frontendDist"] = serde_json::Value::String(staged.to_string_lossy().into_owned());
    let text = config.to_string();
    env::set_var("TAURI_CONFIG", &text);
    println!("cargo:rustc-env=TAURI_CONFIG={text}");
}
