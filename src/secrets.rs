//! Account tokens live in the OS credential store (Windows Credential Manager, the macOS keychain) instead of config.json. Elsewhere, or if the store refuses, they stay in the config file as before.
//!
//! Windows keeps one entry per account (an entry holds at most 2560 bytes). macOS keeps every account in one keychain item, because each item asks for the keychain password separately whenever the app's signature changes; older per-account items are moved into it.

use std::collections::HashMap;
use std::sync::OnceLock;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::config::Account;

const SERVICE: &str = "PeepoChat";

#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Tokens {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
}

#[derive(Default)]
struct State {
    /// What was last written for each account, so saving the config doesn't rewrite unchanged tokens.
    written: HashMap<String, Tokens>,
    /// Per-account entries still to delete once their tokens are safely stored elsewhere (macOS migration).
    legacy: Vec<String>,
    /// The keychain item exists but couldn't be read (e.g. access denied): don't overwrite it this session.
    blocked: bool,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

const SHARED: bool = cfg!(target_os = "macos");

/// One key per account. Test profiles (PEEPOCHAT_CONFIG_DIR) get their own keys so they never touch the real ones.
fn key(platform: &str, user_id: &str) -> String {
    match std::env::var("PEEPOCHAT_CONFIG_DIR").ok().filter(|d| !d.is_empty()) {
        Some(dir) => format!("{platform}:{user_id}@{dir}"),
        None => format!("{platform}:{user_id}"),
    }
}

/// The macOS keychain item holding every account.
fn shared_key() -> String {
    key("accounts", "all")
}

fn platform_name(a: &Account) -> String {
    format!("{:?}", a.platform).to_lowercase()
}

fn entry(k: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, k)
}

fn read(k: &str) -> keyring::Result<String> {
    entry(k).and_then(|e| e.get_password())
}

fn write(k: &str, value: &impl Serialize) -> keyring::Result<()> {
    let json = serde_json::to_string(value).map_err(|e| keyring::Error::PlatformFailure(Box::new(e)))?;
    entry(k).and_then(|e| e.set_password(&json))
}

fn delete(k: &str) -> keyring::Result<()> {
    match entry(k).and_then(|e| e.delete_credential()) {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(err) => Err(err),
    }
}

/// Fill in tokens from the credential store for accounts whose tokens aren't in the config file.
pub fn load(accounts: &mut [Account]) {
    if !supported() {
        return;
    }
    let mut st = state().lock();
    let mut shared: HashMap<String, Tokens> = HashMap::new();
    if SHARED && accounts.iter().any(|a| a.access_token.is_empty()) {
        match read(&shared_key()) {
            Ok(json) => match serde_json::from_str(&json) {
                Ok(map) => shared = map,
                Err(err) => log::warn!("stored tokens are unreadable: {err}"),
            },
            Err(keyring::Error::NoEntry) => {}
            Err(err) => {
                log::warn!("could not read stored tokens: {err}");
                st.blocked = true;
                return;
            }
        }
    }
    for a in accounts.iter_mut().filter(|a| a.access_token.is_empty()) {
        let k = key(&platform_name(a), &a.user_id);
        let found = match shared.remove(&k) {
            Some(t) => Some(t),
            None => match read(&k) {
                Ok(json) => match serde_json::from_str::<Tokens>(&json) {
                    Ok(t) => {
                        if SHARED {
                            st.legacy.push(k.clone());
                        }
                        Some(t)
                    }
                    Err(err) => {
                        log::warn!("stored tokens for {} are unreadable: {err}", a.login);
                        None
                    }
                },
                Err(keyring::Error::NoEntry) => {
                    log::warn!("no stored tokens for {} ({}); sign in again", a.login, platform_name(a));
                    None
                }
                Err(err) => {
                    log::warn!("could not read stored tokens for {}: {err}", a.login);
                    None
                }
            },
        };
        if let Some(t) = found {
            a.access_token = t.access_token.clone();
            a.refresh_token = t.refresh_token.clone();
            // Migrated tokens aren't in the shared item yet, so leave them out to have the next save write it.
            if !st.legacy.contains(&k) {
                st.written.insert(k, t);
            }
        }
    }
}

/// Save each account's tokens to the credential store and blank them in `accounts` (the copy written to config.json). Accounts whose tokens couldn't be stored keep them in the file. Entries of removed accounts are deleted.
pub fn store(accounts: &mut [Account]) {
    if !supported() {
        return;
    }
    let mut st = state().lock();
    let mut live: HashMap<String, Tokens> = HashMap::new();
    for a in accounts.iter().filter(|a| !a.access_token.is_empty()) {
        let t = Tokens { access_token: a.access_token.clone(), refresh_token: a.refresh_token.clone() };
        live.insert(key(&platform_name(a), &a.user_id), t);
    }
    if SHARED {
        if st.blocked {
            // Writing now would replace the unread item with only some accounts; tokens stay in memory and config.json.
            return;
        }
        if live != st.written || !st.legacy.is_empty() {
            let res = if live.is_empty() { delete(&shared_key()) } else { write(&shared_key(), &live) };
            if let Err(err) = res {
                log::warn!("could not store tokens in the keychain, keeping them in config.json: {err}");
                return;
            }
            st.written = live;
            for k in std::mem::take(&mut st.legacy) {
                if let Err(err) = delete(&k) {
                    log::warn!("could not delete old stored tokens: {err}");
                }
            }
        }
        for a in accounts.iter_mut() {
            a.access_token.clear();
            a.refresh_token = None;
        }
        return;
    }
    let mut stored = Vec::new();
    for (k, t) in &live {
        if st.written.get(k) != Some(t) {
            match write(k, t) {
                Ok(()) => {
                    st.written.insert(k.clone(), t.clone());
                }
                Err(err) => {
                    log::warn!("could not store tokens in the credential store, keeping them in config.json: {err}");
                    continue;
                }
            }
        }
        stored.push(k.clone());
    }
    for a in accounts.iter_mut() {
        if stored.contains(&key(&platform_name(a), &a.user_id)) {
            a.access_token.clear();
            a.refresh_token = None;
        }
    }
    // Signed out: remove their tokens too.
    let gone: Vec<String> = st.written.keys().filter(|k| !live.contains_key(*k)).cloned().collect();
    for k in gone {
        match delete(&k) {
            Ok(()) => {
                st.written.remove(&k);
            }
            Err(err) => log::warn!("could not delete stored tokens: {err}"),
        }
    }
}

