//! Streamer mode: hides link previews, stream preview images and desktop notifications, so nothing unexpected shows up on stream. It can turn itself on while OBS is running.

/// Whether streamer mode is on right now.
pub fn active() -> bool {
    let (on, auto) = {
        let s = &crate::config::config().read().settings;
        (s.streamer_mode, s.streamer_mode_obs)
    };
    on || (auto && obs::obs_running())
}

#[cfg(not(target_family = "wasm"))]
mod obs {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use crate::rt::{SystemTime, UNIX_EPOCH};

    static OBS_RUNNING: AtomicBool = AtomicBool::new(false);
    static LAST_CHECK: AtomicU64 = AtomicU64::new(0);

    /// Checked in the background at most every 10 seconds.
    pub fn obs_running() -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let last = LAST_CHECK.load(Ordering::Relaxed);
        if now.saturating_sub(last) >= 10 && LAST_CHECK.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
            std::thread::spawn(|| {
                let was = OBS_RUNNING.load(Ordering::Relaxed);
                let is = check_obs();
                OBS_RUNNING.store(is, Ordering::Relaxed);
                if was != is {
                    crate::rt::request_redraw();
                }
            });
        }
        OBS_RUNNING.load(Ordering::Relaxed)
    }

    #[cfg(windows)]
    fn check_obs() -> bool {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("tasklist").args(["/FO", "CSV", "/NH"]).creation_flags(CREATE_NO_WINDOW).output();
        match out {
            Ok(o) => {
                let text = String::from_utf8_lossy(&o.stdout).to_lowercase();
                ["\"obs64.exe\"", "\"obs32.exe\"", "\"obs.exe\"", "\"streamlabs obs.exe\""].iter().any(|n| text.contains(n))
            }
            Err(_) => false,
        }
    }

    #[cfg(not(windows))]
    fn check_obs() -> bool {
        std::process::Command::new("pgrep").args(["-x", "obs"]).output().map(|o| o.status.success()).unwrap_or(false)
    }
}

#[cfg(target_family = "wasm")]
mod obs {
    /// A web page can't see other programs.
    pub fn obs_running() -> bool {
        false
    }
}
