//! Twitch EventSub over WebSocket for the Twitch account you chat as: whispers, and messages AutoMod holds in channels that account moderates.
//!
//! Events are queued here and picked up by the workspace, which puts them in the right chat.

use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use parking_lot::{Mutex, RwLock};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

use crate::config::Account;
use crate::model::Platform;

const WS_URL: &str = "wss://eventsub.wss.twitch.tv/ws";
const HELIX: &str = "https://api.twitch.tv/helix";
pub const WHISPER_SCOPE: &str = "user:read:whispers";
pub const AUTOMOD_SCOPE: &str = "moderator:manage:automod";

#[derive(Clone, Debug)]
pub enum Event {
    Whisper { incoming: bool, other_id: String, other_login: String, other_name: String, text: String },
    AutomodHold { broadcaster_id: String, message_id: String, user_id: String, user_login: String, user_name: String, text: String, reason: String },
    AutomodUpdate { message_id: String, status: AutomodStatus },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutomodStatus {
    Pending,
    Allowed,
    Denied,
    Expired,
    /// An Allow or Deny is on its way.
    Working,
}

#[derive(Default)]
struct State {
    queue: Vec<Event>,
    /// Twitch channel ids open in the app (AutoMod is watched in those you moderate).
    channels: HashSet<String>,
    automod: HashMap<String, AutomodStatus>,
}

fn state() -> &'static Mutex<State> {
    static S: OnceLock<Mutex<State>> = OnceLock::new();
    S.get_or_init(Default::default)
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static MISSING_SCOPES: AtomicBool = AtomicBool::new(false);
static WHISPER_IDS: OnceLock<RwLock<HashMap<String, String>>> = OnceLock::new();

/// Events that arrived since the last call.
pub fn drain() -> Vec<Event> {
    std::mem::take(&mut state().lock().queue)
}

fn push(ev: Event) {
    if let Event::AutomodHold { message_id, .. } = &ev {
        state().lock().automod.insert(message_id.clone(), AutomodStatus::Pending);
    }
    if let Event::AutomodUpdate { message_id, status } = &ev {
        state().lock().automod.insert(message_id.clone(), *status);
    }
    state().lock().queue.push(ev);
    crate::rt::request_redraw();
}

/// Twitch channel ids currently open; new ones are watched for AutoMod.
pub fn set_channels(ids: HashSet<String>) {
    state().lock().channels = ids;
}

pub fn automod_status(message_id: &str) -> Option<AutomodStatus> {
    state().lock().automod.get(message_id).copied()
}

/// The signed-in Twitch account was made before whispers, AutoMod or blocking were supported, so it has to sign in again.
pub fn missing_scopes() -> bool {
    MISSING_SCOPES.load(Ordering::Relaxed)
}

/// (Re)connect for the current Twitch account. Call at startup and whenever accounts change.
pub fn restart() {
    super::blocks::reload();
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    crate::rt::spawn(async move { run(generation).await });
}

fn current(generation: u64) -> bool {
    GENERATION.load(Ordering::Relaxed) == generation
}

async fn run(generation: u64) {
    let mut backoff = 2u64;
    while current(generation) {
        let Some(account) = crate::config::account(Platform::Twitch) else { return };
        let account = crate::auth::ensure_fresh(account).await;
        let scopes = match validate(&account).await {
            Ok(s) => s,
            Err(err) => {
                log::warn!("eventsub: could not check the Twitch token: {err:#}");
                tokio::time::sleep(Duration::from_secs(60)).await;
                continue;
            }
        };
        let (whispers, automod) = (scopes.contains(WHISPER_SCOPE), scopes.contains(AUTOMOD_SCOPE));
        MISSING_SCOPES.store(!(whispers && automod && scopes.contains(super::blocks::READ_SCOPE)), Ordering::Relaxed);
        if !whispers && !automod {
            log::info!("eventsub: the Twitch account needs to sign in again for whispers and AutoMod");
            return;
        }
        let started = std::time::Instant::now();
        if let Err(err) = session(generation, &account, whispers, automod).await {
            log::warn!("eventsub: {err:#}");
        }
        if started.elapsed() > Duration::from_secs(60) {
            backoff = 2;
        }
        tokio::time::sleep(Duration::from_secs(backoff)).await;
        backoff = (backoff * 2).min(120);
    }
}

/// Scopes the token was granted.
async fn validate(account: &Account) -> anyhow::Result<HashSet<String>> {
    let resp = crate::rt::http().get("https://id.twitch.tv/oauth2/validate").header("Authorization", format!("OAuth {}", account.access_token)).send().await?;
    anyhow::ensure!(resp.status().is_success(), "validate returned {}", resp.status());
    let v: Value = resp.json().await?;
    Ok(v.get("scopes").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect())
}

fn helix(method: reqwest::Method, path: &str, account: &Account) -> reqwest::RequestBuilder {
    crate::rt::http().request(method, format!("{HELIX}{path}")).bearer_auth(&account.access_token).header("Client-Id", crate::config::credentials().twitch_client_id)
}

async fn subscribe(account: &Account, session_id: &str, kind: &str, version: &str, condition: Value) -> anyhow::Result<()> {
    let body = json!({ "type": kind, "version": version, "condition": condition, "transport": { "method": "websocket", "session_id": session_id } });
    let resp = helix(reqwest::Method::POST, "/eventsub/subscriptions", account).json(&body).send().await?;
    let status = resp.status();
    if status.is_success() || status == reqwest::StatusCode::CONFLICT {
        return Ok(());
    }
    let text = resp.text().await.unwrap_or_default();
    anyhow::bail!("{kind} → {status}: {text}")
}

async fn session(generation: u64, account: &Account, whispers: bool, automod: bool) -> anyhow::Result<()> {
    let (mut ws, _) = tokio_tungstenite::connect_async(WS_URL).await?;
    let mut session_id = String::new();
    let mut keepalive = Duration::from_secs(10);
    // Wait for the welcome, which carries the session id.
    while session_id.is_empty() {
        let msg = tokio::time::timeout(Duration::from_secs(15), ws.next()).await?.ok_or_else(|| anyhow::anyhow!("closed before welcome"))??;
        if let Message::Text(t) = msg {
            let v: Value = serde_json::from_str(&t)?;
            if v.pointer("/metadata/message_type").and_then(Value::as_str) == Some("session_welcome") {
                session_id = v.pointer("/payload/session/id").and_then(Value::as_str).unwrap_or_default().to_string();
                if let Some(k) = v.pointer("/payload/session/keepalive_timeout_seconds").and_then(Value::as_u64) {
                    keepalive = Duration::from_secs(k);
                }
            }
        }
    }
    log::info!("eventsub: connected as {}", account.login);
    if whispers {
        if let Err(err) = subscribe(account, &session_id, "user.whisper.message", "1", json!({ "user_id": account.user_id })).await {
            log::warn!("eventsub: whispers: {err:#}");
        }
    }

    // Channels subscribed for AutoMod, and ones where the account isn't a moderator.
    let mut watched: HashSet<String> = HashSet::new();
    let mut refused: HashSet<String> = HashSet::new();
    let mut check = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            msg = tokio::time::timeout(keepalive + Duration::from_secs(10), ws.next()) => {
                let msg = msg.map_err(|_| anyhow::anyhow!("no keepalive"))?.ok_or_else(|| anyhow::anyhow!("closed"))??;
                match msg {
                    Message::Text(t) => {
                        let v: Value = serde_json::from_str(&t)?;
                        match v.pointer("/metadata/message_type").and_then(Value::as_str) {
                            Some("notification") => handle(&v, account),
                            Some("session_reconnect") => anyhow::bail!("Twitch asked to reconnect"),
                            Some("revocation") => log::warn!("eventsub: subscription revoked: {}", v.pointer("/payload/subscription/type").and_then(Value::as_str).unwrap_or("?")),
                            _ => {}
                        }
                    }
                    Message::Ping(p) => ws.send(Message::Pong(p)).await?,
                    Message::Close(_) => anyhow::bail!("closed by Twitch"),
                    _ => {}
                }
            }
            _ = check.tick() => {
                if !current(generation) {
                    let _ = ws.close(None).await;
                    return Ok(());
                }
                if !automod {
                    continue;
                }
                let wanted: Vec<String> = state().lock().channels.iter().filter(|id| !watched.contains(*id) && !refused.contains(*id)).cloned().collect();
                for id in wanted {
                    let cond = json!({ "broadcaster_user_id": id, "moderator_user_id": account.user_id });
                    match subscribe(account, &session_id, "automod.message.hold", "2", cond.clone()).await {
                        Ok(()) => {
                            if let Err(err) = subscribe(account, &session_id, "automod.message.update", "2", cond).await {
                                log::warn!("eventsub: automod updates for {id}: {err:#}");
                            }
                            watched.insert(id);
                        }
                        // Not a moderator there: don't ask again this session.
                        Err(_) => {
                            refused.insert(id);
                        }
                    }
                }
            }
        }
    }
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn handle(v: &Value, account: &Account) {
    let kind = v.pointer("/payload/subscription/type").and_then(Value::as_str).unwrap_or_default();
    let Some(e) = v.pointer("/payload/event") else { return };
    match kind {
        "user.whisper.message" => {
            let (id, login) = (s(e, "from_user_id"), s(e, "from_user_login"));
            remember_whisper_id(&login, &id);
            push(Event::Whisper {
                incoming: id != account.user_id,
                other_id: id,
                other_login: login,
                other_name: s(e, "from_user_name"),
                text: e.pointer("/whisper/text").and_then(Value::as_str).unwrap_or_default().to_string(),
            });
        }
        "automod.message.hold" => push(Event::AutomodHold {
            broadcaster_id: s(e, "broadcaster_user_id"),
            message_id: s(e, "message_id"),
            user_id: s(e, "user_id"),
            user_login: s(e, "user_login"),
            user_name: s(e, "user_name"),
            text: e.pointer("/message/text").and_then(Value::as_str).unwrap_or_default().to_string(),
            reason: match (s(e, "reason").as_str(), e.pointer("/automod/category").and_then(Value::as_str)) {
                ("blocked_term", _) => "a blocked term".to_string(),
                (_, Some(cat)) => cat.replace('_', " "),
                _ => "AutoMod".to_string(),
            },
        }),
        "automod.message.update" => {
            let status = match s(e, "status").to_lowercase().as_str() {
                "approved" => AutomodStatus::Allowed,
                "denied" => AutomodStatus::Denied,
                _ => AutomodStatus::Expired,
            };
            push(Event::AutomodUpdate { message_id: s(e, "message_id"), status });
        }
        _ => {}
    }
}

