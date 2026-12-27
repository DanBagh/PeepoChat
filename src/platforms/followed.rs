//! The Twitch channels the account you chat as follows, live ones first. Kick has no way for other apps to ask.

use std::collections::HashMap;
use std::time::Duration;

use parking_lot::Mutex;
use serde_json::Value;

use crate::config::Account;
use crate::model::Platform;
use crate::rt::Instant;

const HELIX: &str = "https://api.twitch.tv/helix";
/// Pages of 100 channels read at most.
const PAGES: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub struct Followed {
    pub id: String,
    pub login: String,
    pub name: String,
    pub avatar: Option<String>,
    /// Viewers and the category, while live.
    pub live: Option<(u64, String)>,
}

/// The last list, by account, so opening the dialog again shows it at once.
static CACHE: Mutex<Option<(String, Instant, Vec<Followed>)>> = Mutex::new(None);

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

async fn get(account: &Account, path: &str, query: &[(&str, &str)]) -> anyhow::Result<Value> {
    let resp = crate::rt::http()
        .get(format!("{HELIX}{path}"))
        .query(query)
        .bearer_auth(&account.access_token)
        .header("Client-Id", crate::config::credentials().twitch_client_id)
        .send()
        .await?;
    if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        anyhow::bail!("Sign in to Twitch again to see the channels you follow");
    }
    Ok(resp.error_for_status()?.json().await?)
}

async fn pages(account: &Account, path: &str) -> anyhow::Result<Vec<Value>> {
    let mut out = Vec::new();
    let mut after = String::new();
    for _ in 0..PAGES {
        let mut query = vec![("user_id", account.user_id.as_str()), ("first", "100")];
        if !after.is_empty() {
            query.push(("after", &after));
        }
        let v = get(account, path, &query).await?;
        out.extend(v.get("data").and_then(Value::as_array).cloned().unwrap_or_default());
        after = v.pointer("/pagination/cursor").and_then(Value::as_str).unwrap_or_default().to_string();
        if after.is_empty() {
            break;
        }
    }
    Ok(out)
}

/// Live channels by viewers, then the rest by name.
fn merge(follows: &[Value], streams: &[Value]) -> Vec<Followed> {
    let live: HashMap<String, (u64, String)> =
        streams.iter().map(|s| (text(s, "user_id"), (s.get("viewer_count").and_then(Value::as_u64).unwrap_or(0), text(s, "game_name")))).collect();
    let mut out: Vec<Followed> = follows
        .iter()
        .map(|f| {
            let id = text(f, "broadcaster_id");
            Followed { live: live.get(&id).cloned(), id, login: text(f, "broadcaster_login"), name: text(f, "broadcaster_name"), avatar: None }
        })
        .collect();
    out.sort_by(|a, b| b.live.as_ref().map(|l| l.0).cmp(&a.live.as_ref().map(|l| l.0)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out
}

/// The list as last loaded, if it's this account's.
pub fn cached() -> Option<Vec<Followed>> {
    let me = crate::config::account(Platform::Twitch)?.user_id;
    CACHE.lock().as_ref().filter(|(who, ..)| *who == me).map(|(_, _, list)| list.clone())
}

pub async fn load() -> anyhow::Result<Vec<Followed>> {
    let Some(account) = crate::config::account(Platform::Twitch) else { return Ok(Vec::new()) };
    if let Some((who, at, list)) = CACHE.lock().as_ref() {
        if *who == account.user_id && at.elapsed() < Duration::from_secs(60) {
            return Ok(list.clone());
        }
    }
    let account = crate::auth::ensure_fresh(account).await;
    let (follows, streams) = futures::try_join!(pages(&account, "/channels/followed"), pages(&account, "/streams/followed"))?;
    let mut list = merge(&follows, &streams);
    for chunk in list.chunks_mut(100) {
        let ids: Vec<(&str, &str)> = chunk.iter().map(|f| ("id", f.id.as_str())).collect();
        // Pictures are only decoration, so the list is shown without them if this fails.
        let Ok(v) = get(&account, "/users", &ids).await else { break };
        let pictures: HashMap<String, String> = v.get("data").and_then(Value::as_array).into_iter().flatten().map(|u| (text(u, "id"), text(u, "profile_image_url"))).collect();
        for f in chunk {
            f.avatar = pictures.get(&f.id).filter(|u| !u.is_empty()).cloned();
        }
    }
    *CACHE.lock() = Some((account.user_id, Instant::now(), list.clone()));
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::merge;
    use serde_json::json;

    #[test]
    fn live_channels_come_first() {
        let f = |id: &str, name: &str| json!({"broadcaster_id": id, "broadcaster_login": name.to_lowercase(), "broadcaster_name": name});
        let follows = [f("1", "zed"), f("2", "Anna"), f("3", "small"), f("4", "Big")];
        let streams = [json!({"user_id": "3", "viewer_count": 5, "game_name": "Chess"}), json!({"user_id": "4", "viewer_count": 900, "game_name": "Art"})];
        let list = merge(&follows, &streams);
        assert_eq!(list.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Big", "small", "Anna", "zed"]);
        assert_eq!(list[1].live, Some((5, "Chess".to_string())));
    }
}
