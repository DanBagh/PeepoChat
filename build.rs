//! Build script:
//! * bakes the app's developer credentials (`PEEPOCHAT_*`) into the binary,
//!   from the environment or from `.env` at the repo root (see `.env.example`);
//! * embeds the app icon in the Windows executable (resource id 1, which GPUI
//!   uses for the window and taskbar icon) and the name Windows shows for it.

const KEYS: [&str; 6] = [
    "PEEPOCHAT_TWITCH_CLIENT_ID",
    "PEEPOCHAT_KICK_CLIENT_ID",
    "PEEPOCHAT_KICK_CLIENT_SECRET",
    "PEEPOCHAT_YOUTUBE_API_KEY",
    "PEEPOCHAT_GOOGLE_CLIENT_ID",
    "PEEPOCHAT_GOOGLE_CLIENT_SECRET",
];

fn main() {
    // Release builds get their version from the tag (see .github/workflows/release.yml).
    println!("cargo:rerun-if-env-changed=PEEPOCHAT_VERSION");
    credentials();
    icon();
}

/// `.env` is plain `KEY=value` lines; `#` starts a comment and values may be
/// quoted. A variable already set in the environment wins over the file.
fn credentials() {
    for key in KEYS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let path = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default()).join(".env");
    // Watching a file that doesn't exist would rerun this script on every build.
    if !path.exists() {
        return;
    }
    println!("cargo:rerun-if-changed=.env");
    let Ok(text) = std::fs::read_to_string(&path) else {
        println!("cargo:warning=could not read .env");
        return;
    };
    let wasm = std::env::var("CARGO_CFG_TARGET_FAMILY").is_ok_and(|f| f.split(',').any(|f| f == "wasm"));
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if !KEYS.contains(&key) || value.is_empty() {
            continue;
        }
        // The browser build is public: only client ids go into the wasm.
        if wasm && !key.ends_with("_CLIENT_ID") {
            continue;
        }
        if std::env::var(key).is_ok_and(|v| !v.is_empty()) {
            continue;
        }
        println!("cargo:rustc-env={key}={value}");
    }
}

fn icon() {
    println!("cargo:rerun-if-changed=assets/peepochat.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/peepochat.ico", "1");
        // The name Windows shows for the app (taskbar, Task Manager, "Open with").
        res.set("FileDescription", "PeepoChat");
        res.set("ProductName", "PeepoChat");
        res.set("CompanyName", "PeepoChat");
        res.set("LegalCopyright", "Copyright Dan. PolyForm Noncommercial License 1.0.0");
        if let Err(err) = res.compile() {
            // Not fatal: the app runs fine with the default icon.
            println!("cargo:warning=could not embed the app icon: {err}");
        }
    }
}
