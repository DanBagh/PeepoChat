//! Files kept between runs, so emotes, badges and paints show right away instead of downloading again each time.
//!
//! Lists are shown from here first and then read again, as they change. Pictures aren't: a changed one gets another address.
//!
//! In the browser nothing is kept here: it keeps what it downloads itself, and `localStorage` is too small.

#![cfg_attr(target_family = "wasm", allow(dead_code))]

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sha2::Digest;

/// Most the pictures take up. The ones not seen for longest go first.
const MAX_BYTES: u64 = 400 * 1024 * 1024;
/// Anything not used for this long goes.
const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 3600);
const DAY: Duration = Duration::from_secs(24 * 3600);

/// Which copy of a list to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum From {
    /// The one kept from last time, if any.
    Saved,
    Network,
}

#[cfg(target_family = "wasm")]
fn dir() -> PathBuf {
    PathBuf::new()
}

#[cfg(not(target_family = "wasm"))]
fn dir() -> PathBuf {
    // A config folder of its own (tests, a second copy) has its own cache too.
    match std::env::var("PEEPOCHAT_CONFIG_DIR") {
        Ok(d) if !d.is_empty() => PathBuf::from(d).join("cache"),
        _ => dirs::cache_dir().unwrap_or_else(std::env::temp_dir).join("PeepoChat").join("cache"),
    }
}

fn path(key: &str) -> PathBuf {
    let hash = sha2::Sha256::digest(key.as_bytes());
    dir().join(hash.iter().take(16).map(|b| format!("{b:02x}")).collect::<String>())
}

pub fn read(key: &str) -> Option<Vec<u8>> {
    if cfg!(any(test, target_family = "wasm")) {
        return None;
    }
    let path = path(key);
    let data = std::fs::read(&path).ok()?;
    // When it was last used, to the day.
    if let Ok(file) = std::fs::File::options().write(true).open(&path) {
        let used = file.metadata().and_then(|m| m.modified()).ok();
        if used.and_then(|t| t.elapsed().ok()).is_some_and(|age| age > DAY) {
            let _ = file.set_modified(SystemTime::now());
        }
    }
    Some(data)
}

pub fn write(key: &str, data: &[u8]) {
    if cfg!(any(test, target_family = "wasm")) {
        return;
    }
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let path = path(key);
    // Written under another name first, so a half-written file is never read.
    let part = path.with_extension(format!("{}-{}.part", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let result = std::fs::create_dir_all(dir()).and_then(|_| std::fs::write(&part, data)).and_then(|_| std::fs::rename(&part, &path));
    if let Err(err) = result {
        log::debug!("cache: {err}");
        let _ = std::fs::remove_file(&part);
    }
}

pub fn forget(key: &str) {
    let _ = std::fs::remove_file(path(key));
}

/// A list from the web, or the copy of it from last time. `None` when the site has nothing there (404).
pub async fn json(url: &str, from: From) -> anyhow::Result<Option<Value>> {
    json_of(crate::rt::http().get(url), url, from).await
}

pub async fn json_of(request: reqwest::RequestBuilder, url: &str, from: From) -> anyhow::Result<Option<Value>> {
    if from == From::Saved {
        let data = read(url).ok_or_else(|| anyhow::anyhow!("not saved"))?;
        return Ok(Some(serde_json::from_slice::<Value>(&data)?).filter(|v| !v.is_null()));
    }
    let resp = request.send().await?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        write(url, b"null");
        return Ok(None);
    }
    anyhow::ensure!(status.is_success(), "GET {url} -> {status}");
    let data = resp.bytes().await?;
    let v = serde_json::from_slice(&data)?;
    write(url, &data);
    Ok(Some(v))
}

/// Remove what hasn't been used in a while, and the oldest beyond the limit.
pub fn tidy() {
    let Ok(entries) = std::fs::read_dir(dir()) else { return };
    let files = entries.flatten().filter_map(|e| {
        let m = e.metadata().ok().filter(|m| m.is_file())?;
        let age = m.modified().ok()?.elapsed().unwrap_or_default();
        let part = e.path().extension().is_some() && age > DAY;
        Some((e.path(), m.len(), if part { MAX_AGE * 2 } else { age }))
    });
    for old in to_remove(files.collect(), MAX_BYTES) {
        let _ = std::fs::remove_file(old);
    }
}

fn to_remove<T>(mut files: Vec<(T, u64, Duration)>, max: u64) -> Vec<T> {
    files.sort_by_key(|f| f.2);
    let mut total = 0;
    files
        .into_iter()
        .filter_map(|(file, size, age)| {
            total += size;
            (age > MAX_AGE || total > max).then_some(file)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oldest_go_first() {
        let day = |d: u32| DAY * d;
        let files = vec![("old", 10, day(5)), ("new", 10, day(0)), ("unused", 1, day(40)), ("mid", 10, day(2))];
        assert_eq!(to_remove(files.clone(), 100), ["unused"]);
        assert_eq!(to_remove(files, 20), ["old", "unused"]);
    }
}
