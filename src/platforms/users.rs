//! User cards: profile details for a chatter, and moderation actions.
use crate::rt::BrowserUa;
use chrono::{DateTime, Local};
use serde_json::{Value, json};

use crate::config::Account;
use crate::model::{ChannelInfo, Platform};

/// What the user card shows beyond the chat messages themselves.
#[derive(Clone, Debug, Default)]
pub struct UserProfile {
    pub user_id: Option<String>,
    pub avatar_url: Option<String>,
    pub created: Option<DateTime<Local>>,
    pub followers: Option<u64>,
    pub following_since: Option<DateTime<Local>>,
    /// Months subscribed to this channel.
    pub sub_months: Option<u64>,
    pub sub_tier: Option<String>,
    pub bio: Option<String>,
    pub banned: bool,
    /// The chatter owns the channel.
    pub broadcaster: bool,
}

/// Look up a chatter's profile and their relation to `channel`.
pub async fn profile(channel: &ChannelInfo, login: &str) -> anyhow::Result<UserProfile> {
    let mut p = match channel.platform {
        Platform::Twitch => twitch(&channel.login, login).await?,
        Platform::Kick => kick(&channel.login, login).await?,
        Platform::YouTube | Platform::TikTok => UserProfile::default(),
    };
    p.broadcaster = channel.login.eq_ignore_ascii_case(login) || p.user_id.as_deref() == Some(channel.id.as_str());
    Ok(p)
}

fn date(v: Option<&Value>) -> Option<DateTime<Local>> {
    let s = v?.as_str()?;
    DateTime::parse_from_rfc3339(s).ok().map(|d| d.with_timezone(&Local)).or_else(|| {
        // Kick sometimes omits the offset.
        chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S").ok().map(|n| n.and_utc().with_timezone(&Local))
    })
}

