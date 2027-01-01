//! Channel points: your balance in a Twitch channel, its rewards, and redeeming them.
//!
//! Twitch has no way for other apps to do this, and turns away PeepoChat's own sign-in. So it takes one more sign-in, approved on twitch.tv as Twitch's app for TVs, which is only used here.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, bail};
use parking_lot::RwLock;
use serde_json::{Value, json};

use crate::model::Platform;

const TV_CLIENT_ID: &str = "ue6666qo983tsx6so1t0vnawi233wa";
const SCOPES: &str = "chat:read chat:edit channel:read:redemptions";

const UNREACHED: &str = "Couldn't reach Twitch";

/// What you can do with a reward here.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Custom,
    Highlight,
    SubOnly,
    RandomEmote,
    /// Needs an emote picked, which Twitch's own page does.
    Elsewhere,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Reward {
    pub kind: Kind,
    id: String,
    pub title: String,
    pub prompt: String,
    pub cost: u64,
    /// As `0xRRGGBBAA`.
    pub color: u32,
    pub image: Option<String>,
    pub needs_text: bool,
    /// Why it can't be redeemed now.
    pub closed: Option<&'static str>,
}

#[derive(Clone, Default, Debug)]
pub struct Shop {
    /// What the channel calls its points.
    pub name: Option<String>,
    pub icon: Option<String>,
    pub balance: u64,
    pub rewards: Vec<Reward>,
}

/// Signing in for points, which goes on while you're in the browser.
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Login {
    #[default]
    Idle,
    Starting,
    /// Approve this code on this page.
    Code { code: String, url: String },
    Failed(String),
}

static LOGIN: RwLock<Login> = RwLock::new(Login::Idle);
/// The sign-in going on, to stop it.
static WORK: RwLock<Option<tokio::task::AbortHandle>> = RwLock::new(None);
/// Balances by channel id, for the account they belong to.
static BALANCES: RwLock<Option<(String, HashMap<String, u64>)>> = RwLock::new(None);

pub fn login() -> Login {
    LOGIN.read().clone()
}

fn set_login(to: Login) {
    *LOGIN.write() = to;
    crate::rt::request_redraw();
}

fn me() -> Option<String> {
    crate::config::account(Platform::Twitch).map(|a| a.user_id)
}

/// Whether the account you chat as can use its points here.
pub fn connected() -> bool {
    me().is_some_and(|id| crate::config::config().read().settings.points_accounts.contains(&id))
}

pub fn balance(channel_id: &str) -> Option<u64> {
    let me = me()?;
    BALANCES.read().as_ref().filter(|(who, _)| *who == me)?.1.get(channel_id).copied()
}

fn remember(who: &str, channel_id: &str, balance: u64) {
    let mut all = BALANCES.write();
    let (_, map) = match all.take_if(|(w, _)| w != who) {
        Some(_) => all.insert((who.into(), HashMap::new())),
        None => all.get_or_insert_with(|| (who.into(), HashMap::new())),
    };
    if map.insert(channel_id.into(), balance) != Some(balance) {
        crate::rt::request_redraw();
    }
}

/// Forget an account's sign-in for points, and tell Twitch it's over.
pub fn disconnect(user_id: &str) {
    if let Some(token) = crate::secrets::points(user_id) {
        crate::rt::spawn(async move {
            let _ = crate::rt::http().post("https://id.twitch.tv/oauth2/revoke").form(&[("client_id", TV_CLIENT_ID), ("token", token.as_str())]).send().await;
        });
    }
    forget(user_id);
}

fn forget(user_id: &str) {
    crate::secrets::set_points(user_id, None);
    BALANCES.write().take();
    crate::rt::request_redraw();
}

pub fn cancel_login() {
    if let Some(work) = WORK.write().take() {
        work.abort();
    }
    set_login(Login::Idle);
}

/// Get a code from Twitch and wait until it's approved in the browser.
pub fn start_login() {
    cancel_login();
    set_login(Login::Starting);
    let work = crate::rt::spawn(async {
        match sign_in().await {
            Ok(()) => set_login(Login::Idle),
            Err(err) => set_login(Login::Failed(format!("{err:#}"))),
        }
    });
    *WORK.write() = Some(work.abort_handle());
}

