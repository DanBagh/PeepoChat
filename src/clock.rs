//! How times are written: 12- or 24-hour, following the system unless chosen in Settings.

use std::sync::atomic::{AtomicU8, Ordering};

use chrono::{DateTime, Datelike, Local, NaiveDate};
use serde::{Deserialize, Serialize};

/// The clock setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Clock {
    /// Whatever the system clock shows.
    #[default]
    Auto,
    /// `2:05 PM`
    Hour12,
    /// `14:05`
    Hour24,
}

impl Clock {
    pub const ALL: [Clock; 3] = [Clock::Auto, Clock::Hour12, Clock::Hour24];

    pub fn label(self) -> &'static str {
        match self {
            Clock::Auto => "Like my system",
            Clock::Hour12 => "12-hour (2:05 PM)",
            Clock::Hour24 => "24-hour (14:05)",
        }
    }
}

/// The system's choice: 0 not known yet, 1 for 12-hour, 2 for 24-hour.
static SYSTEM: AtomicU8 = AtomicU8::new(0);

/// Look up the system's 12/24-hour choice in the background; times use 24-hour until it's known.
#[cfg(not(target_family = "wasm"))]
pub fn detect() {
    std::thread::spawn(|| {
        let twelve = system_uses_12h();
        SYSTEM.store(if twelve { 1 } else { 2 }, Ordering::Relaxed);
        crate::rt::request_redraw();
    });
}

/// The browser knows its 12/24-hour habit straight away.
#[cfg(target_family = "wasm")]
pub fn detect() {
    SYSTEM.store(if system_uses_12h() { 1 } else { 2 }, Ordering::Relaxed);
}

/// The hour style the browser's locale uses (`h12` for 2:05 PM). It only says when asked to show the hour.
#[cfg(target_family = "wasm")]
fn system_uses_12h() -> bool {
    let options = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&options, &"hour".into(), &"numeric".into());
    let resolved = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &options).resolved_options();
    let cycle = js_sys::Reflect::get(&resolved, &"hourCycle".into()).ok().and_then(|v| v.as_string());
    matches!(cycle.as_deref(), Some("h12" | "h11"))
}

/// Whether times are written 12-hour right now.
pub fn twelve_hour() -> bool {
    match crate::config::config().read().settings.clock {
        Clock::Hour12 => true,
        Clock::Hour24 => false,
        Clock::Auto => SYSTEM.load(Ordering::Relaxed) == 1,
    }
}

/// The chrono format for a time of day.
pub fn time_format(twelve: bool, seconds: bool) -> &'static str {
    match (twelve, seconds) {
        (true, false) => "%-I:%M %p",
        (true, true) => "%-I:%M:%S %p",
        (false, false) => "%H:%M",
        (false, true) => "%H:%M:%S",
    }
}

/// A time of day, like `2:05 PM` or `14:05`, with seconds when asked for in Settings.
pub fn time(t: &DateTime<Local>) -> String {
    let seconds = crate::config::config().read().settings.clock_seconds;
    t.format(time_format(twelve_hour(), seconds)).to_string()
}

/// A time of day with seconds, whatever the setting (for copied messages).
pub fn time_with_seconds(t: &DateTime<Local>) -> String {
    t.format(time_format(twelve_hour(), true)).to_string()
}

/// A day and time, like `Dec 17, 2:05 PM`.
pub fn day_and_time(t: &DateTime<Local>) -> String {
    format!("{}, {}", t.format("%b %-d"), time(t))
}

/// A day by name: `Today`, `Yesterday`, `Wed, Dec 17`, or `Dec 17, 2025` for another year.
pub fn day(t: NaiveDate, today: NaiveDate) -> String {
    match (today - t).num_days() {
        0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if t.year() == today.year() => t.format("%a, %b %-d").to_string(),
        _ => t.format("%b %-d, %Y").to_string(),
    }
}

/// The day to write above a message from `t`, when the one before it is from an earlier day. A list that starts today doesn't say so.
pub fn new_day(before: Option<NaiveDate>, t: NaiveDate, today: NaiveDate) -> Option<String> {
    before.map_or(t != today, |b| t > b).then(|| day(t, today))
}

