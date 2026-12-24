//! Chatters the Twitch account you chat as has blocked. Their messages are hidden, as on Twitch.

use std::collections::HashSet;

use parking_lot::RwLock;
use serde_json::Value;

use crate::config::Account;
use crate::model::Platform;

pub const READ_SCOPE: &str = "user:read:blocked_users";
const URL: &str = "https://api.twitch.tv/helix/users/blocks";

/// The account the list belongs to, and the ids it has blocked.
static BLOCKED: RwLock<Option<(String, HashSet<String>)>> = RwLock::new(None);

pub fn is_blocked(user_id: &str) -> bool {
    !user_id.is_empty() && BLOCKED.read().as_ref().is_some_and(|(_, ids)| ids.contains(user_id))
}

fn request(method: reqwest::Method, account: &Account) -> reqwest::RequestBuilder {
    crate::rt::http().request(method, URL).bearer_auth(&account.access_token).header("Client-Id", crate::config::credentials().twitch_client_id)
}

/// Load the list for the account you chat as now. Call at startup and whenever accounts change.
pub fn reload() {
    let account = crate::config::account(Platform::Twitch);
    {
        let mut b = BLOCKED.write();
        if b.as_ref().map(|(id, _)| id.as_str()) != account.as_ref().map(|a| a.user_id.as_str()) {
            *b = None;
        }
    }
    let Some(account) = account else { return };
    crate::rt::spawn(async move {
        let account = crate::auth::ensure_fresh(account).await;
        match fetch(&account).await {
            Ok(ids) => {
                // Another account may have been chosen meanwhile.
                if crate::config::account(Platform::Twitch).is_some_and(|a| a.user_id == account.user_id) {
                    *BLOCKED.write() = Some((account.user_id, ids));
                    crate::rt::request_redraw();
                }
            }
            Err(err) => log::info!("could not load the Twitch block list: {err:#}"),
        }
    });
}

async fn fetch(account: &Account) -> anyhow::Result<HashSet<String>> {
    let mut ids = HashSet::new();
    let mut after = String::new();
    loop {
        let mut req = request(reqwest::Method::GET, account).query(&[("broadcaster_id", account.user_id.as_str()), ("first", "100")]);
        if !after.is_empty() {
            req = req.query(&[("after", after.as_str())]);
        }
        let v: Value = req.send().await?.error_for_status()?.json().await?;
        let page = v.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        ids.extend(page.iter().filter_map(|u| u.get("user_id").and_then(Value::as_str)).map(str::to_string));
        match v.pointer("/pagination/cursor").and_then(Value::as_str) {
            Some(c) if !c.is_empty() && !page.is_empty() => after = c.to_string(),
            _ => return Ok(ids),
        }
    }
}

/// Block or unblock a chatter on Twitch.
pub async fn set(user_id: &str, block: bool) -> anyhow::Result<()> {
    let account = crate::config::account(Platform::Twitch).ok_or_else(|| anyhow::anyhow!("Sign in to Twitch to block chatters"))?;
    let account = crate::auth::ensure_fresh(account).await;
    let method = if block { reqwest::Method::PUT } else { reqwest::Method::DELETE };
    let resp = request(method, &account).query(&[("target_user_id", user_id)]).send().await?;
    let status = resp.status();
    if !status.is_success() {
        if status == reqwest::StatusCode::UNAUTHORIZED {
            anyhow::bail!("Sign in to Twitch again in Settings to block chatters");
        }
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        anyhow::bail!("Twitch refused: {}", v.get("message").and_then(Value::as_str).unwrap_or(status.as_str()));
    }
    let mut b = BLOCKED.write();
    let (owner, ids) = b.get_or_insert_with(|| (account.user_id.clone(), HashSet::new()));
    if *owner == account.user_id {
        if block {
            ids.insert(user_id.to_string());
        } else {
            ids.remove(user_id);
        }
    }
    Ok(())
}
