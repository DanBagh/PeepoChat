//! Updates from GitHub Releases.
//!
//! The app asks GitHub for its releases shortly after starting and then once an hour. A release tagged `vX.Y.Z` is a stable release; one tagged `vX.Y.Z-preview.N` is a preview, offered only to people who opted into previews (or who run a preview build). When a newer one exists, the title bar shows an update button; installing downloads the archive for this platform, puts its executable (on macOS, the whole app) in place of the running one, and the next start runs the new version. Nothing restarts without being asked.
//!
//! GitHub can't push to clients, and an hourly request per running app is far below its limit of 60 an hour for each address, so a poll is enough here.

use std::sync::OnceLock;
use std::time::Duration;

use parking_lot::RwLock;
use serde::Deserialize;

/// Where releases are published.
pub const REPO: &str = "DanBagh/PeepoChat";
/// The releases page, for platforms that update by hand.
pub const RELEASES_PAGE: &str = "https://github.com/DanBagh/PeepoChat/releases";
const CHECK_EVERY: Duration = Duration::from_secs(60 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(15);

/// This build's version: the release tag it was built from, or the crate version for local builds.
pub fn current() -> &'static str {
    option_env!("PEEPOCHAT_VERSION").filter(|v| !v.is_empty()).unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Whether this build came from a preview tag.
pub fn is_preview_build() -> bool {
    current().contains("-preview")
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    /// Nothing newer (or not checked yet).
    UpToDate,
    /// A newer release for this platform.
    Available(Release),
    /// Downloading it.
    Installing(Release),
    /// In place; runs after a restart.
    Ready(Release),
    /// Installing failed; the release page still works.
    Failed(Release, String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// Version without the leading `v`.
    pub version: String,
    pub preview: bool,
    pub page: String,
    /// Archive for this platform, if the release has one.
    pub asset: Option<String>,
    /// What changed, as groups of lines.
    pub notes: Vec<(String, Vec<String>)>,
}

fn state() -> &'static RwLock<State> {
    static S: OnceLock<RwLock<State>> = OnceLock::new();
    S.get_or_init(|| RwLock::new(State::UpToDate))
}

pub fn current_state() -> State {
    state().read().clone()
}

/// Local development builds don't check, so a release never replaces a build you're working on. Set `PEEPOCHAT_UPDATE_CHECK=1` to try it anyway.
///
/// The browser build never checks: reloading the page is its update.
fn checks_enabled() -> bool {
    if cfg!(target_family = "wasm") {
        return false;
    }
    !cfg!(debug_assertions) || std::env::var("PEEPOCHAT_UPDATE_CHECK").is_ok_and(|v| v == "1")
}

/// Start checking in the background: shortly after start, then every hour.
pub fn start() {
    if !checks_enabled() {
        return;
    }
    crate::rt::spawn(async {
        crate::rt::sleep(FIRST_CHECK_AFTER).await;
        loop {
            if let Err(e) = check().await {
                log::info!("update check failed: {e:#}");
            }
            crate::rt::sleep(CHECK_EVERY).await;
        }
    });
}

/// Check now (Settings > About). Returns the state afterwards.
pub async fn check() -> anyhow::Result<State> {
    let previews = crate::config::config().read().settings.preview_updates || is_preview_build();
    let releases: Vec<GhRelease> = crate::rt::http()
        .get(format!("https://api.github.com/repos/{REPO}/releases?per_page=30"))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", "PeepoChat")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let newest = releases
        .into_iter()
        .filter(|r| !r.draft && (previews || !r.prerelease))
        .filter_map(|r| Some((semver::Version::parse(r.tag_name.trim_start_matches('v')).ok()?, r)))
        .max_by(|a, b| a.0.cmp(&b.0));
    let mine = semver::Version::parse(current()).unwrap_or_else(|_| semver::Version::new(0, 0, 0));
    let next = match newest {
        // By version order alone: a test build (`0.1.0-preview.1+dev.12`) is the release it came after.
        Some((v, r)) if v.cmp_precedence(&mine).is_gt() => State::Available(Release {
            version: v.to_string(),
            preview: r.prerelease,
            page: r.html_url,
            notes: crate::changelog::notes(r.body.as_deref().unwrap_or_default()),
            asset: r.assets.into_iter().find(|a| a.name == asset_name()).map(|a| a.browser_download_url),
        }),
        _ => State::UpToDate,
    };
    {
        let mut s = state().write();
        // Don't drop an update that is installing or installed.
        if !matches!(*s, State::Installing(_) | State::Ready(_)) {
            *s = next;
        }
    }
    crate::rt::request_redraw();
    Ok(current_state())
}

/// The release archive built for this platform (see `.github/workflows/release.yml`).
pub fn asset_name() -> &'static str {
    if cfg!(target_os = "windows") {
        "peepochat-windows-x86_64.zip"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "peepochat-macos-aarch64.zip"
    } else if cfg!(target_os = "macos") {
        "peepochat-macos-x86_64.zip"
    } else {
        "peepochat-linux-x86_64.tar.gz"
    }
}