async fn ask(url: &str, form: &[(&str, &str)]) -> anyhow::Result<(bool, Value)> {
    let res = crate::rt::http().post(url).form(form).send().await.map_err(|_| anyhow::anyhow!("Couldn't reach Twitch"))?;
    let ok = res.status().is_success();
    Ok((ok, res.json().await.unwrap_or(Value::Null)))
}

async fn sign_in() -> anyhow::Result<()> {
    let account = crate::config::account(Platform::Twitch).context("Sign in to Twitch first")?;
    let (ok, dev) = ask("https://id.twitch.tv/oauth2/device", &[("client_id", TV_CLIENT_ID), ("scopes", SCOPES)]).await?;
    let text = |k: &str| dev.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let (device, code, url) = (text("device_code"), text("user_code"), text("verification_uri"));
    if !ok || device.is_empty() {
        bail!("Twitch gave no code: {}", dev.get("message").and_then(Value::as_str).unwrap_or("no reason given"));
    }
    let every = Duration::from_secs(dev.get("interval").and_then(Value::as_u64).unwrap_or(5).max(1));
    let until = tokio::time::Instant::now() + Duration::from_secs(dev.get("expires_in").and_then(Value::as_u64).unwrap_or(1800).min(1800));
    set_login(Login::Code { code, url });
    let token = loop {
        tokio::time::sleep(every).await;
        if tokio::time::Instant::now() > until {
            bail!("The code ran out");
        }
        let form = [("client_id", TV_CLIENT_ID), ("scopes", SCOPES), ("device_code", device.as_str()), ("grant_type", "urn:ietf:params:oauth:grant-type:device_code")];
        // A dropped connection while waiting is no reason to start over.
        let Ok((ok, v)) = ask("https://id.twitch.tv/oauth2/token", &form).await else { continue };
        if ok {
            break v.get("access_token").and_then(Value::as_str).context("Twitch gave no sign-in")?.to_string();
        }
        match v.get("message").and_then(Value::as_str).unwrap_or_default() {
            "authorization_pending" | "slow_down" | "" => {}
            "invalid device code" => bail!("The code ran out"),
            why => bail!("Twitch said no: {why}"),
        }
    };
    // The browser may be signed in as someone else.
    let who: Value = crate::rt::http().get("https://id.twitch.tv/oauth2/validate").header("Authorization", format!("OAuth {token}")).send().await?.json().await?;
    let id = who.get("user_id").and_then(Value::as_str).unwrap_or_default();
    if id != account.user_id {
        let _ = ask("https://id.twitch.tv/oauth2/revoke", &[("client_id", TV_CLIENT_ID), ("token", &token)]).await;
        bail!("That was {} in the browser, but you chat as {}", who.get("login").and_then(Value::as_str).unwrap_or("someone else"), account.display_name);
    }
    crate::secrets::set_points(&account.user_id, Some(&token));
    Ok(())
}

/// Ask Twitch something as the account you chat as.
async fn gql(query: &str, variables: Value) -> anyhow::Result<(String, Value)> {
    let me = me().context("Sign in to Twitch first")?;
    let token = crate::secrets::points(&me).context("Connect your channel points first")?;
    let res = crate::rt::http()
        .post("https://gql.twitch.tv/gql")
        .header("Client-Id", TV_CLIENT_ID)
        .header("Authorization", format!("OAuth {token}"))
        .json(&json!({ "query": query, "variables": variables }))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!(UNREACHED))?;
    if res.status() == reqwest::StatusCode::UNAUTHORIZED {
        forget(&me);
        bail!("Twitch ended the sign-in for points. Connect again.");
    }
    let v: Value = res.json().await.context("Twitch gave an odd answer")?;
    if let Some(err) = v.pointer("/errors/0/message").and_then(Value::as_str) {
        bail!("{}", if err.contains("integrity") { "Twitch only allows this on its own page right now".into() } else { format!("Twitch said: {err}") });
    }
    Ok((me, v.get("data").cloned().unwrap_or_default()))
}

