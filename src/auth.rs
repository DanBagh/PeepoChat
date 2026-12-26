//! Account login flows.
//!
//! * Twitch: OAuth device code grant (public client, no secret).
//! * Kick: OAuth 2.1 authorization code + PKCE with a loopback redirect.
//! * YouTube: Google installed-app OAuth (loopback + PKCE).
//!
//! In the browser build Twitch uses the implicit flow and Kick the code flow
//! with its token exchange on the site's Worker (see [`web`]); YouTube isn't
//! offered there yet.
//!
//! Tokens are stored in the config by [`store`]; nothing here persists on its own.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use base64::Engine;
use rand::Rng;
use serde_json::Value;
use sha2::Digest;

use crate::config::Account;
use crate::model::Platform;

/// Shown to the user during a device-code login (Twitch).
#[derive(Clone, Debug)]
pub struct DeviceCodePrompt {
    pub verification_uri: String,
    pub user_code: String,
}

pub const TWITCH_SCOPES: &str = "chat:read chat:edit user:read:chat user:write:chat moderator:manage:banned_users moderator:manage:chat_messages user:read:emotes user:read:whispers user:manage:whispers moderator:manage:automod user:read:blocked_users user:manage:blocked_users channel:manage:moderators channel:manage:vips moderator:manage:chat_settings moderator:manage:shield_mode moderator:manage:unban_requests user:read:follows user:read:moderated_channels";
const KICK_SCOPES: &str = "user:read chat:write moderation:ban moderation:chat_message:manage";
const GOOGLE_SCOPES: &str = "https://www.googleapis.com/auth/youtube.force-ssl";
const KICK_PORT: u16 = 47823;
const GOOGLE_PORT: u16 = 47824;
const LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// Log in to `platform`. Opens the system browser. For device-code flows,
/// `on_prompt` is called with the code to show the user.
pub async fn login(
    platform: Platform,
    on_prompt: Box<dyn Fn(DeviceCodePrompt) + Send + Sync>,
) -> anyhow::Result<Account> {
    #[cfg(target_family = "wasm")]
    let _ = on_prompt;
    match platform {
        #[cfg(target_family = "wasm")]
        Platform::Twitch => web::twitch_login().await,
        #[cfg(not(target_family = "wasm"))]
        Platform::Twitch => twitch_login(on_prompt).await,
        #[cfg(target_family = "wasm")]
        Platform::Kick => web::kick_login().await,
        #[cfg(not(target_family = "wasm"))]
        Platform::Kick => kick_login().await,
        #[cfg(target_family = "wasm")]
        Platform::YouTube => bail!("Signing in to YouTube isn't available in the browser yet"),
        #[cfg(not(target_family = "wasm"))]
        Platform::YouTube => google_login().await,
        Platform::TikTok => anyhow::bail!("TikTok chat is read-only; there is nothing to sign in to"),
    }
}

/// Persist an account into the config and save it to disk.
pub fn store(account: Account) {
    crate::config::config().write().accounts.upsert(account);
    crate::config::save();
}

/// Refresh / validate a stored account; returns the updated account.
pub async fn refresh(account: Account) -> anyhow::Result<Account> {
    match account.platform {
        Platform::Twitch => twitch_refresh(account).await,
        Platform::Kick | Platform::YouTube | Platform::TikTok => {
            let still_valid = account.expires_at.is_some_and(|e| e > now() + 120);
            if still_valid || account.expires_at.is_none() && account.refresh_token.is_none() {
                return Ok(account);
            }
            oauth_refresh(account).await
        }
    }
}

/// One refresh at a time. Refresh tokens are single use (Twitch for apps
/// without a secret, Kick always), so when several chats connected at once
/// and each refreshed the same expired token, only the first worked; the
/// rest were turned down and those chats asked to sign in again.
static REFRESHING: std::sync::LazyLock<futures::lock::Mutex<()>> = std::sync::LazyLock::new(|| futures::lock::Mutex::new(()));