fn remember_whisper_id(login: &str, id: &str) {
    if !login.is_empty() && !id.is_empty() {
        WHISPER_IDS.get_or_init(Default::default).write().insert(login.to_lowercase(), id.to_string());
    }
}

/// Allow or deny a held message as the Twitch account you chat as.
pub fn automod_action(message_id: String, allow: bool) {
    let before = automod_status(&message_id);
    state().lock().automod.insert(message_id.clone(), AutomodStatus::Working);
    crate::rt::request_redraw();
    crate::rt::spawn(async move {
        let res = async {
            let account = crate::config::account(Platform::Twitch).ok_or_else(|| anyhow::anyhow!("not signed in to Twitch"))?;
            let account = crate::auth::ensure_fresh(account).await;
            let body = json!({ "user_id": account.user_id, "msg_id": message_id, "action": if allow { "ALLOW" } else { "DENY" } });
            let resp = helix(reqwest::Method::POST, "/moderation/automod/message", &account).json(&body).send().await?;
            anyhow::ensure!(resp.status().is_success(), "{}", resp.text().await.unwrap_or_default());
            anyhow::Ok(())
        }
        .await;
        let status = match res {
            Ok(()) if allow => AutomodStatus::Allowed,
            Ok(()) => AutomodStatus::Denied,
            Err(err) => {
                log::warn!("automod action failed: {err:#}");
                // The message probably expired; otherwise let them try again.
                if before == Some(AutomodStatus::Pending) && format!("{err:#}").contains("expired") { AutomodStatus::Expired } else { before.unwrap_or(AutomodStatus::Pending) }
            }
        };
        state().lock().automod.insert(message_id, status);
        crate::rt::request_redraw();
    });
}