/// A channel's rewards and your balance there.
pub async fn load(channel_id: &str) -> anyhow::Result<Shop> {
    const IMG: &str = "{url2x url}";
    let query = format!(
        "query($id:ID!){{user(id:$id){{channel{{self{{communityPoints{{balance}}}} communityPointsSettings{{name image{IMG} \
         automaticRewards{{id type cost defaultCost pricingType backgroundColor defaultBackgroundColor isEnabled image{IMG} defaultImage{IMG}}} \
         customRewards{{id title prompt cost backgroundColor isEnabled isPaused isInStock isSubOnly isUserInputRequired cooldownExpiresAt image{IMG} defaultImage{IMG}}}}}}}}}}}"
    );
    let (me, v) = gql(&query, json!({ "id": channel_id })).await?;
    let shop = read_shop(&v).context("This channel has no channel points")?;
    remember(&me, channel_id, shop.balance);
    Ok(shop)
}

/// Only the balance, for the button.
pub async fn refresh_balance(channel_id: &str) -> anyhow::Result<()> {
    let (me, v) = gql("query($id:ID!){user(id:$id){channel{self{communityPoints{balance}}}}}", json!({ "id": channel_id })).await?;
    if let Some(n) = v.pointer("/user/channel/self/communityPoints/balance").and_then(Value::as_u64) {
        remember(&me, channel_id, n);
    }
    Ok(())
}

fn picture(v: &Value, key: &str) -> Option<String> {
    let image = v.get(key)?;
    image.get("url2x").or_else(|| image.get("url")).and_then(Value::as_str).map(str::to_string)
}

fn read_shop(v: &Value) -> Option<Shop> {
    let channel = v.pointer("/user/channel")?;
    let settings = channel.get("communityPointsSettings").filter(|s| !s.is_null())?;
    let list = |key: &str| settings.get(key).and_then(Value::as_array).into_iter().flatten();
    let text = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let is = |r: &Value, k: &str| r.get(k).and_then(Value::as_bool);
    let cost = |r: &Value| r.get("cost").and_then(Value::as_u64).or_else(|| r.get("defaultCost").and_then(Value::as_u64)).filter(|n| *n > 0);
    let color = |r: &Value| {
        let hex = [text(r, "backgroundColor"), text(r, "defaultBackgroundColor")].into_iter().find(|c| !c.is_empty()).unwrap_or_default();
        u32::from_str_radix(hex.trim_start_matches('#'), 16).map_or(crate::rewards::ACCENT, |c| c << 8 | 0xFF)
    };
    let image = |r: &Value| picture(r, "image").or_else(|| picture(r, "defaultImage"));
    let automatic = list("automaticRewards").filter(|r| is(r, "isEnabled") == Some(true) && text(r, "pricingType") == "POINTS").filter_map(|r| {
        let (kind, title, prompt) = match text(r, "type").as_str() {
            "SEND_HIGHLIGHTED_MESSAGE" => (Kind::Highlight, "Highlight my message", ""),
            "SINGLE_MESSAGE_BYPASS_SUB_MODE" => (Kind::SubOnly, "Send a message in sub-only mode", ""),
            "RANDOM_SUB_EMOTE_UNLOCK" => (Kind::RandomEmote, "Unlock a random sub emote", "Yours for 24 hours"),
            "CHOSEN_SUB_EMOTE_UNLOCK" => (Kind::Elsewhere, "Choose an emote to unlock", ""),
            "CHOSEN_MODIFIED_SUB_EMOTE_UNLOCK" => (Kind::Elsewhere, "Modify a single emote", ""),
            _ => return None,
        };
        Some(Reward {
            kind,
            id: text(r, "id"),
            title: title.into(),
            prompt: prompt.into(),
            cost: cost(r)?,
            color: color(r),
            image: image(r),
            needs_text: matches!(kind, Kind::Highlight | Kind::SubOnly),
            closed: None,
        })
    });
    let custom = list("customRewards").filter(|r| is(r, "isEnabled") == Some(true)).filter_map(|r| {
        let cooling = chrono::DateTime::parse_from_rfc3339(&text(r, "cooldownExpiresAt")).is_ok_and(|t| t > chrono::Utc::now());
        Some(Reward {
            kind: Kind::Custom,
            id: text(r, "id"),
            title: text(r, "title"),
            prompt: text(r, "prompt"),
            cost: cost(r)?,
            color: color(r),
            image: image(r),
            needs_text: is(r, "isUserInputRequired") == Some(true),
            closed: if is(r, "isPaused") == Some(true) {
                Some("Paused")
            } else if is(r, "isInStock") == Some(false) {
                Some("Sold out")
            } else if cooling {
                Some("Cooling down")
            } else {
                None
            },
        })
    });
    let mut rewards: Vec<Reward> = automatic.chain(custom).collect();
    rewards.sort_by_key(|r| r.cost);
    Some(Shop {
        name: Some(text(settings, "name")).filter(|n| !n.is_empty()),
        icon: picture(settings, "image"),
        balance: channel.pointer("/self/communityPoints/balance").and_then(Value::as_u64).unwrap_or_default(),
        rewards,
    })
}