/// Refresh if needed and store the result when the token changed. Never
/// fails: on error the account is returned unchanged.
pub async fn ensure_fresh(account: Account) -> Account {
    let _one_at_a_time = REFRESHING.lock().await;
    // The caller's copy may be older than a refresh that finished while it
    // waited, so work from the account as it is stored now.
    let account = crate::config::config().read().accounts.list.iter().find(|a| a.platform == account.platform && a.user_id == account.user_id).cloned().unwrap_or(account);
    let before = account.access_token.clone();
    match refresh(account.clone()).await {
        Ok(a) => {
            if a.access_token != before || a.expires_at != account.expires_at {
                store(a.clone());
            }
            a
        }
        Err(err) => {
            log::warn!("could not refresh {} token: {err:#}", account.platform.label());
            account
        }
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

/// POST a form, returning (status, json body).
async fn post_form(url: &str, form: &[(&str, &str)]) -> anyhow::Result<(reqwest::StatusCode, Value)> {
    let resp = crate::rt::http().post(url).form(form).send().await?;
    let status = resp.status();
    let body = resp.text().await.unwrap_or_default();
    let json = serde_json::from_str(&body).unwrap_or_else(|_| Value::String(body));
    Ok((status, json))
}

fn str_field(v: &Value, k: &str) -> Option<String> {
    match v.get(k)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn error_text(v: &Value) -> String {
    for k in ["error_description", "message", "error"] {
        if let Some(s) = v.get(k).and_then(|v| v.as_str()) {
            return s.to_string();
        }
    }
    v.to_string()
}

/// Apply a token endpoint response onto an account.
fn apply_token(account: &mut Account, tok: &Value) -> anyhow::Result<()> {
    account.access_token = str_field(tok, "access_token").ok_or_else(|| anyhow!("no access_token in response"))?;
    if let Some(r) = str_field(tok, "refresh_token") {
        account.refresh_token = Some(r);
    }
    account.expires_at = tok.get("expires_in").and_then(|v| v.as_i64()).map(|s| now() + s);
    Ok(())
}

// ---------------------------------------------------------------------------
// Twitch — device code grant
// ---------------------------------------------------------------------------

async fn twitch_login(on_prompt: Box<dyn Fn(DeviceCodePrompt) + Send + Sync>) -> anyhow::Result<Account> {
    let client_id = crate::config::credentials().twitch_client_id;
    if client_id.is_empty() {
        bail!("This build has no Twitch client id. Set PEEPOCHAT_TWITCH_CLIENT_ID in .env and rebuild.");
    }
    let (status, dev) =
        post_form("https://id.twitch.tv/oauth2/device", &[("client_id", &client_id), ("scopes", TWITCH_SCOPES)]).await?;
    if !status.is_success() {
        bail!("Twitch device authorization failed: {}", error_text(&dev));
    }
    let device_code = str_field(&dev, "device_code").context("missing device_code")?;
    let user_code = str_field(&dev, "user_code").unwrap_or_default();
    let verification_uri =
        str_field(&dev, "verification_uri").unwrap_or_else(|| "https://www.twitch.tv/activate".to_string());
    let mut interval = dev.get("interval").and_then(|v| v.as_u64()).unwrap_or(5).max(1);
    let expires_in = dev.get("expires_in").and_then(|v| v.as_u64()).unwrap_or(1800);

    on_prompt(DeviceCodePrompt { verification_uri: verification_uri.clone(), user_code });
    crate::rt::open_url(&verification_uri);

    let deadline = crate::rt::Instant::now() + Duration::from_secs(expires_in.min(LOGIN_TIMEOUT.as_secs()));
    let token = loop {
        crate::rt::sleep(Duration::from_secs(interval)).await;
        if crate::rt::Instant::now() > deadline {
            bail!("Twitch login timed out");
        }
        let (status, tok) = post_form(
            "https://id.twitch.tv/oauth2/token",
            &[
                ("client_id", &client_id),
                ("scopes", TWITCH_SCOPES),
                ("device_code", &device_code),
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ],
        )
        .await?;
        if status.is_success() {
            break tok;
        }
        let err = error_text(&tok);
        match err.as_str() {
            "authorization_pending" => continue,
            "slow_down" => interval += 5,
            e if e.contains("invalid device code") || e.contains("expired") => bail!("Twitch login expired, try again"),
            e if e.contains("access_denied") || e.contains("denied") => bail!("Twitch login was denied"),
            e => bail!("Twitch login failed: {e}"),
        }
    };

    let mut account = new_account(Platform::Twitch);
    apply_token(&mut account, &token)?;
    twitch_user(&client_id, account).await
}

fn new_account(platform: Platform) -> Account {
    Account {
        mention_words: Vec::new(),
        platform,
        user_id: String::new(),
        login: String::new(),
        display_name: String::new(),
        avatar_url: None,
        access_token: String::new(),
        refresh_token: None,
        expires_at: None,
    }
}

/// Fill in who `account`'s token belongs to.
async fn twitch_user(client_id: &str, mut account: Account) -> anyhow::Result<Account> {
    let resp = crate::rt::http()
        .get("https://api.twitch.tv/helix/users")
        .header("Client-Id", client_id)
        .bearer_auth(&account.access_token)
        .send()
        .await?;
    let status = resp.status();
    let users: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        bail!("Twitch user lookup failed: {}", error_text(&users));
    }
    let u = users.get("data").and_then(|d| d.get(0)).context("Twitch returned no user")?;
    account.user_id = str_field(u, "id").unwrap_or_default();
    account.login = str_field(u, "login").unwrap_or_default();
    account.display_name = str_field(u, "display_name").unwrap_or_else(|| account.login.clone());
    account.avatar_url = str_field(u, "profile_image_url").filter(|s| !s.is_empty());
    Ok(account)
}

async fn twitch_refresh(mut account: Account) -> anyhow::Result<Account> {
    // Checked recently and good for a while yet: skip asking Twitch again, so chats opening together don't each wait for a check.
    if account.expires_at.is_some_and(|e| e > now() + 600) {
        return Ok(account);
    }
    let resp = crate::rt::http()
        .get("https://id.twitch.tv/oauth2/validate")
        .header("Authorization", format!("OAuth {}", account.access_token))
        .send()
        .await?;
    if resp.status().is_success() {
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        if let Some(secs) = v.get("expires_in").and_then(|v| v.as_i64()) {
            if secs > 0 {
                account.expires_at = Some(now() + secs);
            }
        }
        return Ok(account);
    }
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
        bail!("Twitch token validation failed: {}", resp.status());
    }
    let refresh = account.refresh_token.clone().context("Twitch session expired; log in again")?;
    let client_id = crate::config::credentials().twitch_client_id;
    if client_id.is_empty() {
        bail!("No Twitch client id configured; cannot refresh the session");
    }
    let (status, tok) = post_form(
        "https://id.twitch.tv/oauth2/token",
        &[("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", &client_id)],
    )
    .await?;
    if !status.is_success() {
        bail!("Twitch session expired; log in again ({})", error_text(&tok));
    }
    apply_token(&mut account, &tok)?;
    Ok(account)
}

// ---------------------------------------------------------------------------
// Kick / Google — refresh_token grant
// ---------------------------------------------------------------------------

async fn oauth_refresh(mut account: Account) -> anyhow::Result<Account> {
    let refresh = account.refresh_token.clone().context("session expired; log in again")?;
    #[cfg(target_family = "wasm")]
    if account.platform == Platform::Kick {
        let (status, tok) = web::worker_post("/api/auth/kick/refresh", serde_json::json!({ "refresh_token": refresh })).await?;
        if !status.is_success() {
            bail!("Kick session expired; log in again ({})", error_text(&tok));
        }
        apply_token(&mut account, &tok)?;
        return Ok(account);
    }
    let creds = crate::config::credentials();
    let (url, id, secret) = match account.platform {
        Platform::Kick => ("https://id.kick.com/oauth/token", creds.kick_client_id, creds.kick_client_secret),
        Platform::YouTube => ("https://oauth2.googleapis.com/token", creds.google_client_id, creds.google_client_secret),
        Platform::Twitch | Platform::TikTok => unreachable!(),
    };
    if id.is_empty() {
        bail!("No {} client id configured; cannot refresh the session", account.platform.label());
    }
    let mut form = vec![("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", id.as_str())];
    if !secret.is_empty() {
        form.push(("client_secret", secret.as_str()));
    }
    let (status, tok) = post_form(url, &form).await?;
    if !status.is_success() {
        bail!("{} session expired; log in again ({})", account.platform.label(), error_text(&tok));
    }
    apply_token(&mut account, &tok)?;
    Ok(account)
}

// ---------------------------------------------------------------------------
// Loopback + PKCE helper
// ---------------------------------------------------------------------------

pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
    pub state: String,
}

