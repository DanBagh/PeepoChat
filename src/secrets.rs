//! Account tokens live in the OS credential store (Windows Credential Manager, the macOS keychain) instead of config.json. Elsewhere, or if the store refuses, they stay in the config file as before.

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

/// What was last written for each entry, so saving the config doesn't rewrite unchanged tokens.
fn written() -> &'static Mutex<HashMap<String, Tokens>> {
    static W: OnceLock<Mutex<HashMap<String, Tokens>>> = OnceLock::new();
    W.get_or_init(Default::default)
}

pub fn supported() -> bool {
    cfg!(any(windows, target_os = "macos"))
}

/// One entry per account. Test profiles (PEEPOCHAT_CONFIG_DIR) get their own entries so they never touch the real ones.
fn key(platform: &str, user_id: &str) -> String {
    match std::env::var("PEEPOCHAT_CONFIG_DIR").ok().filter(|d| !d.is_empty()) {
        Some(dir) => format!("{platform}:{user_id}@{dir}"),
        None => format!("{platform}:{user_id}"),
    }
}

fn platform_name(a: &Account) -> String {
    format!("{:?}", a.platform).to_lowercase()
}

fn entry(k: &str) -> keyring::Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, k)
}

/// Fill in tokens from the credential store for accounts whose tokens aren't in the config file.
pub fn load(accounts: &mut [Account]) {
    if !supported() {
        return;
    }
    for a in accounts.iter_mut().filter(|a| a.access_token.is_empty()) {
        let k = key(&platform_name(a), &a.user_id);
        match entry(&k).and_then(|e| e.get_password()) {
            Ok(json) => match serde_json::from_str::<Tokens>(&json) {
                Ok(t) => {
                    a.access_token = t.access_token.clone();
                    a.refresh_token = t.refresh_token.clone();
                    written().lock().insert(k, t);
                }
                Err(err) => log::warn!("stored tokens for {} are unreadable: {err}", a.login),
            },
            Err(keyring::Error::NoEntry) => log::warn!("no stored tokens for {} ({}); sign in again", a.login, platform_name(a)),
            Err(err) => log::warn!("could not read stored tokens for {}: {err}", a.login),
        }
    }
}

/// Save each account's tokens to the credential store and blank them in `accounts` (the copy written to config.json). Accounts whose tokens couldn't be stored keep them in the file. Entries of removed accounts are deleted.
pub fn store(accounts: &mut [Account]) {
    if !supported() {
        return;
    }
    let mut written = written().lock();
    let mut live = Vec::new();
    for a in accounts.iter_mut() {
        if a.access_token.is_empty() {
            continue;
        }
        let k = key(&platform_name(a), &a.user_id);
        live.push(k.clone());
        let t = Tokens { access_token: a.access_token.clone(), refresh_token: a.refresh_token.clone() };
        if written.get(&k) != Some(&t) {
            let res = serde_json::to_string(&t).map_err(|e| keyring::Error::PlatformFailure(Box::new(e))).and_then(|json| entry(&k).and_then(|e| e.set_password(&json)));
            match res {
                Ok(()) => {
                    written.insert(k, t);
                }
                Err(err) => {
                    log::warn!("could not store tokens for {} in the credential store, keeping them in config.json: {err}", a.login);
                    continue;
                }
            }
        }
        a.access_token.clear();
        a.refresh_token = None;
    }
    // Signed out: remove their tokens too.
    let gone: Vec<String> = written.keys().filter(|k| !live.contains(k)).cloned().collect();
    for k in gone {
        match entry(&k).and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => {
                written.remove(&k);
            }
            Err(err) => log::warn!("could not delete stored tokens: {err}"),
        }
    }
}