/// Download the available update and put it in place of the running executable.
pub fn install() {
    let release = match current_state() {
        State::Available(r) | State::Failed(r, _) => r,
        _ => return,
    };
    let Some(url) = release.asset.clone() else {
        crate::rt::open_url(&release.page);
        return;
    };
    *state().write() = State::Installing(release.clone());
    crate::rt::request_redraw();
    crate::rt::spawn(async move {
        let result = async {
            let bytes = crate::rt::http().get(&url).header("User-Agent", "PeepoChat").send().await?.error_for_status()?.bytes().await?;
            crate::rt::spawn_blocking(move || replace_with(&bytes)).await?
        }
        .await;
        *state().write() = match result {
            Ok(()) => State::Ready(release),
            Err(e) => {
                log::warn!("update failed: {e:#}");
                State::Failed(release, format!("{e:#}"))
            }
        };
        crate::rt::request_redraw();
    });
}

/// Reload the page (the browser build).
#[cfg(target_family = "wasm")]
pub fn restart(_cx: &mut gpui_kit::App) {
    crate::config::save();
    if let Some(w) = web_sys::window() {
        let _ = w.location().reload();
    }
}

/// Start the installed version and quit this one.
#[cfg(not(target_family = "wasm"))]
pub fn restart(cx: &mut gpui_kit::App) {
    #[cfg(target_os = "macos")]
    let started = mac::INSTALLED.get().is_some_and(|app| std::process::Command::new("/usr/bin/open").arg("-n").arg(app).spawn().is_ok());
    #[cfg(not(target_os = "macos"))]
    let started = false;
    if !started {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe).spawn();
        }
    }
    crate::config::save();
    cx.quit();
}

/// The executable in the archive: `peepochat.exe` on Windows, `peepochat` elsewhere (on macOS inside `PeepoChat.app/Contents/MacOS/`).
fn binary_name() -> &'static str {
    if cfg!(windows) { "peepochat.exe" } else { "peepochat" }
}

#[cfg(target_family = "wasm")]
fn replace_with(_archive: &[u8]) -> anyhow::Result<()> {
    anyhow::bail!("the browser version updates when the page reloads")
}