pub fn pkce() -> Pkce {
    let mut rng = rand::rng();
    let verifier: String = (&mut rng).sample_iter(&rand::distr::Alphanumeric).take(64).map(char::from).collect();
    let state: String = (&mut rng).sample_iter(&rand::distr::Alphanumeric).take(32).map(char::from).collect();
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    Pkce { verifier, challenge, state }
}

const DONE_PAGE: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>PeepoChat</title></head>\
<body style=\"font-family:sans-serif;background:#18181b;color:#efeff1;display:flex;align-items:center;justify-content:center;height:100vh;margin:0\">\
<div style=\"text-align:center\"><h2>Logged in to PeepoChat</h2><p>You can close this tab.</p></div></body></html>";

/// Bind `127.0.0.1:port`, open `authorize_url` in the browser and wait (up to
/// 5 minutes) for the redirect to `/callback`. Returns the `code`.
#[cfg(target_family = "wasm")]
pub async fn loopback_authorize(_port: u16, _authorize_url: &str, _expected_state: &str) -> anyhow::Result<String> {
    // Needs a redirect page and a server-side token exchange (see web/README.md).
    bail!("Signing in to this platform isn't available in the browser yet")
}

#[cfg(not(target_family = "wasm"))]
pub async fn loopback_authorize(port: u16, authorize_url: &str, expected_state: &str) -> anyhow::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| format!("could not listen on 127.0.0.1:{port} (is another login in progress?)"))?;
    crate::rt::open_url(authorize_url);
    crate::rt::timeout(LOGIN_TIMEOUT, async {
        loop {
            let (mut sock, _) = listener.accept().await?;
            let mut buf = Vec::with_capacity(2048);
            let mut chunk = [0u8; 2048];
            // Read the request head.
            loop {
                let n = match crate::rt::timeout(Duration::from_secs(10), sock.read(&mut chunk)).await {
                    Ok(Ok(n)) => n,
                    _ => 0,
                };
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 16 * 1024 {
                    break;
                }
            }
            let head = String::from_utf8_lossy(&buf);
            let target = head.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/").to_string();
            let url = url::Url::parse(&format!("http://localhost{target}"))?;
            if url.path() != "/callback" {
                let _ = sock
                    .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                    .await;
                continue;
            }
            let q: std::collections::HashMap<String, String> = url.query_pairs().into_owned().collect();
            let respond = |body: &str| {
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            if let Some(err) = q.get("error") {
                let desc = q.get("error_description").cloned().unwrap_or_default();
                let _ = sock.write_all(respond("<h2>Login failed</h2><p>You can close this tab.</p>").as_bytes()).await;
                bail!("authorization failed: {err} {desc}");
            }
            if q.get("state").map(String::as_str) != Some(expected_state) {
                let _ = sock.write_all(respond("<h2>Login failed (state mismatch)</h2>").as_bytes()).await;
                bail!("authorization failed: state mismatch");
            }
            let Some(code) = q.get("code").cloned() else {
                let _ = sock.write_all(respond("<h2>Login failed (no code)</h2>").as_bytes()).await;
                bail!("authorization failed: no code returned");
            };
            let _ = sock.write_all(respond(DONE_PAGE).as_bytes()).await;
            let _ = sock.shutdown().await;
            return Ok(code);
        }
    })
    .await
    .map_err(|_| anyhow!("login timed out after 5 minutes"))?
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect::<String>().replace('+', "%20")
}

