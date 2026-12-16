//! Build script: embeds the app icon in the Windows executable (resource id 1,
//! which GPUI uses for the window and taskbar icon).

fn main() {
    println!("cargo:rerun-if-changed=assets/peepochat.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon_with_id("assets/peepochat.ico", "1");
        if let Err(err) = res.compile() {
            // Not fatal: the app runs fine with the default icon.
            println!("cargo:warning=could not embed the app icon: {err}");
        }
    }
}