#[cfg(not(target_family = "wasm"))]
fn replace_with(archive: &[u8]) -> anyhow::Result<()> {
    // On macOS the whole app is swapped, so its signature and Info.plist match the new executable.
    #[cfg(target_os = "macos")]
    if mac::bundle().is_some() {
        let app = mac::replace_bundle(archive)?;
        let _ = mac::INSTALLED.set(app);
        return Ok(());
    }
    let binary = extract(archive)?;
    let dir = std::env::temp_dir().join("peepochat-update");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(binary_name());
    std::fs::write(&path, &binary)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    self_replace::self_replace(&path)?;
    let _ = std::fs::remove_file(&path);
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn extract(archive: &[u8]) -> anyhow::Result<Vec<u8>> {
    use std::io::Read;
    let name = binary_name();
    let is_binary = |path: &str| path.rsplit(['/', '\\']).next() == Some(name);
    if archive.starts_with(b"PK") {
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(archive))?;
        for i in 0..zip.len() {
            let mut f = zip.by_index(i)?;
            if f.is_file() && is_binary(f.name()) {
                let mut out = Vec::with_capacity(f.size() as usize);
                f.read_to_end(&mut out)?;
                return Ok(out);
            }
        }
    } else {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.to_string_lossy().to_string();
            if is_binary(&path) {
                let mut out = Vec::new();
                entry.read_to_end(&mut out)?;
                return Ok(out);
            }
        }
    }
    anyhow::bail!("the download has no {name}")
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_builds_count_as_the_release_before_them() {
        let v = |s: &str| semver::Version::parse(s).unwrap();
        let test_build = v("0.1.0-preview.1+dev.12");
        // Not offered the release it was built after...
        assert!(!v("0.1.0-preview.1").cmp_precedence(&test_build).is_gt());
        // ...but offered the next one.
        assert!(v("0.1.0-preview.2").cmp_precedence(&test_build).is_gt());
        assert!(v("0.1.0").cmp_precedence(&test_build).is_gt());
    }

    #[test]
    fn finds_the_binary_in_a_zip() {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default();
            w.start_file("README.txt", opts).unwrap();
            std::io::Write::write_all(&mut w, b"hi").unwrap();
            w.start_file(format!("PeepoChat/{}", binary_name()), opts).unwrap();
            std::io::Write::write_all(&mut w, b"BINARY").unwrap();
            w.finish().unwrap();
        }
        assert_eq!(extract(buf.get_ref()).unwrap(), b"BINARY");
    }

    #[test]
    fn versions_compare_with_previews_before_releases() {
        let pre = semver::Version::parse("0.2.0-preview.3").unwrap();
        let rel = semver::Version::parse("0.2.0").unwrap();
        let pre4 = semver::Version::parse("0.2.0-preview.10").unwrap();
        assert!(pre < rel);
        assert!(pre < pre4);
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{CStr, OsStr, c_char, c_void};
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use anyhow::Context;

    /// Where the new version was put, to start it from there.
    pub static INSTALLED: OnceLock<PathBuf> = OnceLock::new();

    const MOVE_IT: &str = "macOS is running PeepoChat from a read-only copy because it hasn't been moved since it was downloaded. Move PeepoChat to your Applications folder, open it from there, and update again";

    type CFTypeRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFURLCreateFromFileSystemRepresentation(alloc: CFTypeRef, buf: *const u8, len: isize, is_dir: u8) -> CFTypeRef;
        fn CFURLGetFileSystemRepresentation(url: CFTypeRef, resolve: u8, buf: *mut u8, max: isize) -> u8;
        fn CFRelease(cf: CFTypeRef);
    }

    unsafe extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    }

    /// The `.app` this executable runs from.
    pub fn bundle() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
    }

    /// Where a translocated app really is (macOS runs a downloaded app from a read-only copy until it is moved).
    fn original_path(path: &Path) -> Option<PathBuf> {
        // SecTranslocateCreateOriginalPathForURL isn't in the public headers, so it is looked up at run time.
        unsafe {
            let security = dlopen(c"/System/Library/Frameworks/Security.framework/Security".as_ptr(), 1);
            if security.is_null() {
                return None;
            }
            let f = dlsym(security, c"SecTranslocateCreateOriginalPathForURL".as_ptr());
            if f.is_null() {
                return None;
            }
            let f: extern "C" fn(CFTypeRef, *mut CFTypeRef) -> CFTypeRef = std::mem::transmute(f);
            let bytes = path.as_os_str().as_bytes();
            let url = CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 1);
            if url.is_null() {
                return None;
            }
            let original = f(url, std::ptr::null_mut());
            CFRelease(url);
            if original.is_null() {
                return None;
            }
            let mut buf = vec![0u8; 4096];
            let ok = CFURLGetFileSystemRepresentation(original, 1, buf.as_mut_ptr(), buf.len() as isize);
            CFRelease(original);
            if ok == 0 {
                return None;
            }
            let path = PathBuf::from(OsStr::from_bytes(CStr::from_ptr(buf.as_ptr() as *const c_char).to_bytes()));
            path.exists().then_some(path)
        }
    }

    /// Put the `PeepoChat.app` from the archive where the running app is. Returns where it went.
    pub fn replace_bundle(archive: &[u8]) -> anyhow::Result<PathBuf> {
        let mut app = bundle().context("PeepoChat isn't running from an app")?;
        if app.to_string_lossy().contains("/AppTranslocation/") {
            app = original_path(&app).context(MOVE_IT)?;
        }
        let folder = app.parent().context("the app has no folder")?;
        // Unpacked next to the app, so it can be moved into place on the same disk.
        let work = folder.join(format!(".peepochat-update-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&work);
        if let Err(e) = std::fs::create_dir_all(&work) {
            anyhow::bail!("PeepoChat can't write to {} ({e}). Move PeepoChat to your Applications folder and update again", folder.display());
        }
        let result = (|| {
            let zip = work.join("update.zip");
            std::fs::write(&zip, archive)?;
            let unpacked = std::process::Command::new("/usr/bin/ditto").arg("-x").arg("-k").arg(&zip).arg(&work).status()?;
            anyhow::ensure!(unpacked.success(), "couldn't unpack the update");
            let new = work.join("PeepoChat.app");
            anyhow::ensure!(new.join("Contents/MacOS/peepochat").is_file(), "the update has no PeepoChat.app in it");
            let old = work.join("old.app");
            std::fs::rename(&app, &old).with_context(|| format!("couldn't move {} aside", app.display()))?;
            if let Err(e) = std::fs::rename(&new, &app) {
                let _ = std::fs::rename(&old, &app);
                return Err(anyhow::Error::from(e).context("couldn't put the new version in place"));
            }
            anyhow::Ok(())
        })();
        // The running copy keeps working after its files are removed.
        let _ = std::fs::remove_dir_all(&work);
        result.map(|()| app)
    }
}