// ---------------------------------------------------------------------------
// Kick
// ---------------------------------------------------------------------------

async fn kick_login() -> anyhow::Result<Account> {
    let creds = crate::config::credentials();
    if creds.kick_client_id.is_empty() || creds.kick_client_secret.is_empty() {
        bail!(
            "This build has no Kick app credentials. Set PEEPOCHAT_KICK_CLIENT_ID and PEEPOCHAT_KICK_CLIENT_SECRET in .env and rebuild."
        );
    }
    let redirect = format!("http://localhost:{KICK_PORT}/callback");
    let p = pkce();
    let auth_url = format!(
        "https://id.kick.com/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
        enc(&creds.kick_client_id),
        enc(&redirect),
        enc(KICK_SCOPES),
        p.challenge,
        p.state
    );
    let code = loopback_authorize(KICK_PORT, &auth_url, &p.state).await?;
    let (status, tok) = post_form(
        "https://id.kick.com/oauth/token",
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &creds.kick_client_id),
            ("client_secret", &creds.kick_client_secret),
            ("redirect_uri", &redirect),
            ("code_verifier", &p.verifier),
            ("code", &code),
        ],
    )
    .await?;
    if !status.is_success() {
        bail!("Kick token exchange failed: {}", error_text(&tok));
    }
    let mut account = new_account(Platform::Kick);
    apply_token(&mut account, &tok)?;
    kick_user(account).await
}