/// Send a whisper to `login`. The sent whisper is shown like a received one.
pub async fn send_whisper(login: String, text: String) -> anyhow::Result<()> {
    let account = crate::config::account(Platform::Twitch).ok_or_else(|| anyhow::anyhow!("Sign in to Twitch to whisper"))?;
    let account = crate::auth::ensure_fresh(account).await;
    let login = login.trim_start_matches('@').to_lowercase();
    let known = WHISPER_IDS.get_or_init(Default::default).read().get(&login).cloned();
    let (to_id, to_name) = match known {
        Some(id) => (id, login.clone()),
        None => {
            let resp = helix(reqwest::Method::GET, &format!("/users?login={login}"), &account).send().await?;
            let v: Value = resp.json().await?;
            let u = v.pointer("/data/0").ok_or_else(|| anyhow::anyhow!("There's no Twitch user called {login}"))?;
            (s(u, "id"), s(u, "display_name"))
        }
    };
    let resp = helix(reqwest::Method::POST, &format!("/whispers?from_user_id={}&to_user_id={to_id}", account.user_id), &account).json(&json!({ "message": text })).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        let msg = v.get("message").and_then(Value::as_str).unwrap_or("").to_string();
        anyhow::bail!(match status {
            reqwest::StatusCode::UNAUTHORIZED => "Sign in to Twitch again to send whispers".to_string(),
            _ if msg.is_empty() => format!("Twitch refused the whisper ({status})"),
            _ => format!("Twitch refused the whisper: {msg}"),
        });
    }
    remember_whisper_id(&login, &to_id);
    push(Event::Whisper { incoming: false, other_id: to_id, other_login: login, other_name: to_name, text });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Account {
        Account {
            platform: Platform::Twitch,
            user_id: "1".into(),
            login: "me".into(),
            display_name: "Me".into(),
            avatar_url: None,
            access_token: String::new(),
            refresh_token: None,
            expires_at: None,
            mention_words: Vec::new(),
        }
    }

    #[test]
    fn parses_whispers_and_automod() {
        drain();
        let whisper: Value = serde_json::from_str(r#"{"metadata":{"message_type":"notification"},"payload":{"subscription":{"type":"user.whisper.message"},"event":{"from_user_id":"423374343","from_user_login":"glowingcarlton","from_user_name":"GlowingCarlton","to_user_id":"1","whisper_id":"x","whisper":{"text":"a secret"}}}}"#).unwrap();
        let hold: Value = serde_json::from_str(r#"{"payload":{"subscription":{"type":"automod.message.hold"},"event":{"broadcaster_user_id":"1337","user_id":"456","user_login":"baduser","user_name":"BadUser","message_id":"abc","message":{"text":"nope","fragments":[]},"reason":"automod","automod":{"category":"aggressive","level":1},"held_at":"2022-12-02T15:00:00Z"}}}"#).unwrap();
        let update: Value = serde_json::from_str(r#"{"payload":{"subscription":{"type":"automod.message.update"},"event":{"message_id":"abc","status":"Approved"}}}"#).unwrap();
        handle(&whisper, &me());
        handle(&hold, &me());
        assert_eq!(automod_status("abc"), Some(AutomodStatus::Pending));
        handle(&update, &me());
        assert_eq!(automod_status("abc"), Some(AutomodStatus::Allowed));
        let evs = drain();
        assert!(matches!(&evs[0], Event::Whisper { incoming: true, other_login, text, .. } if other_login == "glowingcarlton" && text == "a secret"));
        assert!(matches!(&evs[1], Event::AutomodHold { broadcaster_id, reason, .. } if broadcaster_id == "1337" && reason == "aggressive"));
    }
}