/// The request that redeems a reward: its name, what it takes, and what goes in.
fn request(channel_id: &str, r: &Reward, text: &str, transaction: &str) -> Option<(&'static str, &'static str, Value)> {
    let mut input = json!({ "channelID": channel_id, "cost": r.cost, "transactionID": transaction });
    let (name, takes) = match r.kind {
        Kind::Custom => {
            input["rewardID"] = json!(r.id);
            input["title"] = json!(r.title);
            input["prompt"] = if r.prompt.is_empty() { Value::Null } else { json!(r.prompt) };
            input["pricingType"] = json!("POINTS");
            if r.needs_text {
                input["textInput"] = json!(text);
            }
            ("redeemCommunityPointsCustomReward", "RedeemCommunityPointsCustomRewardInput")
        }
        Kind::Highlight | Kind::SubOnly => {
            input["message"] = json!(text);
            if r.kind == Kind::Highlight { ("sendHighlightedChatMessage", "SendHighlightedChatMessageInput") } else { ("sendChatMessageThroughSubscriberMode", "SendChatMessageThroughSubscriberModeInput") }
        }
        Kind::RandomEmote => ("unlockRandomSubscriberEmote", "UnlockRandomSubscriberEmoteInput"),
        Kind::Elsewhere => return None,
    };
    Some((name, takes, input))
}

/// Spend points on a reward. Gives what to say about it.
pub async fn redeem(channel_id: &str, r: &Reward, text: &str) -> anyhow::Result<String> {
    let transaction = format!("{:032x}", rand::random::<u128>());
    let (name, takes, input) = request(channel_id, r, text, &transaction).context("This one only works on Twitch's page")?;
    let emote = if r.kind == Kind::RandomEmote { "emote{token}" } else { "" };
    let (_, v) = gql(&format!("mutation($i:{takes}!){{{name}(input:$i){{{emote} error{{code}}}}}}"), json!({ "i": input })).await.map_err(|err| {
        // It may have gone through all the same.
        if err.to_string() == UNREACHED { anyhow::anyhow!("The connection dropped. Check your balance before trying again.") } else { err }
    })?;
    let answer = v.get(name).filter(|a| !a.is_null()).context("Twitch didn't say whether it worked. Check your balance.")?;
    if let Some(code) = answer.pointer("/error/code").and_then(Value::as_str) {
        bail!("{}", why_not(code));
    }
    Ok(match answer.pointer("/emote/token").and_then(Value::as_str) {
        Some(token) => format!("Unlocked {token}"),
        None => format!("Redeemed {}", r.title),
    })
}