/// Fill in who `account`'s token belongs to.
async fn kick_user(mut account: Account) -> anyhow::Result<Account> {
    let resp = crate::rt::http()
        .get("https://api.kick.com/public/v1/users")
        .bearer_auth(&account.access_token)
        .header("Accept", "application/json")
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        bail!("Kick user lookup failed: {}", error_text(&v));
    }
    let u = v.get("data").and_then(|d| d.get(0)).context("Kick returned no user")?;
    account.user_id = str_field(u, "user_id").unwrap_or_default();
    let name = str_field(u, "name").unwrap_or_default();
    account.login = name.to_lowercase();
    account.display_name = name;
    account.avatar_url = str_field(u, "profile_picture").filter(|s| !s.is_empty());
    Ok(account)
}

// ---------------------------------------------------------------------------
// YouTube (Google)
// ---------------------------------------------------------------------------

async fn google_login() -> anyhow::Result<Account> {
    let creds = crate::config::credentials();
    if creds.google_client_id.is_empty() {
        bail!(
            "This build has no Google OAuth client. Set PEEPOCHAT_GOOGLE_CLIENT_ID and PEEPOCHAT_GOOGLE_CLIENT_SECRET in .env and rebuild."
        );
    }
    let redirect = format!("http://localhost:{GOOGLE_PORT}/callback");
    let p = pkce();
    let auth_url = format!(
        "https://accounts.google.com/o/oauth2/v2/auth?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}&access_type=offline&prompt=consent",
        enc(&creds.google_client_id),
        enc(&redirect),
        enc(GOOGLE_SCOPES),
        p.challenge,
        p.state
    );
    let code = loopback_authorize(GOOGLE_PORT, &auth_url, &p.state).await?;
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("client_id", creds.google_client_id.as_str()),
        ("redirect_uri", redirect.as_str()),
        ("code_verifier", p.verifier.as_str()),
        ("code", code.as_str()),
    ];
    if !creds.google_client_secret.is_empty() {
        form.push(("client_secret", creds.google_client_secret.as_str()));
    }
    let (status, tok) = post_form("https://oauth2.googleapis.com/token", &form).await?;
    if !status.is_success() {
        bail!("Google token exchange failed: {}", error_text(&tok));
    }
    let mut account = new_account(Platform::YouTube);
    apply_token(&mut account, &tok)?;

    let resp = crate::rt::http()
        .get("https://www.googleapis.com/youtube/v3/channels")
        .query(&[("part", "snippet"), ("mine", "true")])
        .bearer_auth(&account.access_token)
        .send()
        .await?;
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v.get("error").map(error_text).unwrap_or_else(|| status.to_string());
        bail!("YouTube channel lookup failed: {msg}");
    }
    let item = v
        .get("items")
        .and_then(|i| i.get(0))
        .context("This Google account has no YouTube channel")?;
    let snippet = item.get("snippet").cloned().unwrap_or(Value::Null);
    account.user_id = str_field(item, "id").unwrap_or_default();
    account.display_name = str_field(&snippet, "title").unwrap_or_default();
    account.login = str_field(&snippet, "customUrl").unwrap_or_else(|| account.display_name.clone());
    account.avatar_url = snippet
        .get("thumbnails")
        .and_then(|t| t.get("medium").or_else(|| t.get("default")))
        .and_then(|t| str_field(t, "url"));
    Ok(account)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_is_s256() {
        let p = pkce();
        assert_eq!(p.verifier.len(), 64);
        let expect = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(p.verifier.as_bytes()));
        assert_eq!(p.challenge, expect);
        assert!(!p.challenge.contains('='));
    }

    #[test]
    fn encodes_scopes() {
        assert_eq!(enc("user:read chat:write"), "user%3Aread%20chat%3Awrite");
    }
}