/// The 7TV token, for editing emote sets.
pub fn seventv() -> Option<String> {
    let kept = crate::config::config().read().settings.seventv_token.clone();
    if !kept.is_empty() {
        return Some(kept);
    }
    static READ: Mutex<Option<String>> = Mutex::new(None);
    let mut cached = READ.lock();
    let version = SEVENTV.load(std::sync::atomic::Ordering::Relaxed);
    if cached.is_none() || version {
        SEVENTV.store(false, std::sync::atomic::Ordering::Relaxed);
        *cached = supported().then(|| read(&key("seventv", "token")).ok()).flatten().and_then(|j| serde_json::from_str(&j).ok());
    }
    cached.clone()
}

/// Set when the kept 7TV token changed and has to be read again.
static SEVENTV: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keep a 7TV token, or forget it.
pub fn set_seventv(token: Option<&str>) {
    let k = key("seventv", "token");
    let stored = match token {
        Some(t) => supported() && write(&k, &t).inspect_err(|e| log::warn!("could not store the 7TV token, keeping it in config.json: {e}")).is_ok(),
        None => !supported() || delete(&k).inspect_err(|e| log::warn!("could not delete the 7TV token: {e}")).is_ok(),
    };
    {
        let mut cfg = crate::config::config().write();
        cfg.settings.seventv_connected = token.is_some();
        cfg.settings.seventv_token = token.filter(|_| !stored).unwrap_or_default().to_string();
    }
    SEVENTV.store(true, std::sync::atomic::Ordering::Relaxed);
    crate::config::save();
}

/// Sign-ins for channel points read so far, by Twitch user id.
static POINTS: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// An account's sign-in for channel points.
pub fn points(user_id: &str) -> Option<String> {
    {
        let cfg = crate::config::config().read();
        if let Some(kept) = cfg.settings.points_tokens.get(user_id) {
            return Some(kept.clone());
        }
        if !cfg.settings.points_accounts.iter().any(|a| a == user_id) {
            return None;
        }
    }
    let mut all = POINTS.lock();
    let all = all.get_or_insert_default();
    if !all.contains_key(user_id) {
        let token: String = supported().then(|| read(&key("twitch-points", user_id)).ok()).flatten().and_then(|j| serde_json::from_str(&j).ok())?;
        all.insert(user_id.into(), token);
    }
    all.get(user_id).cloned()
}

/// Keep an account's sign-in for channel points, or forget it.
pub fn set_points(user_id: &str, token: Option<&str>) {
    let k = key("twitch-points", user_id);
    let stored = match token {
        Some(t) => supported() && write(&k, &t).inspect_err(|e| log::warn!("could not store the sign-in for points, keeping it in config.json: {e}")).is_ok(),
        None => !supported() || delete(&k).inspect_err(|e| log::warn!("could not delete the sign-in for points: {e}")).is_ok(),
    };
    {
        let mut all = POINTS.lock();
        let all = all.get_or_insert_default();
        match token {
            Some(t) => all.insert(user_id.into(), t.into()),
            None => all.remove(user_id),
        };
    }
    {
        let mut cfg = crate::config::config().write();
        cfg.settings.points_accounts.retain(|a| a != user_id);
        cfg.settings.points_tokens.remove(user_id);
        if let Some(t) = token {
            cfg.settings.points_accounts.push(user_id.into());
            if !stored {
                cfg.settings.points_tokens.insert(user_id.into(), t.into());
            }
        }
    }
    crate::config::save();
}

/// The token for an upload host, by its address.
pub fn upload(site: &str) -> Option<String> {
    let json = supported().then(|| read(&key("upload", site)).inspect_err(|e| log::warn!("could not read the upload token: {e}")).ok()).flatten()?;
    serde_json::from_str(&json).ok()
}

/// Keep an upload host's token, or forget it.
pub fn set_upload(site: &str, token: Option<&str>) {
    let k = key("upload", site);
    let stored = match token {
        Some(t) => supported() && write(&k, &t).inspect_err(|e| log::warn!("could not store the upload token, keeping it in config.json: {e}")).is_ok(),
        None => !supported() || delete(&k).inspect_err(|e| log::warn!("could not delete the upload token: {e}")).is_ok(),
    };
    {
        let mut cfg = crate::config::config().write();
        let tokens = &mut cfg.settings.uploads.tokens;
        match token {
            Some(t) => tokens.insert(site.into(), if stored { String::new() } else { t.into() }),
            None => tokens.remove(site),
        };
    }
    crate::config::save();
}