#[cfg(target_os = "windows")]
fn system_uses_12h() -> bool {
    use std::os::windows::process::CommandExt;
    // The time format from Settings > Time & language > Region, such as `h:mm:ss tt` or `HH:mm:ss`.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Control Panel\International", "/v", "sTimeFormat"])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let text = String::from_utf8_lossy(&o.stdout);
            let format = text.lines().find(|l| l.contains("sTimeFormat")).and_then(|l| l.split("REG_SZ").nth(1)).unwrap_or("").trim().to_string();
            if format.is_empty() { locale_uses_12h(&locale_from_env()) } else { format_uses_12h(&format) }
        }
        _ => locale_uses_12h(&locale_from_env()),
    }
}

#[cfg(target_os = "macos")]
fn system_uses_12h() -> bool {
    // The "24-hour time" switch in System Settings, then the region's habit.
    let read = |key: &str| {
        std::process::Command::new("defaults")
            .args(["read", "-g", key])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
    };
    if read("AppleICUForce24HourTime").as_deref() == Some("1") {
        return false;
    }
    if read("AppleICUForce12HourTime").as_deref() == Some("1") {
        return true;
    }
    locale_uses_12h(&read("AppleLocale").unwrap_or_else(locale_from_env))
}

#[cfg(not(any(target_os = "windows", target_os = "macos", target_family = "wasm")))]
fn system_uses_12h() -> bool {
    locale_uses_12h(&locale_from_env())
}

#[allow(dead_code)]
fn locale_from_env() -> String {
    ["LC_ALL", "LC_TIME", "LANG"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_default()
}

/// A Windows-style time pattern writes 12-hour with a lowercase `h`.
#[allow(dead_code)]
fn format_uses_12h(format: &str) -> bool {
    format.contains('h') && !format.contains('H')
}

/// Regions where clocks are usually 12-hour, for when the system doesn't say.
#[allow(dead_code)]
fn locale_uses_12h(locale: &str) -> bool {
    let locale = locale.split(['.', '@']).next().unwrap_or("");
    let mut parts = locale.split(['_', '-']);
    let lang = parts.next().unwrap_or("").to_ascii_lowercase();
    let region = parts.next().unwrap_or("").to_ascii_uppercase();
    matches!(region.as_str(), "US" | "CA" | "AU" | "NZ" | "PH" | "IN" | "PK" | "BD" | "EG" | "SA" | "KR")
        || (region.is_empty() && matches!(lang.as_str(), "en" | "ko" | "hi"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn writes_both_clocks() {
        let t = Local.with_ymd_and_hms(2026, 12, 17, 14, 5, 9).unwrap();
        assert_eq!(t.format(time_format(true, false)).to_string(), "2:05 PM");
        assert_eq!(t.format(time_format(true, true)).to_string(), "2:05:09 PM");
        assert_eq!(t.format(time_format(false, false)).to_string(), "14:05");
        let morning = Local.with_ymd_and_hms(2026, 12, 17, 0, 30, 0).unwrap();
        assert_eq!(morning.format(time_format(true, false)).to_string(), "12:30 AM");
    }

    #[test]
    fn names_the_day_when_it_changes() {
        let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = d(2026, 12, 24);
        assert_eq!(day(d(2026, 12, 17), today), "Thu, Dec 17");
        assert_eq!(day(d(2025, 12, 17), today), "Dec 17, 2025");
        assert_eq!(new_day(None, today, today), None);
        assert_eq!(new_day(None, d(2026, 12, 23), today).as_deref(), Some("Yesterday"));
        assert_eq!(new_day(Some(d(2026, 12, 23)), today, today).as_deref(), Some("Today"));
        assert_eq!(new_day(Some(today), today, today), None);
        // Chats merge several sources, so a late one can be a little out of order.
        assert_eq!(new_day(Some(today), d(2026, 12, 23), today), None);
    }

    #[test]
    fn reads_the_system_habit() {
        assert!(format_uses_12h("h:mm:ss tt"));
        assert!(!format_uses_12h("HH:mm:ss"));
        assert!(locale_uses_12h("en_US.UTF-8"));
        assert!(locale_uses_12h("en-CA"));
        assert!(!locale_uses_12h("en_GB.UTF-8"));
        assert!(!locale_uses_12h("de_DE"));
    }
}