// ---------------------------------------------------------------------------
// Browser build
// ---------------------------------------------------------------------------

/// Sign-in in the browser. The authorize page opens in a pop-up; it
/// redirects to `/auth/<platform>` on this site, a static page that passes
/// what it got back over a `BroadcastChannel` and closes (the pop-up can't
/// rely on `window.opener`: sign-in pages may cut it off).
#[cfg(target_family = "wasm")]
pub(crate) mod web {
    use std::collections::HashMap;

    use anyhow::{Context, bail};
    use futures::StreamExt;
    use serde_json::Value;
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    use super::{KICK_SCOPES, LOGIN_TIMEOUT, TWITCH_SCOPES, enc, error_text, new_account, pkce};
    use crate::model::Platform;
    use crate::config::Account;

    const CHANNEL: &str = "peepochat-auth";

    fn origin() -> String {
        web_sys::window().and_then(|w| w.location().origin().ok()).unwrap_or_default()
    }

    fn random_state() -> String {
        use rand::Rng;
        rand::rng().sample_iter(&rand::distr::Alphanumeric).take(32).map(char::from).collect()
    }

    /// Open `url` in a pop-up and wait for `/auth/<platform>` to report back
    /// with `state`. Returns the query and fragment parameters it got.
    async fn authorize(url: &str, platform: &str, state: &str) -> anyhow::Result<HashMap<String, String>> {
        let window = web_sys::window().context("no window")?;
        // Listen before opening, so a fast answer isn't missed.
        let channel = web_sys::BroadcastChannel::new(CHANNEL).map_err(|_| anyhow::anyhow!("this browser can't do sign-in (no BroadcastChannel)"))?;
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<String>();
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
            if let Some(s) = e.data().as_string() {
                let _ = tx.unbounded_send(s);
            }
        });
        channel.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        let popup = window
            .open_with_url_and_target_and_features(url, "peepochat-auth", "popup,width=520,height=760")
            .ok()
            .flatten();
        if popup.is_none() {
            channel.close();
            bail!("The sign-in window was blocked. Allow pop-ups for this site and try again.");
        }
        let wait = async {
            while let Some(msg) = rx.next().await {
                let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&msg) else { continue };
                let params: HashMap<String, String> =
                    map.into_iter().filter_map(|(k, v)| v.as_str().map(|v| (k, v.to_string()))).collect();
                if params.get("platform").map(String::as_str) != Some(platform) || params.get("state").map(String::as_str) != Some(state) {
                    continue;
                }
                return Ok(params);
            }
            bail!("sign-in was interrupted")
        };
        let res = crate::rt::timeout(LOGIN_TIMEOUT, wait).await;
        channel.set_onmessage(None);
        channel.close();
        drop(on_message);
        let params = res.map_err(|_| anyhow::anyhow!("sign-in timed out after 5 minutes"))??;
        if let Some(err) = params.get("error") {
            let desc = params.get("error_description").cloned().unwrap_or_default();
            if err == "access_denied" {
                bail!("Sign-in was cancelled");
            }
            bail!("authorization failed: {err} {desc}");
        }
        Ok(params)
    }

    /// Twitch's implicit flow: the token comes back in the redirect's fragment.
    /// There is no refresh token, so the user signs in again when it expires.
    pub async fn twitch_login() -> anyhow::Result<Account> {
        let client_id = crate::config::credentials().twitch_client_id;
        if client_id.is_empty() {
            bail!("This build has no Twitch client id.");
        }
        let state = random_state();
        let redirect = format!("{}/auth/twitch", origin());
        let url = format!(
            "https://id.twitch.tv/oauth2/authorize?response_type=token&client_id={}&redirect_uri={}&scope={}&state={}",
            enc(&client_id),
            enc(&redirect),
            enc(TWITCH_SCOPES),
            state
        );
        let params = authorize(&url, "twitch", &state).await?;
        let token = params.get("access_token").filter(|t| !t.is_empty()).context("Twitch sent no token")?;
        let mut account = new_account(Platform::Twitch);
        account.access_token = token.clone();
        let account = super::twitch_user(&client_id, account).await?;
        // The redirect doesn't say when the token expires; validating does.
        super::twitch_refresh(account).await
    }

    /// Kick's code flow with PKCE. The code is exchanged on the site's Worker,
    /// which holds the client secret.
    pub async fn kick_login() -> anyhow::Result<Account> {
        let client_id = crate::config::credentials().kick_client_id;
        if client_id.is_empty() {
            bail!("This build has no Kick client id.");
        }
        let redirect = format!("{}/auth/kick", origin());
        let p = pkce();
        let url = format!(
            "https://id.kick.com/oauth/authorize?response_type=code&client_id={}&redirect_uri={}&scope={}&code_challenge={}&code_challenge_method=S256&state={}",
            enc(&client_id),
            enc(&redirect),
            enc(KICK_SCOPES),
            p.challenge,
            p.state
        );
        let params = authorize(&url, "kick", &p.state).await?;
        let code = params.get("code").filter(|c| !c.is_empty()).context("Kick sent no code")?;
        let (status, tok) = worker_post(
            "/api/auth/kick/token",
            serde_json::json!({ "code": code, "code_verifier": p.verifier, "redirect_uri": redirect }),
        )
        .await?;
        if !status.is_success() {
            bail!("Kick token exchange failed: {}", error_text(&tok));
        }
        let mut account = new_account(Platform::Kick);
        super::apply_token(&mut account, &tok)?;
        super::kick_user(account).await
    }

    /// POST JSON to one of the site Worker's routes.
    pub async fn worker_post(path: &str, body: Value) -> anyhow::Result<(reqwest::StatusCode, Value)> {
        let resp = crate::rt::http().post(format!("{}{path}", origin())).json(&body).send().await?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let json = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Ok((status, json))
    }
}