fn string(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

async fn twitch(channel: &str, login: &str) -> anyhow::Result<UserProfile> {
    let http = crate::rt::http();
    let user: Value = http.get(format!("https://api.ivr.fi/v2/twitch/user?login={login}")).send().await?.json().await?;
    let user = user.get(0).cloned().unwrap_or(Value::Null);
    let mut p = UserProfile {
        user_id: string(user.get("id")),
        avatar_url: string(user.get("logo")),
        created: date(user.get("createdAt")),
        followers: user.get("followers").and_then(Value::as_u64),
        bio: string(user.get("bio")),
        banned: user.get("banned").and_then(Value::as_bool).unwrap_or(false),
        ..Default::default()
    };
    if let Ok(resp) = http.get(format!("https://api.ivr.fi/v2/twitch/subage/{login}/{channel}")).send().await {
        if let Ok(sub) = resp.json::<Value>().await {
            p.following_since = date(sub.get("followedAt"));
            if sub.get("meta").is_some_and(|m| !m.is_null()) {
                p.sub_months = sub.pointer("/cumulative/months").and_then(Value::as_u64);
                p.sub_tier = string(sub.pointer("/meta/tier"));
            } else if let Some(months) = sub.pointer("/cumulative/months").and_then(Value::as_u64).filter(|m| *m > 0) {
                // Subscribed before but not now.
                p.sub_tier = Some(format!("was for {months} months"));
            }
        }
    }
    Ok(p)
}

async fn kick(channel: &str, login: &str) -> anyhow::Result<UserProfile> {
    let resp = crate::rt::http()
        .get(crate::rt::kick_url(format!("https://kick.com/api/v2/channels/{channel}/users/{}", login.to_lowercase())))
        .browser_ua()
        .header("Accept", "application/json")
        .send()
        .await?;
    let v: Value = serde_json::from_str(&resp.text().await?)?;
    Ok(UserProfile {
        user_id: string(v.get("id")),
        avatar_url: string(v.get("profile_pic")),
        created: date(v.get("created_at")),
        following_since: date(v.get("following_since")),
        sub_months: v.get("subscribed_for").and_then(Value::as_u64).filter(|m| *m > 0),
        banned: v.get("banned").is_some_and(|b| !b.is_null() && b.as_bool() != Some(false)),
        ..Default::default()
    })
}

/// A moderation action against a chatter, as in Chatterino's user card.
#[derive(Clone, Debug, PartialEq)]
pub enum ModAction {
    /// Seconds.
    Timeout(u64),
    Ban,
    Unban,
    /// Delete one message by id.
    Delete(String),
}

impl ModAction {
    pub fn describe(&self, who: &str) -> String {
        match self {
            ModAction::Timeout(s) => format!("Timed out {who} for {}", short_duration(*s)),
            ModAction::Ban => format!("Banned {who}"),
            ModAction::Unban => format!("Unbanned {who}"),
            ModAction::Delete(_) => format!("Deleted a message from {who}"),
        }
    }
}

/// `30s`, `5m`, `1h`, `1d`, `1w`.
pub fn short_duration(secs: u64) -> String {
    match secs {
        s if s >= 604_800 && s % 604_800 == 0 => format!("{}w", s / 604_800),
        s if s >= 86_400 && s % 86_400 == 0 => format!("{}d", s / 86_400),
        s if s >= 3_600 && s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s >= 60 && s % 60 == 0 => format!("{}m", s / 60),
        s => format!("{s}s"),
    }
}

/// Carry out `action` on `user_id` in `channel` as the active account.
pub async fn moderate(channel: &ChannelInfo, user_id: &str, action: &ModAction) -> anyhow::Result<()> {
    let Some(account) = crate::config::account(channel.platform) else {
        anyhow::bail!("Sign in to {} to moderate", channel.platform.label());
    };
    let account = crate::auth::ensure_fresh(account).await;
    match channel.platform {
        Platform::Twitch => twitch_mod(channel, &account, user_id, action).await,
        Platform::Kick => kick_mod(channel, &account, user_id, action).await,
        Platform::YouTube => anyhow::bail!("Moderating YouTube chat isn't supported yet"),
        Platform::TikTok => anyhow::bail!("TikTok chat is read-only"),
    }
}

async fn error_text(resp: reqwest::Response) -> String {
    let status = resp.status();
    let v: Value = resp.json().await.unwrap_or(Value::Null);
    let msg = string(v.get("message")).unwrap_or_else(|| status.to_string());
    match status {
        reqwest::StatusCode::UNAUTHORIZED => format!("{msg} — sign in again to allow moderation"),
        reqwest::StatusCode::FORBIDDEN => format!("{msg} — you need to be a moderator here"),
        _ => msg,
    }
}

async fn twitch_mod(channel: &ChannelInfo, account: &Account, user_id: &str, action: &ModAction) -> anyhow::Result<()> {
    let client_id = crate::config::credentials().twitch_client_id;
    let base = "https://api.twitch.tv/helix/moderation";
    let q = format!("broadcaster_id={}&moderator_id={}", channel.id, account.user_id);
    let http = crate::rt::http();
    let req = match action {
        ModAction::Timeout(secs) => http.post(format!("{base}/bans?{q}")).json(&json!({ "data": { "user_id": user_id, "duration": secs } })),
        ModAction::Ban => http.post(format!("{base}/bans?{q}")).json(&json!({ "data": { "user_id": user_id } })),
        ModAction::Unban => http.delete(format!("{base}/bans?{q}&user_id={user_id}")),
        ModAction::Delete(id) => http.delete(format!("{base}/chat?{q}&message_id={id}")),
    };
    let resp = req.bearer_auth(&account.access_token).header("Client-Id", client_id).send().await?;
    if resp.status().is_success() { Ok(()) } else { anyhow::bail!(error_text(resp).await) }
}

async fn kick_mod(channel: &ChannelInfo, account: &Account, user_id: &str, action: &ModAction) -> anyhow::Result<()> {
    let base = "https://api.kick.com/public/v1";
    let broadcaster: u64 = channel.id.parse().unwrap_or(0);
    let user: u64 = user_id.parse().unwrap_or(0);
    let http = crate::rt::http();
    let req = match action {
        // Kick counts timeouts in minutes, at least one.
        ModAction::Timeout(secs) => http
            .post(format!("{base}/moderation/bans"))
            .json(&json!({ "broadcaster_user_id": broadcaster, "user_id": user, "duration": (secs / 60).max(1) })),
        ModAction::Ban => http.post(format!("{base}/moderation/bans")).json(&json!({ "broadcaster_user_id": broadcaster, "user_id": user })),
        ModAction::Unban => http.delete(format!("{base}/moderation/bans")).json(&json!({ "broadcaster_user_id": broadcaster, "user_id": user })),
        ModAction::Delete(id) => http.delete(format!("{base}/chat/{id}")),
    };
    let resp = req.bearer_auth(&account.access_token).header("Accept", "application/json").send().await?;
    if resp.status().is_success() { Ok(()) } else { anyhow::bail!(error_text(resp).await) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        assert_eq!(short_duration(1), "1s");
        assert_eq!(short_duration(30), "30s");
        assert_eq!(short_duration(300), "5m");
        assert_eq!(short_duration(3600), "1h");
        assert_eq!(short_duration(86_400), "1d");
        assert_eq!(short_duration(604_800), "1w");
    }

    #[test]
    #[ignore = "network"]
    fn twitch_profile() {
        let info = ChannelInfo {
            platform: Platform::Twitch,
            id: "71092938".into(),
            login: "xqc".into(),
            display_name: "xQc".into(),
            avatar_url: None,
            kick_chatroom_id: None,
            kick_channel_id: None,
            live: None,
            last_title: None,
        };
        let p = crate::rt::runtime().block_on(profile(&info, "forsen")).unwrap();
        assert!(p.user_id.is_some() && p.created.is_some(), "{p:?}");
    }
}