fn why_not(code: &str) -> String {
    match code {
        "NOT_ENOUGH_POINTS" => "Not enough points".into(),
        "PROPERTIES_MISMATCH" => "The reward just changed. Look again.".into(),
        "MAX_PER_STREAM" => "Sold out for this stream".into(),
        "MAX_PER_USER_PER_STREAM" => "You've had all you can this stream".into(),
        "GLOBAL_COOLDOWN" => "Cooling down".into(),
        "STREAM_NOT_LIVE" | "CHANNEL_NOT_LIVE" => "Only while the stream is live".into(),
        "USER_BANNED" => "You're banned here".into(),
        other => {
            let words = other.replace('_', " ").to_lowercase();
            let mut letters = words.chars();
            letters.next().map(|f| f.to_uppercase().chain(letters).collect()).unwrap_or_else(|| "Twitch said no".into())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shop() -> Shop {
        read_shop(&json!({"user": {"channel": {"self": {"communityPoints": {"balance": 689258}}, "communityPointsSettings": {"name": "Hair", "image": {"url2x": "u"},
            "automaticRewards": [
                {"id": "1:SEND_HIGHLIGHTED_MESSAGE", "type": "SEND_HIGHLIGHTED_MESSAGE", "cost": 1000, "defaultCost": 600, "pricingType": "POINTS", "backgroundColor": null, "defaultBackgroundColor": "#FF6905", "isEnabled": true, "defaultImage": {"url2x": "h"}},
                {"id": "1:SEND_GIGANTIFIED_EMOTE", "type": "SEND_GIGANTIFIED_EMOTE", "cost": null, "defaultCost": 0, "pricingType": "BITS", "isEnabled": true},
                {"id": "1:RANDOM_SUB_EMOTE_UNLOCK", "type": "RANDOM_SUB_EMOTE_UNLOCK", "cost": null, "defaultCost": 450, "pricingType": "POINTS", "isEnabled": true}],
            "customRewards": [
                {"id": "a", "title": "Hydrate", "prompt": "Drink", "cost": 500, "backgroundColor": "#00C7AC", "isEnabled": true, "isPaused": false, "isInStock": true, "isUserInputRequired": true},
                {"id": "b", "title": "Gone", "cost": 9, "isEnabled": true, "isInStock": false},
                {"id": "c", "title": "Off", "cost": 9, "isEnabled": false}]}}}}))
        .unwrap()
    }

    #[test]
    fn shows_what_points_can_buy() {
        let s = shop();
        assert_eq!((s.balance, s.name.as_deref()), (689258, Some("Hair")));
        // Cheapest first, without what costs bits or is turned off.
        let seen: Vec<_> = s.rewards.iter().map(|r| (r.title.as_str(), r.cost, r.closed)).collect();
        assert_eq!(seen, [("Gone", 9, Some("Sold out")), ("Unlock a random sub emote", 450, None), ("Hydrate", 500, None), ("Highlight my message", 1000, None)]);
        assert_eq!((s.rewards[2].color, s.rewards[3].image.as_deref()), (0x00C7ACFF, Some("h")));
    }

    #[test]
    fn redeems_with_the_price_shown() {
        let s = shop();
        let (name, _, input) = request("7", &s.rewards[2], "water", "t").unwrap();
        assert_eq!(name, "redeemCommunityPointsCustomReward");
        assert_eq!(input, json!({"channelID": "7", "cost": 500, "transactionID": "t", "rewardID": "a", "title": "Hydrate", "prompt": "Drink", "pricingType": "POINTS", "textInput": "water"}));
        let (name, _, input) = request("7", &s.rewards[3], "hi", "t").unwrap();
        assert_eq!((name, &input), ("sendHighlightedChatMessage", &json!({"channelID": "7", "cost": 1000, "transactionID": "t", "message": "hi"})));
        assert_eq!((why_not("NOT_ENOUGH_POINTS"), why_not("SOME_NEW_REASON")), ("Not enough points".into(), "Some new reason".into()));
    }

    /// `cargo test points_live -- --ignored --nocapture`: whether Twitch still takes these requests. Asked without a sign-in, so nothing can be redeemed.
    #[tokio::test]
    #[ignore]
    async fn points_live() {
        let ask = |query: String, v: Value| async move { crate::rt::http().post("https://gql.twitch.tv/gql").header("Client-Id", TV_CLIENT_ID).json(&json!({"query": query, "variables": v})).send().await.unwrap().json::<Value>().await.unwrap() };
        for r in shop().rewards {
            let (name, takes, input) = request("1", &r, "x", "0").unwrap();
            let v = ask(format!("mutation($i:{takes}!){{{name}(input:$i){{error{{code}}}}}}"), json!({ "i": input })).await;
            assert_eq!(v.pointer("/errors/0/message").and_then(Value::as_str), Some("unauthenticated"), "{name}: {v}");
        }
        let (ok, dev) = super::ask("https://id.twitch.tv/oauth2/device", &[("client_id", TV_CLIENT_ID), ("scopes", SCOPES)]).await.unwrap();
        println!("sign-in page: {ok} {:?}, answers: {:?}", dev.get("verification_uri"), dev.as_object().map(|o| o.keys().cloned().collect::<Vec<_>>()));
        assert!(ok);
    }
}
