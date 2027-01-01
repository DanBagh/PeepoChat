//! YouTube live chat.
//!
//! Reading needs no API key: like YouTube's own web client (and tools such as
//! chat-downloader / pytchat) we scrape `youtube.com/channel/{id}/live` to find
//! the current broadcast, read the InnerTube key, client version and initial
//! continuation from `youtube.com/live_chat?v={id}`, then poll
//! `youtubei/v1/live_chat/get_live_chat`. No quota is involved.
//!
//! Sending uses the official Data API v3 (`liveChatMessages.insert`) with the
//! logged-in Google account. A Data API key (`PEEPOCHAT_YOUTUBE_API_KEY`,
//! baked in at build time) is optional and only used as a lookup fallback.

use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local, TimeZone};
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::SharedString;
use serde_json::{Value, json};

use super::{Connection, backoff, emit, emit_status, emit_system, my_logins};
use crate::channel::ChannelState;
use crate::model::{
    Author, Badge, ChannelInfo, ChatEvent, ChatMessage, ConnStatus, Emote, EmoteProvider, EmoteScope, LiveInfo,
    MessageKind, Outgoing, Platform, fallback_name_color, rgba_u32,
};
use crate::tokenize::{NativeEmote, tokenize};

const API: &str = "https://www.googleapis.com/youtube/v3";
const WEB: &str = "https://www.youtube.com";
/// Skips the EU cookie-consent interstitial (`SOCS=CAI` = "reject all").
const CONSENT_COOKIE: &str = "SOCS=CAI; CONSENT=YES+1";
/// Used if the page does not tell us the current web client version.
const FALLBACK_CLIENT_VERSION: &str = "2.20251201.01.00";
/// How often an offline channel's `/live` page is re-checked.
const OFFLINE_RECHECK: Duration = Duration::from_secs(75);
/// Wait after a stream ended before checking for a new one.
const ENDED_RECHECK: Duration = Duration::from_secs(20);
const MIN_POLL: Duration = Duration::from_secs(1);
const MAX_POLL: Duration = Duration::from_secs(5);
/// Viewer count / title refresh while connected.
const META_INTERVAL: Duration = Duration::from_secs(60);
/// Consecutive poll failures before the chat page is fetched again.
const MAX_POLL_FAILURES: u32 = 3;

// ---------------------------------------------------------------------------
// Data API helpers (optional: lookups with a key, sending with an account)
// ---------------------------------------------------------------------------

/// A structured YouTube API error (`error.errors[0].reason`).
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub reason: String,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.is_quota() {
            write!(f, "YouTube API quota exceeded — try again later (quota resets at midnight Pacific time)")
        } else {
            write!(f, "YouTube API error {} ({}): {}", self.status, self.reason, self.message)
        }
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    pub fn is_quota(&self) -> bool {
        matches!(self.reason.as_str(), "quotaExceeded" | "dailyLimitExceeded" | "rateLimitExceeded")
    }
}

fn api_error(status: u16, body: &Value) -> ApiError {
    let err = body.get("error").cloned().unwrap_or(Value::Null);
    let reason = err
        .get("errors")
        .and_then(|e| e.get(0))
        .and_then(|e| e.get("reason"))
        .and_then(|r| r.as_str())
        .unwrap_or("")
        .to_string();
    let message = err.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
    ApiError { status, reason, message }
}

/// How Data API requests authenticate: API key preferred, else the user's token.
enum Auth {
    Key(String),
    Bearer(String),
}

fn has_data_api() -> bool {
    !crate::config::credentials().youtube_api_key.is_empty() || crate::config::account(Platform::YouTube).is_some()
}

async fn auth() -> Option<Auth> {
    let key = crate::config::credentials().youtube_api_key;
    if !key.is_empty() {
        return Some(Auth::Key(key));
    }
    let acct = crate::config::account(Platform::YouTube)?;
    Some(Auth::Bearer(crate::auth::ensure_fresh(acct).await.access_token))
}

async fn get(path: &str, params: &[(&str, &str)]) -> anyhow::Result<Value> {
    let Some(auth) = auth().await else { anyhow::bail!("No YouTube API key or account configured") };
    let mut req = crate::rt::http().get(format!("{API}/{path}")).query(params);
    req = match &auth {
        Auth::Key(k) => req.query(&[("key", k.as_str())]),
        Auth::Bearer(t) => req.bearer_auth(t),
    };
    let resp = req.send().await?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(api_error(status.as_u16(), &body).into());
    }
    Ok(body)
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(|x| x.as_str()).filter(|x| !x.is_empty()).map(str::to_string)
}

// ---------------------------------------------------------------------------
// Web (InnerTube) helpers
// ---------------------------------------------------------------------------

fn web_request(req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    req.header(reqwest::header::USER_AGENT, crate::rt::BROWSER_USER_AGENT)
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .header(reqwest::header::COOKIE, CONSENT_COOKIE)
}

/// GET a youtube.com page as text. `Ok(None)` when it does not exist (404).
async fn fetch_page(url: &str) -> anyhow::Result<Option<String>> {
    let resp = web_request(crate::rt::http().get(url)).send().await?;
    let status = resp.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if resp.url().host_str().is_some_and(|h| h.starts_with("consent.")) {
        anyhow::bail!("YouTube redirected to its cookie consent page");
    }
    if !status.is_success() {
        anyhow::bail!("GET {url} -> {status}");
    }
    Ok(Some(resp.text().await?))
}

/// Extract a JSON object assigned to a page variable (`var ytInitialData = {...};`).
fn extract_json(html: &str, var: &str) -> Option<Value> {
    for pat in [format!("var {var} = "), format!("window[\"{var}\"] = "), format!("{var} = ")] {
        let mut from = 0;
        while let Some(pos) = html[from..].find(&pat) {
            let start = from + pos + pat.len();
            if html[start..].starts_with('{') {
                let mut values = serde_json::Deserializer::from_str(&html[start..]).into_iter::<Value>();
                if let Some(Ok(v)) = values.next() {
                    return Some(v);
                }
            }
            from = start;
        }
    }
    None
}

/// Extract a plain string value `"key":"value"` from a page.
fn extract_str(html: &str, key: &str) -> Option<String> {
    let pat = format!("\"{key}\":\"");
    let start = html.find(&pat)? + pat.len();
    let rest = &html[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string()).filter(|v| !v.is_empty())
}

/// `content` of the first `<meta>` tag containing `attr` (e.g. `property="og:title"`).
fn meta_content(html: &str, attr: &str) -> Option<String> {
    let pos = html.find(attr)?;
    let tag_start = html[..pos].rfind('<')?;
    let tag_end = pos + html[pos..].find('>')?;
    let tag = &html[tag_start..tag_end];
    let c = tag.find("content=\"")? + "content=\"".len();
    let end = tag[c..].find('"')?;
    Some(html_unescape(&tag[c..c + end])).filter(|v| !v.is_empty())
}

fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(semi) = rest[..rest.len().min(10)].find(';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &rest[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// `simpleText`, `runs[].text` (emoji runs as their text form) or `content`.
fn text_of(v: Option<&Value>) -> String {
    let Some(v) = v else { return String::new() };
    if let Some(t) = v.get("simpleText").and_then(|t| t.as_str()) {
        return t.to_string();
    }
    if let Some(t) = v.get("content").and_then(|t| t.as_str()) {
        return t.to_string();
    }
    let mut out = String::new();
    for run in v.get("runs").and_then(|r| r.as_array()).into_iter().flatten() {
        if let Some(t) = run.get("text").and_then(|t| t.as_str()) {
            out.push_str(t);
        } else if let Some(e) = run.get("emoji") {
            out.push_str(&emoji_text(e));
        }
    }
    out
}

/// Largest thumbnail URL of a `{thumbnails: [...]}` / `{sources: [...]}` object.
fn best_thumb(v: Option<&Value>) -> Option<String> {
    let v = v?;
    let list = v.get("thumbnails").or_else(|| v.get("sources"))?.as_array()?;
    let url = list.last()?.get("url")?.as_str()?;
    Some(if url.starts_with("//") { format!("https:{url}") } else { url.to_string() })
}

/// Rewrite the size options of a ggpht / googleusercontent image URL
/// (`...=w24-h24-c-k-nd` / `...=s32-c-k`) to `px`.
fn resize_image(url: &str, px: u32) -> String {
    let Some(eq) = url.rfind('=') else { return url.to_string() };
    let base = &url[..eq];
    if !(base.contains("ggpht.com") || base.contains("googleusercontent.com")) {
        return url.to_string();
    }
    let opts: Vec<String> = url[eq + 1..]
        .split('-')
        .map(|o| {
            let mut chars = o.chars();
            match chars.next() {
                Some(c @ ('w' | 'h' | 's')) if !chars.as_str().is_empty() && chars.as_str().chars().all(|d| d.is_ascii_digit()) => {
                    format!("{c}{px}")
                }
                _ => o.to_string(),
            }
        })
        .collect();
    format!("{base}={}", opts.join("-"))
}

/// InnerTube credentials scraped from a page.
#[derive(Clone, Debug)]
struct WebSession {
    api_key: String,
    client_version: String,
}

impl WebSession {
    fn from_html(html: &str) -> Option<Self> {
        let api_key = extract_str(html, "INNERTUBE_API_KEY")?;
        let client_version = extract_str(html, "INNERTUBE_CONTEXT_CLIENT_VERSION")
            .or_else(|| extract_str(html, "INNERTUBE_CLIENT_VERSION"))
            .unwrap_or_else(|| FALLBACK_CLIENT_VERSION.to_string());
        Some(Self { api_key, client_version })
    }

    /// POST an InnerTube endpoint. `Ok(None)` when YouTube says the resource
    /// is gone (400/403/404 — e.g. the chat ended).
    async fn post(&self, endpoint: &str, mut body: Value) -> anyhow::Result<Option<Value>> {
        body["context"] = json!({
            "client": {"clientName": "WEB", "clientVersion": self.client_version, "hl": "en", "gl": "US"}
        });
        let url = format!("{WEB}/youtubei/v1/{endpoint}?key={}&prettyPrint=false", self.api_key);
        let resp = web_request(crate::rt::http().post(url)).json(&body).send().await?;
        let status = resp.status();
        if matches!(status.as_u16(), 400 | 403 | 404) {
            log::debug!("youtube {endpoint} -> {status}");
            return Ok(None);
        }
        if !status.is_success() {
            anyhow::bail!("YouTube {endpoint} -> {status}");
        }
        Ok(Some(resp.json().await?))
    }
}

// ---------------------------------------------------------------------------
// Live status
// ---------------------------------------------------------------------------

/// A video found on a watch / `/live` page.
#[derive(Clone, Debug, PartialEq)]
struct LiveVideo {
    video_id: String,
    channel_id: String,
    title: String,
    live: bool,
    viewers: Option<u64>,
}

impl LiveVideo {
    fn info(&self) -> LiveInfo {
        LiveInfo { title: self.title.clone(), viewers: self.viewers, category: None, video_id: Some(self.video_id.clone()), started_at: None, thumbnail: None }
    }
}

/// Parse a watch page (or a channel's `/live` page while it is live).
fn parse_watch_page(html: &str) -> Option<LiveVideo> {
    let player = extract_json(html, "ytInitialPlayerResponse")?;
    let details = player.get("videoDetails")?;
    let video_id = s(details, "videoId")?;
    let flag = |v: Option<&Value>| v.and_then(|v| v.as_bool()).unwrap_or(false);
    let live_now = player
        .pointer("/microformat/playerMicroformatRenderer/liveBroadcastDetails/isLiveNow")
        .and_then(|v| v.as_bool());
    let live = !flag(details.get("isUpcoming")) && (flag(details.get("isLive")) || live_now == Some(true));
    let viewers = live
        .then(|| extract_str(html, "originalViewCount"))
        .flatten()
        .and_then(|v| v.parse().ok());
    Some(LiveVideo {
        video_id,
        channel_id: s(details, "channelId").unwrap_or_default(),
        title: s(details, "title").unwrap_or_default(),
        live,
        viewers,
    })
}

/// The video currently shown on a channel's `/live` page, if any.
async fn live_video(channel_id: &str) -> anyhow::Result<Option<LiveVideo>> {
    let Some(html) = fetch_page(&format!("{WEB}/channel/{channel_id}/live")).await? else { return Ok(None) };
    Ok(parse_watch_page(&html).filter(|v| v.channel_id.is_empty() || v.channel_id == channel_id))
}

/// Live status for a channel, scraped from its `/live` page (no quota).
pub async fn refresh_live(info: &ChannelInfo) -> anyhow::Result<Option<LiveInfo>> {
    Ok(live_video(&info.id).await?.filter(|v| v.live).map(|v| v.info()))
}

// ---------------------------------------------------------------------------
// Lookup
// ---------------------------------------------------------------------------

#[derive(Debug, PartialEq)]
pub enum Target {
    Handle(String),
    ChannelId(String),
    Username(String),
    /// Legacy `/c/name` custom URL.
    Custom(String),
    Video(String),
}

fn looks_like_video_id(s: &str) -> bool {
    s.len() == 11 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Parse user input into something we can look up.
pub fn parse_target(query: &str) -> anyhow::Result<Target> {
    let q = query.trim();
    if q.is_empty() {
        anyhow::bail!("Enter a YouTube @handle, channel URL or video URL");
    }
    let is_url = q.contains("youtube.com") || q.contains("youtu.be") || q.starts_with("http");
    if is_url {
        let url = url::Url::parse(q).or_else(|_| url::Url::parse(&format!("https://{q}")))?;
        let host = url.host_str().unwrap_or("").trim_start_matches("www.").trim_start_matches("m.");
        let segs: Vec<&str> = url.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
        if host == "youtu.be" {
            if let Some(id) = segs.first() {
                return Ok(Target::Video(id.to_string()));
            }
        } else if host.ends_with("youtube.com") {
            match segs.as_slice() {
                ["watch", ..] | ["live_chat", ..] => {
                    if let Some((_, v)) = url.query_pairs().find(|(k, _)| k == "v") {
                        return Ok(Target::Video(v.to_string()));
                    }
                }
                ["live" | "shorts" | "embed", id, ..] => return Ok(Target::Video(id.to_string())),
                ["channel", id, ..] => return Ok(Target::ChannelId(id.to_string())),
                ["c", name, ..] => return Ok(Target::Custom(percent_decode(name))),
                ["user", name, ..] => return Ok(Target::Username(name.to_string())),
                [h, ..] if h.starts_with('@') => {
                    let h = percent_decode(h);
                    return Ok(Target::Handle(h));
                }
                _ => {}
            }
        }
        anyhow::bail!("Could not find a YouTube channel or video in that link");
    }
    if q.starts_with('@') {
        return Ok(Target::Handle(q.to_string()));
    }
    if q.starts_with("UC") && q.len() == 24 {
        return Ok(Target::ChannelId(q.to_string()));
    }
    if q.contains(char::is_whitespace) {
        anyhow::bail!("\"{q}\" is not a valid YouTube handle");
    }
    Ok(Target::Handle(format!("@{q}")))
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={s}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

/// Parse a channel page (`/@handle`, `/channel/UC…`, `/c/…`, `/user/…`).
fn parse_channel_page(html: &str) -> Option<ChannelInfo> {
    let data = extract_json(html, "ytInitialData");
    let meta = data.as_ref().and_then(|d| d.pointer("/metadata/channelMetadataRenderer"));
    let is_channel_id = |id: &String| id.starts_with("UC") && id.len() == 24;
    let id = meta
        .and_then(|m| s(m, "externalId"))
        .or_else(|| meta_content(html, "itemprop=\"identifier\""))
        .or_else(|| extract_str(html, "externalId"))
        .filter(is_channel_id)?;
    let title = meta
        .and_then(|m| s(m, "title"))
        .or_else(|| meta_content(html, "property=\"og:title\""))
        .unwrap_or_else(|| id.clone());
    let avatar = meta
        .and_then(|m| best_thumb(m.get("avatar")))
        .or_else(|| meta_content(html, "property=\"og:image\""))
        .map(|u| resize_image(&u, 176));
    let login = meta
        .and_then(|m| s(m, "vanityChannelUrl"))
        .or_else(|| extract_str(html, "vanityChannelUrl"))
        .and_then(|u| u.rsplit('/').next().map(percent_decode))
        .filter(|h| h.starts_with('@'))
        .unwrap_or_else(|| id.clone());
    Some(ChannelInfo {
        last_title: None,
        platform: Platform::YouTube,
        id,
        login,
        display_name: title,
        avatar_url: avatar,
        kick_chatroom_id: None,
        kick_channel_id: None,
        live: None,
    })
}

async fn channel_page(path: &str) -> anyhow::Result<Option<ChannelInfo>> {
    let Some(html) = fetch_page(&format!("{WEB}/{path}")).await? else { return Ok(None) };
    match parse_channel_page(&html) {
        Some(info) => Ok(Some(info)),
        None => anyhow::bail!("Could not read the YouTube channel page"),
    }
}

/// Keyless lookup by scraping youtube.com.
async fn web_lookup(target: &Target, query: &str) -> anyhow::Result<Option<ChannelInfo>> {
    let mut info = match target {
        Target::Handle(h) => match channel_page(h).await? {
            // A bare 11-char word may have been a video id.
            None if looks_like_video_id(h.trim_start_matches('@')) && !query.trim().starts_with('@') => {
                return web_lookup_video(h.trim_start_matches('@')).await;
            }
            other => other,
        },
        Target::ChannelId(id) => channel_page(&format!("channel/{id}")).await?,
        Target::Username(u) => channel_page(&format!("user/{u}")).await?,
        Target::Custom(c) => match channel_page(&format!("c/{c}")).await? {
            None => channel_page(&format!("@{c}")).await?,
            found => found,
        },
        Target::Video(v) => return web_lookup_video(v).await,
    };
    if let Some(i) = info.as_mut() {
        match live_video(&i.id).await {
            Ok(v) => i.live = v.filter(|v| v.live).map(|v| v.info()),
            Err(err) => log::debug!("youtube live check for {} failed: {err:#}", i.id),
        }
    }
    Ok(info)
}

async fn web_lookup_video(video_id: &str) -> anyhow::Result<Option<ChannelInfo>> {
    let Some(html) = fetch_page(&format!("{WEB}/watch?v={video_id}")).await? else { return Ok(None) };
    let Some(video) = parse_watch_page(&html).filter(|v| !v.channel_id.is_empty()) else { return Ok(None) };
    let mut info = channel_page(&format!("channel/{}", video.channel_id)).await?;
    if let Some(i) = info.as_mut() {
        i.live = video.live.then(|| video.info());
    }
    Ok(info)
}

pub async fn lookup(query: &str) -> anyhow::Result<ChannelInfo> {
    let target = parse_target(query)?;
    let found = match web_lookup(&target, query).await {
        Ok(found) => found,
        Err(err) if has_data_api() => {
            log::warn!("youtube web lookup for {query:?} failed, trying the Data API: {err:#}");
            api_lookup(&target, query).await?
        }
        Err(err) => return Err(err),
    };
    let mut info = found.ok_or_else(|| anyhow::anyhow!("YouTube channel not found for \"{}\"", query.trim()))?;
    info.last_title = match &info.live {
        Some(lv) => Some(lv.title.clone()),
        None => latest_video_title(&info.id).await,
    };
    Ok(info)
}

/// Title of the channel's newest video or stream, from its public feed
/// (shown in the header while the channel is offline).
async fn latest_video_title(channel_id: &str) -> Option<String> {
    let xml = crate::rt::http().get(format!("https://www.youtube.com/feeds/videos.xml?channel_id={channel_id}")).send().await.ok()?.text().await.ok()?;
    let entry = &xml[xml.find("<entry>")?..];
    let start = entry.find("<title>")? + "<title>".len();
    let end = start + entry[start..].find("</title>")?;
    let title = xml_unescape(&entry[start..end]);
    Some(title).filter(|t| !t.trim().is_empty())
}

fn xml_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

// --- Data API lookup fallback -----------------------------------------------

fn channel_from_item(item: &Value) -> Option<ChannelInfo> {
    let id = s(item, "id")?;
    let snippet = item.get("snippet").cloned().unwrap_or(Value::Null);
    let title = s(&snippet, "title").unwrap_or_else(|| id.clone());
    let login = s(&snippet, "customUrl")
        .map(|c| if c.starts_with('@') { c } else { format!("@{c}") })
        .unwrap_or_else(|| id.clone());
    let avatar = snippet
        .get("thumbnails")
        .and_then(|t| t.get("medium").or_else(|| t.get("high")).or_else(|| t.get("default")))
        .and_then(|t| s(t, "url"));
    Some(ChannelInfo {
        last_title: None,
        platform: Platform::YouTube,
        id,
        login,
        display_name: title,
        avatar_url: avatar,
        kick_chatroom_id: None,
        kick_channel_id: None,
        live: None,
    })
}

async fn channel_by(param: &str, value: &str) -> anyhow::Result<Option<ChannelInfo>> {
    let v = get("channels", &[("part", "snippet"), (param, value)]).await?;
    Ok(v.get("items").and_then(|i| i.get(0)).and_then(channel_from_item))
}

/// Video details via the Data API: (channel id, live info, active chat id).
async fn video_details(video_id: &str) -> anyhow::Result<Option<(String, Option<LiveInfo>, Option<String>)>> {
    let v = get("videos", &[("part", "snippet,liveStreamingDetails"), ("id", video_id)]).await?;
    let Some(item) = v.get("items").and_then(|i| i.get(0)) else { return Ok(None) };
    let snippet = item.get("snippet").cloned().unwrap_or(Value::Null);
    let details = item.get("liveStreamingDetails").cloned().unwrap_or(Value::Null);
    let channel_id = s(&snippet, "channelId").unwrap_or_default();
    let chat_id = s(&details, "activeLiveChatId");
    let ended = details.get("actualEndTime").is_some();
    let is_live = s(&snippet, "liveBroadcastContent").as_deref() == Some("live");
    let live = (!ended && (is_live || chat_id.is_some())).then(|| LiveInfo {
        title: s(&snippet, "title").unwrap_or_default(),
        viewers: s(&details, "concurrentViewers").and_then(|v| v.parse().ok()),
        category: None,
        video_id: Some(video_id.to_string()),
        started_at: s(&details, "actualStartTime").and_then(|t| t.parse().ok()),
        thumbnail: None,
    });
    Ok(Some((channel_id, live, chat_id)))
}

async fn api_lookup(target: &Target, query: &str) -> anyhow::Result<Option<ChannelInfo>> {
    Ok(match target {
        Target::Handle(h) => match channel_by("forHandle", h).await? {
            None if looks_like_video_id(h.trim_start_matches('@')) && !query.trim().starts_with('@') => {
                api_lookup_video(h.trim_start_matches('@')).await?
            }
            other => other,
        },
        Target::ChannelId(id) => channel_by("id", id).await?,
        Target::Username(u) => channel_by("forUsername", u).await?,
        Target::Custom(c) => channel_by("forHandle", &format!("@{c}")).await?,
        Target::Video(v) => api_lookup_video(v).await?,
    })
}

async fn api_lookup_video(video_id: &str) -> anyhow::Result<Option<ChannelInfo>> {
    let Some((channel_id, live, _)) = video_details(video_id).await? else { return Ok(None) };
    if channel_id.is_empty() {
        return Ok(None);
    }
    let mut info = channel_by("id", &channel_id).await?;
    if let Some(i) = info.as_mut() {
        i.live = live;
    }
    Ok(info)
}

// ---------------------------------------------------------------------------
// Live chat page & continuations
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum ChatPage {
    Chat { session: WebSession, continuation: String },
    /// Chat disabled / members-only / not available; the reason if YouTube gave one.
    Unavailable(String),
}

/// `(continuation, timeoutMs)` from a `continuations[]` entry.
fn continuation_of(v: &Value) -> Option<(String, Option<u64>)> {
    for k in [
        "invalidationContinuationData",
        "timedContinuationData",
        "reloadContinuationData",
        "liveChatReplayContinuationData",
    ] {
        if let Some(c) = v.get(k) {
            let cont = s(c, "continuation")?;
            return Some((cont, c.get("timeoutMs").and_then(|t| t.as_u64())));
        }
    }
    None
}

fn parse_chat_page(html: &str) -> anyhow::Result<ChatPage> {
    let Some(session) = WebSession::from_html(html) else { anyhow::bail!("YouTube live chat page has no InnerTube key") };
    let Some(data) = extract_json(html, "ytInitialData") else { anyhow::bail!("YouTube live chat page has no data") };
    let Some(renderer) = data.pointer("/contents/liveChatRenderer") else {
        let reason = text_of(data.pointer("/contents/messageRenderer/text"));
        return Ok(ChatPage::Unavailable(if reason.is_empty() { "Live chat is unavailable".into() } else { reason }));
    };
    // Prefer "Live chat" (everything) over the default "Top chat" (filtered).
    let items = renderer
        .pointer("/header/liveChatHeaderRenderer/viewSelector/sortFilterSubMenuRenderer/subMenuItems")
        .and_then(|i| i.as_array());
    let live_chat = items.and_then(|items| {
        items
            .iter()
            .find(|i| s(i, "title").as_deref() == Some("Live chat"))
            .or_else(|| items.get(1))
            .and_then(|i| i.get("continuation"))
            .and_then(continuation_of)
    });
    let first = renderer.pointer("/continuations/0").and_then(continuation_of);
    match live_chat.or(first) {
        Some((continuation, _)) => Ok(ChatPage::Chat { session, continuation }),
        None => Ok(ChatPage::Unavailable("Live chat is unavailable".into())),
    }
}

async fn open_chat(video_id: &str) -> anyhow::Result<ChatPage> {
    match fetch_page(&format!("{WEB}/live_chat?v={video_id}")).await? {
        Some(html) => parse_chat_page(&html),
        None => Ok(ChatPage::Unavailable("Live chat not found".into())),
    }
}

/// Viewer count and title from `updated_metadata` (what the watch page polls).
async fn updated_metadata(session: &WebSession, video_id: &str) -> anyhow::Result<(Option<u64>, Option<String>)> {
    let Some(body) = session.post("updated_metadata", json!({"videoId": video_id})).await? else { return Ok((None, None)) };
    let (mut viewers, mut title) = (None, None);
    for a in body.get("actions").and_then(|a| a.as_array()).into_iter().flatten() {
        if let Some(r) = a.pointer("/updateViewershipAction/viewCount/videoViewCountRenderer") {
            viewers = s(r, "originalViewCount").and_then(|v| v.parse().ok()).or_else(|| {
                let digits: String = text_of(r.get("viewCount")).chars().filter(char::is_ascii_digit).collect();
                digits.parse().ok()
            });
        }
        if let Some(t) = a.pointer("/updateTitleAction/title") {
            title = Some(text_of(Some(t))).filter(|t| !t.is_empty());
        }
    }
    Ok((viewers, title))
}

// ---------------------------------------------------------------------------
// Message mapping
// ---------------------------------------------------------------------------

fn builtin_badge(kind: &str, title: &str) -> Arc<Badge> {
    let url = format!("builtin:youtube/{kind}");
    Arc::new(Badge {
        id: url.clone(),
        title: title.to_string().into(),
        url: url.clone(),
        preview_url: url,
        provider: EmoteProvider::YouTube,
    })
}

#[derive(Default)]
struct Roles {
    owner: bool,
    moderator: bool,
    member: bool,
    verified: bool,
    /// Channel-specific membership badge image.
    member_badge: Option<Arc<Badge>>,
}

fn roles_from_badges(badges: Option<&Value>) -> Roles {
    let mut r = Roles::default();
    for b in badges.and_then(|b| b.as_array()).into_iter().flatten() {
        let Some(b) = b.get("liveChatAuthorBadgeRenderer") else { continue };
        match b.pointer("/icon/iconType").and_then(|t| t.as_str()) {
            Some("OWNER") => r.owner = true,
            Some("MODERATOR") => r.moderator = true,
            Some("VERIFIED") | Some("OFFICIAL_ARTIST_BADGE") => r.verified = true,
            Some(_) => {}
            None => {
                if let Some(url) = best_thumb(b.get("customThumbnail")) {
                    r.member = true;
                    let title = s(b, "tooltip").unwrap_or_else(|| "Member".into());
                    r.member_badge = Some(Arc::new(Badge {
                        id: url.clone(),
                        title: title.into(),
                        preview_url: resize_image(&url, 64),
                        url,
                        provider: EmoteProvider::YouTube,
                    }));
                }
            }
        }
    }
    r
}

fn make_author(id: String, name: String, roles: Roles) -> Author {
    let mut badges = Vec::new();
    let color = if roles.owner {
        rgba_u32(0xFFD600FF)
    } else if roles.moderator {
        rgba_u32(0x5E84F1FF)
    } else if roles.member {
        rgba_u32(0x2BA640FF)
    } else {
        fallback_name_color(&id)
    };
    if roles.owner {
        badges.push(builtin_badge("owner", "Owner"));
    }
    if roles.moderator {
        badges.push(builtin_badge("moderator", "Moderator"));
    }
    if roles.member {
        badges.push(roles.member_badge.unwrap_or_else(|| builtin_badge("member", "Member")));
    }
    if roles.verified {
        badges.push(builtin_badge("verified", "Verified"));
    }
    crate::emotes::looks::ask(Platform::YouTube, &id);
    let paint = if crate::config::config().read().settings.seventv_paints {
        crate::emotes::paint_for(Platform::YouTube, &id)
    } else {
        None
    };
    Author {
        platform: Platform::YouTube,
        login: name.trim_start_matches('@').to_lowercase(),
        // Names are handles now; the @ only matters when mentioning someone.
        display_name: SharedString::from(name.trim_start_matches('@').to_string()),
        id,
        color: Some(color),
        badges,
        paint,
    }
}

/// Author of a web chat renderer (`authorExternalChannelId`, `authorName`, `authorBadges`).
/// `names` is where the name / badges live (the renderer itself or a header).
fn web_author(r: &Value, names: &Value) -> Option<Author> {
    let id = s(r, "authorExternalChannelId").or_else(|| s(names, "authorExternalChannelId"))?;
    let name = Some(text_of(names.get("authorName")).trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| id.clone());
    let badges = names.get("authorBadges").or_else(|| r.get("authorBadges"));
    Some(make_author(id, name, roles_from_badges(badges)))
}

/// Text form of an emoji run (unicode for standard emoji, shortcut for custom).
fn emoji_text(e: &Value) -> String {
    let id = s(e, "emojiId").unwrap_or_default();
    let custom = e.get("isCustomEmoji").and_then(|c| c.as_bool()).unwrap_or(false);
    if !custom && !id.is_empty() && !id.contains('/') {
        return id;
    }
    e.pointer("/shortcuts/0")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .or_else(|| s(e.pointer("/image/accessibility/accessibilityData").unwrap_or(&Value::Null), "label"))
        .unwrap_or(id)
}

fn image_emote(id: String, name: String, image: Option<&Value>, size: f32) -> Option<Arc<Emote>> {
    let url = best_thumb(image)?;
    Some(Arc::new(Emote {
        id,
        name: name.into(),
        provider: EmoteProvider::YouTube,
        scope: EmoteScope::Native,
        preview_url: resize_image(&url, 128),
        url: resize_image(&url, (size * 2.0) as u32),
        width: size,
        height: size,
        zero_width: false,
        animated: false,
        owner: None,
    }))
}

/// A channel's custom emoji (members-only emotes etc.).
fn custom_emoji(e: &Value) -> Option<Arc<Emote>> {
    if !e.get("isCustomEmoji").and_then(|c| c.as_bool()).unwrap_or(false) {
        return None;
    }
    let id = s(e, "emojiId")?;
    image_emote(id, emoji_text(e), e.get("image"), 28.0)
}

/// The real target of a link run (YouTube truncates long URLs in `text` and
/// wraps them in `youtube.com/redirect?q=...`).
fn link_target(run: &Value) -> Option<String> {
    let url = run.pointer("/navigationEndpoint/urlEndpoint/url").and_then(|u| u.as_str())?;
    let full = if url.starts_with("//") { format!("https:{url}") } else { url.to_string() };
    let parsed = url::Url::parse(&full).ok()?;
    if parsed.host_str().is_some_and(|h| h.ends_with("youtube.com")) && parsed.path() == "/redirect" {
        return parsed.query_pairs().find(|(k, _)| k == "q").map(|(_, v)| v.into_owned());
    }
    Some(full)
}

/// Flatten message runs to text plus native emote ranges (char indices).
/// Custom emoji are padded with spaces so the tokenizer sees them as words.
fn runs_to_text(message: Option<&Value>) -> (String, Vec<NativeEmote>) {
    let mut text = String::new();
    let mut len = 0usize;
    let mut natives = Vec::new();
    let push = |text: &mut String, len: &mut usize, s: &str| {
        text.push_str(s);
        *len += s.chars().count();
    };
    let runs = message.and_then(|m| m.get("runs")).and_then(|r| r.as_array());
    for run in runs.into_iter().flatten() {
        if let Some(t) = run.get("text").and_then(|t| t.as_str()) {
            match link_target(run) {
                Some(url) if !t.trim().contains(char::is_whitespace) && t.contains('.') => {
                    // Keep the run's surrounding spaces, swap the (truncated) URL.
                    let lead = &t[..t.len() - t.trim_start().len()];
                    let trail = &t[t.trim_end().len()..];
                    push(&mut text, &mut len, &format!("{lead}{url}{trail}"));
                }
                _ => push(&mut text, &mut len, t),
            }
        } else if let Some(e) = run.get("emoji") {
            match custom_emoji(e) {
                Some(emote) => {
                    if !text.is_empty() && !text.ends_with(char::is_whitespace) {
                        push(&mut text, &mut len, " ");
                    }
                    let start = len;
                    push(&mut text, &mut len, &emote.name.to_string());
                    natives.push(NativeEmote { start, end: len, emote });
                    push(&mut text, &mut len, " ");
                }
                None => push(&mut text, &mut len, &emoji_text(e)),
            }
        }
    }
    let trimmed = text.trim_end().len();
    text.truncate(trimmed);
    (text, natives)
}

/// Remember custom emoji for autocomplete.
fn remember_emotes(channel: &ChannelState, natives: &[NativeEmote]) {
    if natives.is_empty() {
        return;
    }
    let mut e = channel.emotes.write();
    for n in natives {
        e.native.entry(n.emote.name.to_string()).or_insert_with(|| n.emote.clone());
    }
}

/// YouTube colours are ARGB integers.
fn argb(v: Option<&Value>) -> Option<gpui_kit::Rgba> {
    let v = v?.as_u64()? as u32;
    Some(rgba_u32((v << 8) | 0xFF))
}

const MEMBER_ACCENT: u32 = 0x2BA640FF;
const SUPER_CHAT_ACCENT: u32 = 0x1E88E5FF;
const GIFT_ACCENT: u32 = 0xAB47BCFF;

struct Draft {
    id: String,
    at: Option<DateTime<Local>>,
    author: Option<Author>,
    text: String,
    natives: Vec<NativeEmote>,
    kind: MessageKind,
    system: Option<String>,
}

fn build(channel: &ChannelState, d: Draft, my_logins: &[String]) -> ChatEvent {
    let user_id = d.author.as_ref().map(|a| a.id.clone()).unwrap_or_default();
    let is_me = d.author.as_ref().is_some_and(|a| my_logins.iter().any(|m| m.eq_ignore_ascii_case(&a.login)));
    // YouTube doesn't say what we are in a chat until we write in it.
    if let (true, Some(a)) = (is_me, &d.author) {
        *channel.my_role.write() = Some(super::users::Role::of(a));
    }
    let tok = tokenize(&d.text, &d.natives, channel, Platform::YouTube, &user_id, my_logins);
    let system = d.system.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    let plain = match (&system, d.text.is_empty()) {
        (Some(sys), true) => sys.clone(),
        (Some(sys), false) => format!("{sys} {}", d.text),
        (None, _) => d.text.clone(),
    };
    ChatEvent::Message(Arc::new(ChatMessage {
        id: d.id,
        channel: channel.key.clone(),
        received_at: d.at.unwrap_or_else(Local::now),
        author: d.author,
        segments: tok.segments,
        kind: d.kind,
        reply: None,
        system_text: system.map(SharedString::from),
        mentions_me: tok.mentions_me && !is_me,
        plain_text: plain,
        deleted: AtomicBool::new(false),
        historical: false,
    }))
}

/// Map one chat item (`{"liveChat…Renderer": {...}}`) to chat events.
fn handle_renderer(channel: &ChannelState, item: &Value, my_logins: &[String]) -> Vec<ChatEvent> {
    let Some((kind, r)) = item.as_object().and_then(|o| o.iter().next()) else { return vec![] };
    let id = s(r, "id").unwrap_or_default();
    let at = s(r, "timestampUsec")
        .and_then(|t| t.parse::<i64>().ok())
        .and_then(|us| Local.timestamp_micros(us).single());
    let draft = |author: Option<Author>, text: String, natives: Vec<NativeEmote>, kind: MessageKind, system: Option<String>| Draft {
        id: id.clone(),
        at,
        author,
        text,
        natives,
        kind,
        system,
    };
    let d = match kind.as_str() {
        "liveChatTextMessageRenderer" => {
            let (text, natives) = runs_to_text(r.get("message"));
            remember_emotes(channel, &natives);
            draft(web_author(r, r), text, natives, MessageKind::Chat, None)
        }
        "liveChatPaidMessageRenderer" => {
            let (text, natives) = runs_to_text(r.get("message"));
            remember_emotes(channel, &natives);
            let amount = text_of(r.get("purchaseAmountText"));
            let accent = argb(r.get("headerBackgroundColor"))
                .or_else(|| argb(r.get("bodyBackgroundColor")))
                .unwrap_or(rgba_u32(SUPER_CHAT_ACCENT));
            draft(web_author(r, r), text, natives, MessageKind::Event { accent }, Some(format!("{amount} Super Chat")))
        }
        "liveChatPaidStickerRenderer" => {
            let amount = text_of(r.get("purchaseAmountText"));
            let label = s(r.pointer("/sticker/accessibility/accessibilityData").unwrap_or(&Value::Null), "label")
                .unwrap_or_else(|| "Sticker".into());
            let accent = argb(r.get("backgroundColor"))
                .or_else(|| argb(r.get("moneyChipBackgroundColor")))
                .unwrap_or(rgba_u32(SUPER_CHAT_ACCENT));
            let (text, natives) = match image_emote(format!("sticker:{id}"), label.clone(), r.get("sticker"), 56.0) {
                Some(emote) => (label.clone(), vec![NativeEmote { start: 0, end: label.chars().count(), emote }]),
                None => (label, vec![]),
            };
            draft(web_author(r, r), text, natives, MessageKind::Event { accent }, Some(format!("{amount} Super Sticker")))
        }
        "liveChatMembershipItemRenderer" => {
            let (text, natives) = runs_to_text(r.get("message"));
            remember_emotes(channel, &natives);
            let primary = text_of(r.get("headerPrimaryText"));
            let sub = text_of(r.get("headerSubtext"));
            let system = match (primary.trim(), sub.trim()) {
                ("", "") => "New member".to_string(),
                ("", s) | (s, "") => s.to_string(),
                (p, s) => format!("{p} · {s}"),
            };
            draft(web_author(r, r), text, natives, MessageKind::Event { accent: rgba_u32(MEMBER_ACCENT) }, Some(system))
        }
        "liveChatSponsorshipsGiftPurchaseAnnouncementRenderer" => {
            let header = r.pointer("/header/liveChatSponsorshipsHeaderRenderer").unwrap_or(&Value::Null);
            let system = Some(text_of(header.get("primaryText"))).filter(|t| !t.trim().is_empty());
            draft(
                web_author(r, header),
                String::new(),
                vec![],
                MessageKind::Event { accent: rgba_u32(MEMBER_ACCENT) },
                Some(system.unwrap_or_else(|| "Gifted memberships".into())),
            )
        }
        "liveChatSponsorshipsGiftRedemptionAnnouncementRenderer" => {
            let system = Some(text_of(r.get("message"))).filter(|t| !t.trim().is_empty());
            draft(
                web_author(r, r),
                String::new(),
                vec![],
                MessageKind::Event { accent: rgba_u32(MEMBER_ACCENT) },
                Some(system.unwrap_or_else(|| "received a gift membership".into())),
            )
        }
        // Jewels gifts: no channel id, only a name.
        "giftMessageViewModel" => {
            let name = text_of(r.get("authorName")).trim().to_string();
            let author = (!name.is_empty()).then(|| make_author(name.clone(), name, Roles::default()));
            let what = text_of(r.get("text"));
            draft(author, String::new(), vec![], MessageKind::Event { accent: rgba_u32(GIFT_ACCENT) }, Some(what))
        }
        "liveChatModeChangeMessageRenderer" => {
            let text = [text_of(r.get("text")), text_of(r.get("subtext"))]
                .into_iter()
                .filter(|t| !t.trim().is_empty())
                .collect::<Vec<_>>()
                .join(" — ");
            if text.is_empty() {
                return vec![];
            }
            return vec![ChatEvent::Message(Arc::new(ChatMessage::system(channel.key.clone(), text)))];
        }
        // Welcome banners, placeholders, polls, tickers…
        _ => return vec![],
    };
    vec![build(channel, d, my_logins)]
}

/// Map one `get_live_chat` action to chat events.
pub fn handle_action(channel: &ChannelState, action: &Value, my_logins: &[String]) -> Vec<ChatEvent> {
    let key = &channel.key;
    if let Some(item) = action.pointer("/addChatItemAction/item") {
        return handle_renderer(channel, item, my_logins);
    }
    if let Some(item) = action.pointer("/replaceChatItemAction/replacementItem") {
        return handle_renderer(channel, item, my_logins);
    }
    for k in ["markChatItemAsDeletedAction", "removeChatItemAction"] {
        if let Some(mid) = action.get(k).and_then(|a| s(a, "targetItemId")) {
            return vec![ChatEvent::DeleteMessage { channel: key.clone(), message_id: mid }];
        }
    }
    for k in ["markChatItemsByAuthorAsDeletedAction", "removeChatItemByAuthorAction"] {
        if let Some(uid) = action.get(k).and_then(|a| s(a, "externalChannelId")) {
            return vec![ChatEvent::ClearUser { channel: key.clone(), user_id: uid }];
        }
    }
    if let Some(actions) = action.pointer("/replayChatItemAction/actions").and_then(|a| a.as_array()) {
        return actions.iter().flat_map(|a| handle_action(channel, a, my_logins)).collect();
    }
    vec![]
}

// ---------------------------------------------------------------------------
// Connection
// ---------------------------------------------------------------------------

pub fn connect(channel: Arc<ChannelState>, tx: UnboundedSender<ChatEvent>) -> Connection {
    let (outgoing, rx) = tokio::sync::mpsc::unbounded_channel();
    let task = crate::rt::spawn(run(channel, tx, rx)).abort_handle();
    Connection { outgoing, task }
}

/// What sending needs: the live video and (lazily resolved) its Data API chat id.
#[derive(Default)]
struct SendCtx {
    video_id: Option<String>,
    chat_id: Option<String>,
}

impl SendCtx {
    fn set_video(&mut self, video: Option<String>) {
        if self.video_id != video {
            self.video_id = video;
            self.chat_id = None;
        }
    }
}

/// Message ids already shown (the first poll after (re)connecting returns a backlog).
struct Seen {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    const CAP: usize = 4000;

    fn new() -> Self {
        Self { set: HashSet::new(), order: VecDeque::new() }
    }

    /// True if `id` is new.
    fn insert(&mut self, id: &str) -> bool {
        if id.is_empty() {
            return true;
        }
        if !self.set.insert(id.to_string()) {
            return false;
        }
        self.order.push_back(id.to_string());
        if self.order.len() > Self::CAP {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

/// Sleep for `dur` while answering outgoing messages. Returns false to stop.
async fn wait(
    dur: Duration,
    channel: &ChannelState,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    ctx: &mut SendCtx,
) -> bool {
    let sleep = tokio::time::sleep(dur);
    tokio::pin!(sleep);
    loop {
        tokio::select! {
            _ = &mut sleep => return !tx.is_closed(),
            out = rx.recv() => match out {
                None => return false,
                Some(Outgoing::Say { text, .. }) => send(channel, tx, ctx, text).await,
            },
        }
    }
}

fn set_live(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, live: Option<LiveInfo>) {
    let changed = {
        let mut info = channel.info.write();
        let was = info.live.as_ref().map(|l| (l.video_id.clone(), l.title.clone(), l.viewers));
        let now = live.as_ref().map(|l| (l.video_id.clone(), l.title.clone(), l.viewers));
        info.live = live;
        (was != now).then(|| info.clone())
    };
    if let Some(info) = changed {
        emit(tx, ChatEvent::ChannelUpdated(info));
        crate::rt::request_redraw();
    }
}

async fn run(
    channel: Arc<ChannelState>,
    tx: UnboundedSender<ChatEvent>,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
) {
    let key = channel.key.clone();
    let channel_id = key.id.clone();
    let my_logins = my_logins(crate::model::Platform::YouTube);
    let mut ctx = SendCtx::default();
    let mut seen = Seen::new();
    let mut attempt: u32 = 0;

    if !emit_status(&tx, &key, ConnStatus::Connecting) {
        return;
    }

    'outer: loop {
        // --- Phase 1: is the channel live? ----------------------------------
        let video = match live_video(&channel_id).await {
            Ok(v) => v,
            Err(err) => {
                if !report_error(&channel, &tx, &mut rx, &mut ctx, &err, &mut attempt).await {
                    return;
                }
                continue;
            }
        };
        let Some(video) = video.filter(|v| v.live) else {
            attempt = 0;
            ctx.set_video(None);
            set_live(&channel, &tx, None);
            if !emit_status(&tx, &key, ConnStatus::Idle("Not live".into())) {
                return;
            }
            if !wait(OFFLINE_RECHECK, &channel, &tx, &mut rx, &mut ctx).await {
                return;
            }
            continue;
        };
        ctx.set_video(Some(video.video_id.clone()));
        let mut live = video.info();
        set_live(&channel, &tx, Some(live.clone()));

        // --- Phase 2: open the chat -----------------------------------------
        let (session, mut continuation) = match open_chat(&video.video_id).await {
            Ok(ChatPage::Chat { session, continuation }) => (session, continuation),
            Ok(ChatPage::Unavailable(reason)) => {
                attempt = 0;
                if !emit_status(&tx, &key, ConnStatus::Idle(reason)) {
                    return;
                }
                if !wait(OFFLINE_RECHECK, &channel, &tx, &mut rx, &mut ctx).await {
                    return;
                }
                continue;
            }
            Err(err) => {
                if !report_error(&channel, &tx, &mut rx, &mut ctx, &err, &mut attempt).await {
                    return;
                }
                continue;
            }
        };
        if !emit_status(&tx, &key, ConnStatus::Connected) {
            return;
        }
        attempt = 0;
        let mut last_meta = Instant::now();

        // --- Phase 3: poll ----------------------------------------------------
        loop {
            let body = match session.post("live_chat/get_live_chat", json!({"continuation": continuation})).await {
                Ok(Some(body)) => body,
                Ok(None) => {
                    if !stream_ended(&channel, &tx, &mut rx, &mut ctx).await {
                        return;
                    }
                    continue 'outer;
                }
                Err(err) => {
                    if attempt >= MAX_POLL_FAILURES {
                        // Maybe the key / client version rotated: start over.
                        continue 'outer;
                    }
                    if !report_error(&channel, &tx, &mut rx, &mut ctx, &err, &mut attempt).await {
                        return;
                    }
                    continue;
                }
            };
            if attempt > 0 {
                attempt = 0;
                if !emit_status(&tx, &key, ConnStatus::Connected) {
                    return;
                }
            }
            let Some(chat) = body.pointer("/continuationContents/liveChatContinuation") else {
                if !stream_ended(&channel, &tx, &mut rx, &mut ctx).await {
                    return;
                }
                continue 'outer;
            };
            for action in chat.get("actions").and_then(|a| a.as_array()).into_iter().flatten() {
                for ev in handle_action(&channel, action, &my_logins) {
                    if let ChatEvent::Message(m) = &ev {
                        if !seen.insert(&m.id) {
                            continue;
                        }
                    }
                    if !emit(&tx, ev) {
                        return;
                    }
                }
            }
            let Some((next, timeout)) = chat.pointer("/continuations/0").and_then(continuation_of) else {
                if !stream_ended(&channel, &tx, &mut rx, &mut ctx).await {
                    return;
                }
                continue 'outer;
            };
            continuation = next;

            if last_meta.elapsed() >= META_INTERVAL {
                last_meta = Instant::now();
                match updated_metadata(&session, &video.video_id).await {
                    Ok((viewers, title)) => {
                        live.viewers = viewers.or(live.viewers);
                        live.title = title.unwrap_or(live.title);
                        set_live(&channel, &tx, Some(live.clone()));
                    }
                    Err(err) => log::debug!("youtube metadata for {}: {err:#}", video.video_id),
                }
            }

            let interval = Duration::from_millis(timeout.unwrap_or(5000)).clamp(MIN_POLL, MAX_POLL);
            if !wait(interval, &channel, &tx, &mut rx, &mut ctx).await {
                return;
            }
        }
    }
}

/// The chat stopped returning continuations: mark offline and pause briefly.
async fn stream_ended(
    channel: &ChannelState,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    ctx: &mut SendCtx,
) -> bool {
    ctx.set_video(None);
    set_live(channel, tx, None);
    if !emit_status(tx, &channel.key, ConnStatus::Idle("Stream ended".into())) {
        return false;
    }
    wait(ENDED_RECHECK, channel, tx, rx, ctx).await
}

/// Report a network error as a status and back off. Returns false to stop.
async fn report_error(
    channel: &ChannelState,
    tx: &UnboundedSender<ChatEvent>,
    rx: &mut tokio::sync::mpsc::UnboundedReceiver<Outgoing>,
    ctx: &mut SendCtx,
    err: &anyhow::Error,
    attempt: &mut u32,
) -> bool {
    log::warn!("youtube {}: {err:#}", channel.key.id);
    let delay = backoff(*attempt);
    *attempt = attempt.saturating_add(1);
    if !emit_status(tx, &channel.key, ConnStatus::Disconnected(format!("{err:#}"))) {
        return false;
    }
    wait(delay, channel, tx, rx, ctx).await
}

/// The Data API chat id of a live video (1 quota unit, user's token).
async fn active_chat_id(video_id: &str, token: &str) -> anyhow::Result<Option<String>> {
    let resp = crate::rt::http()
        .get(format!("{API}/videos"))
        .query(&[("part", "liveStreamingDetails"), ("id", video_id)])
        .bearer_auth(token)
        .send()
        .await?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(api_error(status.as_u16(), &body).into());
    }
    Ok(body.pointer("/items/0/liveStreamingDetails").and_then(|d| s(d, "activeLiveChatId")))
}

/// Bans made since the app started: YouTube only lifts one by its own id, which it tells nobody but whoever made it.
static BANS: parking_lot::Mutex<Vec<((String, String), String)>> = parking_lot::Mutex::new(Vec::new());

/// Ban or time out a chatter, or lift a ban made here.
pub async fn moderate(channel: &ChannelInfo, account: &crate::config::Account, user_id: &str, action: &super::users::ModAction) -> anyhow::Result<()> {
    use super::users::ModAction;
    let who = (channel.id.clone(), user_id.to_string());
    let check = async |r: reqwest::Response| -> anyhow::Result<Value> {
        let status = r.status();
        let v: Value = r.json().await.unwrap_or(Value::Null);
        if status.is_success() { Ok(v) } else { Err(api_error(status.as_u16(), &v).into()) }
    };
    let http = crate::rt::http();
    let kind = match action {
        ModAction::Ban => json!({ "type": "permanent" }),
        ModAction::Timeout(secs) => json!({ "type": "temporary", "banDurationSeconds": (*secs).clamp(1, 86_400) }),
        ModAction::Unban => {
            let Some(id) = BANS.lock().iter().rev().find(|(w, _)| *w == who).map(|(_, id)| id.clone()) else {
                anyhow::bail!("YouTube only lets you lift older bans on its own site")
            };
            check(http.delete(format!("{API}/liveChat/bans")).query(&[("id", &id)]).bearer_auth(&account.access_token).send().await?).await?;
            BANS.lock().retain(|(w, _)| *w != who);
            return Ok(());
        }
        ModAction::Delete(_) => anyhow::bail!("YouTube only lets you delete messages on its own site"),
        ModAction::Mod | ModAction::Unmod | ModAction::Vip | ModAction::Unvip => anyhow::bail!("YouTube only lets you change moderators on its own site"),
    };
    let video = channel.live.as_ref().and_then(|l| l.video_id.clone()).ok_or_else(|| anyhow::anyhow!("This channel isn't live"))?;
    let chat = active_chat_id(&video, &account.access_token).await?.ok_or_else(|| anyhow::anyhow!("This stream has no live chat"))?;
    let mut snippet = kind;
    snippet["liveChatId"] = json!(chat);
    snippet["bannedUserDetails"] = json!({ "channelId": user_id });
    let req = http.post(format!("{API}/liveChat/bans")).query(&[("part", "snippet")]).bearer_auth(&account.access_token);
    let v = check(req.json(&json!({ "snippet": snippet })).send().await?).await?;
    if let Some(id) = s(&v, "id") {
        BANS.lock().push((who, id));
    }
    Ok(())
}

/// Send via `liveChatMessages.insert` with the logged-in account. YouTube
/// returns our message in the next poll, so there is no local echo.
async fn send(channel: &ChannelState, tx: &UnboundedSender<ChatEvent>, ctx: &mut SendCtx, text: String) {
    let key = channel.key.clone();
    let Some(account) = crate::config::account(Platform::YouTube) else {
        emit_system(tx, &key, "Log in to YouTube to chat.");
        return;
    };
    let Some(video_id) = ctx.video_id.clone() else {
        emit_system(tx, &key, "This YouTube channel is not live — message not sent.");
        return;
    };
    let text = text.replace(['\r', '\n'], " ").trim().to_string();
    if text.is_empty() {
        return;
    }
    let account = crate::auth::ensure_fresh(account).await;
    if ctx.chat_id.is_none() {
        match active_chat_id(&video_id, &account.access_token).await {
            Ok(Some(id)) => ctx.chat_id = Some(id),
            Ok(None) => {
                emit_system(tx, &key, "YouTube: this stream has no active live chat — message not sent.");
                return;
            }
            Err(err) => {
                emit_system(tx, &key, format!("YouTube: message not sent ({err:#})"));
                return;
            }
        }
    }
    let Some(chat_id) = ctx.chat_id.clone() else { return };
    let body = json!({
        "snippet": {
            "liveChatId": chat_id,
            "type": "textMessageEvent",
            "textMessageDetails": {"messageText": text}
        }
    });
    let res = crate::rt::http()
        .post(format!("{API}/liveChat/messages"))
        .query(&[("part", "snippet")])
        .bearer_auth(&account.access_token)
        .json(&body)
        .send()
        .await;
    match res {
        Ok(r) if r.status().is_success() => {}
        Ok(r) => {
            let status = r.status().as_u16();
            let v: Value = r.json().await.unwrap_or(Value::Null);
            let e = api_error(status, &v);
            if matches!(e.reason.as_str(), "liveChatEnded" | "liveChatNotFound") {
                ctx.chat_id = None;
            }
            emit_system(tx, &key, format!("YouTube: message not sent ({e})"));
        }
        Err(err) => {
            emit_system(tx, &key, format!("YouTube: message not sent ({err})"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_feed_titles() {
        assert_eq!(xml_unescape("Q&amp;A &quot;live&quot; &lt;3"), "Q&A \"live\" <3");
    }
    use futures::StreamExt;

    fn test_channel() -> Arc<ChannelState> {
        ChannelState::new(ChannelInfo {
            platform: Platform::YouTube,
            id: "UCx".into(),
            login: "@x".into(),
            display_name: "x".into(),
            avatar_url: None,
            kick_chatroom_id: None,
            kick_channel_id: None,
            live: None, last_title: None,
        })
    }

    fn message(ev: &ChatEvent) -> &ChatMessage {
        match ev {
            ChatEvent::Message(m) => m,
            other => panic!("expected a message, got {other:?}"),
        }
    }

    #[test]
    fn targets() {
        assert_eq!(parse_target("@LofiGirl").unwrap(), Target::Handle("@LofiGirl".into()));
        assert_eq!(parse_target("lofigirl").unwrap(), Target::Handle("@lofigirl".into()));
        assert_eq!(parse_target("https://www.youtube.com/@LofiGirl/streams").unwrap(), Target::Handle("@LofiGirl".into()));
        assert_eq!(
            parse_target("youtube.com/channel/UCSJ4gkVC6NrvII8umztf0Ow").unwrap(),
            Target::ChannelId("UCSJ4gkVC6NrvII8umztf0Ow".into())
        );
        assert_eq!(parse_target("UCSJ4gkVC6NrvII8umztf0Ow").unwrap(), Target::ChannelId("UCSJ4gkVC6NrvII8umztf0Ow".into()));
        assert_eq!(parse_target("https://www.youtube.com/watch?v=jfKfPfyJRdk&t=1").unwrap(), Target::Video("jfKfPfyJRdk".into()));
        assert_eq!(parse_target("https://youtu.be/jfKfPfyJRdk").unwrap(), Target::Video("jfKfPfyJRdk".into()));
        assert_eq!(parse_target("https://youtube.com/live/jfKfPfyJRdk?si=x").unwrap(), Target::Video("jfKfPfyJRdk".into()));
        assert_eq!(parse_target("https://www.youtube.com/live_chat?v=jfKfPfyJRdk").unwrap(), Target::Video("jfKfPfyJRdk".into()));
        assert_eq!(parse_target("https://www.youtube.com/user/foo").unwrap(), Target::Username("foo".into()));
        assert_eq!(parse_target("https://www.youtube.com/c/LofiGirl").unwrap(), Target::Custom("LofiGirl".into()));
        assert!(parse_target("https://youtube.com/").is_err());
    }

    #[test]
    fn page_extraction() {
        let html = r#"<html><head><link rel="canonical" href="https://www.youtube.com/watch?v=4t4AQ15yj1M">
            <meta property="og:title" content="Lofi &amp; Girl &#39;radio&#39;">
            <script>(function(){ytcfg.set({"INNERTUBE_API_KEY":"AIzaKEY","INNERTUBE_CONTEXT_CLIENT_VERSION":"2.20261214.00.00"});})</script>
            <script>a.ytInitialPlayerResponse,a.ytInitialData;</script>
            <script nonce="x">var ytInitialPlayerResponse = {"videoDetails":{"videoId":"4t4AQ15yj1M","title":"lofi {radio}","channelId":"UCSJ4gkVC6NrvII8umztf0Ow","isLive":true,"isLiveContent":true}};var meta = 1;</script>
            <script>window["ytInitialData"] = {"contents":{"x":"};"},"viewCount":{"originalViewCount":"11396"}};</script>
            "originalViewCount":"11396"
            </head></html>"#;
        assert_eq!(meta_content(html, "property=\"og:title\"").as_deref(), Some("Lofi & Girl 'radio'"));
        let v = parse_watch_page(html).unwrap();
        assert_eq!(
            v,
            LiveVideo {
                video_id: "4t4AQ15yj1M".into(),
                channel_id: "UCSJ4gkVC6NrvII8umztf0Ow".into(),
                title: "lofi {radio}".into(),
                live: true,
                viewers: Some(11396),
            }
        );
        assert_eq!(extract_json(html, "ytInitialData").unwrap()["contents"]["x"], "};");
        let sess = WebSession::from_html(html).unwrap();
        assert_eq!(sess.api_key, "AIzaKEY");
        assert_eq!(sess.client_version, "2.20261214.00.00");

        // Offline: the /live page is just the channel page.
        let channel = r#"<meta itemprop="identifier" content="UCBJycsmduvYEL83R_U4JriQ"><meta property="og:title" content="Marques Brownlee">
            <meta property="og:image" content="https://yt3.googleusercontent.com/abc=s900-c-k-c0x00ffffff-no-rj">
            <script>var ytInitialData = {"metadata":{"channelMetadataRenderer":{"title":"Marques Brownlee","externalId":"UCBJycsmduvYEL83R_U4JriQ","vanityChannelUrl":"http://www.youtube.com/@mkbhd"}}};</script>"#;
        assert!(parse_watch_page(channel).is_none());
        let info = parse_channel_page(channel).unwrap();
        assert_eq!(info.id, "UCBJycsmduvYEL83R_U4JriQ");
        assert_eq!(info.login, "@mkbhd");
        assert_eq!(info.display_name, "Marques Brownlee");
        assert_eq!(info.avatar_url.as_deref(), Some("https://yt3.googleusercontent.com/abc=s176-c-k-c0x00ffffff-no-rj"));
    }

    #[test]
    fn chat_page_prefers_live_chat() {
        let html = r#"ytcfg.set({"INNERTUBE_API_KEY":"K","INNERTUBE_CONTEXT_CLIENT_VERSION":"2.1"});
            window["ytInitialData"] = {"contents":{"liveChatRenderer":{
              "continuations":[{"invalidationContinuationData":{"timeoutMs":10000,"continuation":"TOP_INVALIDATION"}}],
              "header":{"liveChatHeaderRenderer":{"viewSelector":{"sortFilterSubMenuRenderer":{"subMenuItems":[
                {"title":"Top chat","selected":true,"continuation":{"reloadContinuationData":{"continuation":"TOP"}}},
                {"title":"Live chat","selected":false,"continuation":{"reloadContinuationData":{"continuation":"ALL"}}}]}}}}}}};"#;
        match parse_chat_page(html).unwrap() {
            ChatPage::Chat { session, continuation } => {
                assert_eq!(continuation, "ALL");
                assert_eq!(session.api_key, "K");
            }
            other => panic!("{other:?}"),
        }
        let disabled = r#""INNERTUBE_API_KEY":"K" var ytInitialData = {"contents":{"messageRenderer":{"text":{"runs":[{"text":"Chat is disabled for this live stream."}]}}}};"#;
        assert!(matches!(parse_chat_page(disabled).unwrap(), ChatPage::Unavailable(r) if r.contains("disabled")));
    }

    #[test]
    fn image_sizes() {
        assert_eq!(
            resize_image("https://yt3.ggpht.com/LSXV=w24-h24-c-k-nd", 48),
            "https://yt3.ggpht.com/LSXV=w48-h48-c-k-nd"
        );
        assert_eq!(resize_image("https://yt3.ggpht.com/Na3g=s16-c-k", 64), "https://yt3.ggpht.com/Na3g=s64-c-k");
        assert_eq!(resize_image("https://example.com/a.png?x=s16", 64), "https://example.com/a.png?x=s16");
        let c = argb(Some(&json!(4280191205u64))).unwrap(); // 0xFF1E88E5
        assert_eq!((c.r, c.a), (0x1E as f32 / 255.0, 1.0));
    }

    /// Trimmed real `get_live_chat` actions.
    fn sample_actions() -> Value {
        json!([
            {"addChatItemAction": {"item": {"liveChatTextMessageRenderer": {
                "message": {"runs": [
                    {"text": "hi "},
                    {"emoji": {"emojiId": "UCDvm7YoLE5r3ZZ6MWyD2vGQ/8NQEa6bVIOmFrr4Prfv2gQg",
                        "shortcuts": [":_nickmercsLit:", ":nickmercsLit:"],
                        "image": {"thumbnails": [
                            {"url": "https://yt3.ggpht.com/LSXV=w24-h24-c-k-nd", "width": 24},
                            {"url": "https://yt3.ggpht.com/LSXV=w48-h48-c-k-nd", "width": 48}],
                            "accessibility": {"accessibilityData": {"label": "nickmercsLit"}}},
                        "isCustomEmoji": true}},
                    {"text": "!"},
                    {"emoji": {"emojiId": "🥲", "shortcuts": [":smiling_face_with_tear:"],
                        "image": {"thumbnails": [{"url": "https://fonts.gstatic.com/s/e/notoemoji/15.1/1f972/72.png"}]}}},
                    {"text": " https://play.underdogsports.com/vgwg/...", "navigationEndpoint": {"urlEndpoint": {
                        "url": "https://www.youtube.com/redirect?event=live_chat&redir_token=X&q=https%3A%2F%2Fplay.underdogsports.com%2Fvgwg%2Fp-mfam"}}}
                ]},
                "authorName": {"simpleText": "@NEPS-Y"},
                "id": "ChwKGkNLanI0c3o5MVpnREZUM2c1d01kZkhrRWx3",
                "timestampUsec": "1797357269729285",
                "authorBadges": [
                    {"liveChatAuthorBadgeRenderer": {"icon": {"iconType": "MODERATOR"}, "tooltip": "Moderator"}},
                    {"liveChatAuthorBadgeRenderer": {"customThumbnail": {"thumbnails": [
                        {"url": "https://yt3.ggpht.com/Na3g=s16-c-k", "width": 16},
                        {"url": "https://yt3.ggpht.com/Na3g=s32-c-k", "width": 32}]},
                        "tooltip": "Member (1 month)"}}],
                "authorExternalChannelId": "UCoF2IC3p2jcPjSm7sgFU9KQ"
            }}}},
            {"addChatItemAction": {"item": {"liveChatPaidMessageRenderer": {
                "id": "paid1", "timestampUsec": "1797357269729285",
                "authorName": {"simpleText": "@alice"},
                "purchaseAmountText": {"simpleText": "$5.00"},
                "message": {"runs": [{"text": "great stream"}]},
                "headerBackgroundColor": 4278248959u64,
                "authorExternalChannelId": "UCa"
            }}}},
            {"addChatItemAction": {"item": {"liveChatMembershipItemRenderer": {
                "id": "mem1", "authorExternalChannelId": "UCb", "authorName": {"simpleText": "@bob"},
                "headerPrimaryText": {"runs": [{"text": "Member for "}, {"text": "6"}, {"text": " months"}]},
                "headerSubtext": {"simpleText": "The Fam"},
                "message": {"runs": [{"text": "love it"}]}
            }}}},
            {"addChatItemAction": {"item": {"liveChatSponsorshipsGiftPurchaseAnnouncementRenderer": {
                "id": "gift1", "authorExternalChannelId": "UCWShQ5l6ZbEWH6d6K7Pf9Ew",
                "header": {"liveChatSponsorshipsHeaderRenderer": {
                    "authorName": {"simpleText": "@Penniez21"},
                    "primaryText": {"runs": [{"text": "Sent ", "bold": true}, {"text": "50", "bold": true}, {"text": " ", "bold": true},
                        {"text": "NICKMERCS", "bold": true}, {"text": " gift memberships", "bold": true}]},
                    "authorBadges": [{"liveChatAuthorBadgeRenderer": {"customThumbnail": {"thumbnails": [
                        {"url": "https://yt3.ggpht.com/Ui=s16-c-k"}]}, "tooltip": "Member (6 months)"}}]
                }}
            }}}},
            {"addChatItemAction": {"item": {"giftMessageViewModel": {
                "text": {"content": "sent Treat"}, "authorName": {"content": "@kyivansepar269 "},
                "id": "jewel1"
            }}}},
            {"addChatItemAction": {"item": {"liveChatViewerEngagementMessageRenderer": {
                "id": "welcome", "message": {"runs": [{"text": "Welcome to live chat!"}]}
            }}}},
            {"removeChatItemAction": {"targetItemId": "ChwKGkNKYWZ5Y3o5MVpnREZWcm41d01kQTNJNFBR"}},
            {"markChatItemAsDeletedAction": {"targetItemId": "old1", "deletedStateMessage": {"runs": [{"text": "[message retracted]"}]}}},
            {"removeChatItemByAuthorAction": {"externalChannelId": "UCN_oHtZCZW8rX0auXsJL9Dg"}},
            {"markChatItemsByAuthorAsDeletedAction": {"externalChannelId": "UCN2"}},
            {"liveChatReportModerationStateCommand": {}}
        ])
    }

    #[test]
    fn actions() {
        let ch = test_channel();
        let evs: Vec<ChatEvent> = sample_actions()
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|a| handle_action(&ch, a, &[]))
            .collect();
        assert_eq!(evs.len(), 9, "{evs:#?}");

        // Text message with a custom emoji, unicode emoji, link, mod + member badges.
        let m = message(&evs[0]);
        assert_eq!(m.kind, MessageKind::Chat);
        assert_eq!(m.id, "ChwKGkNLanI0c3o5MVpnREZUM2c1d01kZkhrRWx3");
        assert_eq!(m.plain_text, "hi :_nickmercsLit: !🥲 https://play.underdogsports.com/vgwg/p-mfam");
        assert_eq!(m.received_at.timestamp(), 1797357269);
        let emote = m
            .segments
            .iter()
            .find_map(|s| match s {
                crate::model::Segment::Emote { base: Some(e), .. } => Some(e.clone()),
                _ => None,
            })
            .expect("custom emoji segment");
        assert_eq!(emote.name.as_ref(), ":_nickmercsLit:");
        assert_eq!(emote.url, "https://yt3.ggpht.com/LSXV=w56-h56-c-k-nd");
        assert!(m.segments.iter().any(|s| matches!(s, crate::model::Segment::Link(l) if l.contains("p-mfam"))));
        let a = m.author.as_ref().unwrap();
        assert_eq!(a.id, "UCoF2IC3p2jcPjSm7sgFU9KQ");
        assert_eq!(a.login, "neps-y");
        assert_eq!(a.display_name.as_ref(), "NEPS-Y");
        assert_eq!(a.badges[0].url, "builtin:youtube/moderator");
        assert_eq!(a.badges[1].url, "https://yt3.ggpht.com/Na3g=s32-c-k");
        assert_eq!(a.badges[1].title.as_ref(), "Member (1 month)");
        assert!(ch.emotes.read().native.contains_key(":_nickmercsLit:"));

        let paid = message(&evs[1]);
        assert_eq!(paid.system_text.as_ref().map(|s| s.to_string()).as_deref(), Some("$5.00 Super Chat"));
        assert_eq!(paid.plain_text, "$5.00 Super Chat great stream");
        assert!(matches!(paid.kind, MessageKind::Event { accent } if accent == rgba_u32(0x00E5FFFF)));

        let mem = message(&evs[2]);
        assert_eq!(mem.system_text.as_ref().map(|s| s.to_string()).as_deref(), Some("Member for 6 months · The Fam"));
        assert_eq!(mem.plain_text, "Member for 6 months · The Fam love it");

        let gift = message(&evs[3]);
        assert_eq!(gift.system_text.as_ref().map(|s| s.to_string()).as_deref(), Some("Sent 50 NICKMERCS gift memberships"));
        let ga = gift.author.as_ref().unwrap();
        assert_eq!((ga.id.as_str(), ga.display_name.as_ref()), ("UCWShQ5l6ZbEWH6d6K7Pf9Ew", "Penniez21"));
        assert_eq!(ga.badges[0].title.as_ref(), "Member (6 months)");

        let jewel = message(&evs[4]);
        assert_eq!(jewel.plain_text, "sent Treat");
        assert_eq!(jewel.author.as_ref().unwrap().login, "kyivansepar269");

        assert!(matches!(&evs[5], ChatEvent::DeleteMessage { message_id, .. } if message_id == "ChwKGkNKYWZ5Y3o5MVpnREZWcm41d01kQTNJNFBR"));
        assert!(matches!(&evs[6], ChatEvent::DeleteMessage { message_id, .. } if message_id == "old1"));
        assert!(matches!(&evs[7], ChatEvent::ClearUser { user_id, .. } if user_id == "UCN_oHtZCZW8rX0auXsJL9Dg"));
        assert!(matches!(&evs[8], ChatEvent::ClearUser { user_id, .. } if user_id == "UCN2"));
    }

    #[test]
    fn sticker_and_continuations() {
        let ch = test_channel();
        let sticker = json!({"addChatItemAction": {"item": {"liveChatPaidStickerRenderer": {
            "id": "st1", "authorExternalChannelId": "UCc", "authorName": {"simpleText": "@carol"},
            "purchaseAmountText": {"simpleText": "€2.00"},
            "sticker": {"thumbnails": [{"url": "//lh3.googleusercontent.com/st=s40-rp"}, {"url": "//lh3.googleusercontent.com/st=s80-rp"}],
                "accessibility": {"accessibilityData": {"label": "Cat waving"}}},
            "backgroundColor": 4280150454u64
        }}}});
        let evs = handle_action(&ch, &sticker, &[]);
        let m = message(&evs[0]);
        assert_eq!(m.plain_text, "€2.00 Super Sticker Cat waving");
        assert!(matches!(&m.segments[0], crate::model::Segment::Emote { base: Some(e), .. } if e.url.starts_with("https://lh3.")));

        let c = json!({"invalidationContinuationData": {"timeoutMs": 10000, "continuation": "abc"}});
        assert_eq!(continuation_of(&c), Some(("abc".into(), Some(10000))));
        let c = json!({"timedContinuationData": {"timeoutMs": 2000, "continuation": "def"}});
        assert_eq!(continuation_of(&c), Some(("def".into(), Some(2000))));

        let mut seen = Seen::new();
        assert!(seen.insert("a"));
        assert!(!seen.insert("a"));
        assert!(seen.insert(""));
    }

    #[test]
    fn quota_error() {
        let body = json!({"error": {"code": 403, "message": "quota", "errors": [{"reason": "quotaExceeded"}]}});
        let e = api_error(403, &body);
        assert!(e.is_quota());
        assert!(e.to_string().contains("quota exceeded"));
    }

    /// Live: keyless lookups against youtube.com.
    /// `cargo test youtube_live_lookup -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn youtube_live_lookup() {
        crate::rt::runtime().block_on(async {
            let target = parse_target("@LofiGirl").unwrap();
            let info = web_lookup(&target, "@LofiGirl").await.expect("lookup").expect("found");
            println!("{info:?}");
            assert_eq!(info.id, "UCSJ4gkVC6NrvII8umztf0Ow");
            assert_eq!(info.login, "@LofiGirl");
            assert!(info.avatar_url.is_some());
            let live = info.live.as_ref().expect("Lofi Girl is live 24/7");
            assert!(live.video_id.is_some());
            assert!(live.viewers.is_some_and(|v| v > 0));

            let by_id = lookup("https://www.youtube.com/channel/UCSJ4gkVC6NrvII8umztf0Ow").await.expect("by id");
            assert_eq!(by_id.login, "@LofiGirl");
            let by_c = lookup("https://www.youtube.com/c/LofiGirl").await.expect("by /c/");
            assert_eq!(by_c.id, info.id);
            let video = live.video_id.clone().unwrap();
            let by_video = lookup(&format!("https://youtu.be/{video}")).await.expect("by video");
            assert_eq!(by_video.id, info.id);
            assert_eq!(by_video.live.and_then(|l| l.video_id), Some(video));
            let user = lookup("https://www.youtube.com/user/LinusTechTips").await.expect("by /user/");
            assert_eq!(user.id, "UCXuqSBlHAE6Xw-yeJA0Tunw");
            assert!(web_lookup(&parse_target("@thishandledoesnotexist12345zz").unwrap(), "x").await.unwrap().is_none());

            let refreshed = refresh_live(&info).await.expect("refresh_live");
            println!("refresh_live: {refreshed:?}");
            assert!(refreshed.is_some());
        });
    }

    /// Live: keyless chat connection.
    /// `YOUTUBE_TEST_CHANNEL=@NICKMERCS cargo test youtube_live_chat -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn youtube_live_chat() {
        let query = std::env::var("YOUTUBE_TEST_CHANNEL").unwrap_or_else(|_| "@LofiGirl".into());
        crate::rt::runtime().block_on(async move {
            let info = lookup(&query).await.expect("lookup");
            println!("info: {info:?}");
            let ch = ChannelState::new(info);
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            let conn = connect(ch, tx);
            let start = tokio::time::Instant::now();
            let end = start + Duration::from_secs(30);
            let (mut connected, mut chats, mut emotes) = (false, 0, 0);
            let mut connected_at = None;
            let mut after_backlog = 0;
            while let Ok(Some(ev)) = tokio::time::timeout_at(end, rx.next()).await {
                match ev {
                    ChatEvent::Status { status, .. } => {
                        println!("status: {status:?}");
                        if status == ConnStatus::Connected {
                            connected = true;
                            connected_at = Some(tokio::time::Instant::now());
                        }
                    }
                    ChatEvent::Message(m) => {
                        chats += 1;
                        if connected_at.is_some_and(|t| t.elapsed() > Duration::from_secs(3)) {
                            after_backlog += 1;
                        }
                        emotes += m.segments.iter().filter(|s| matches!(s, crate::model::Segment::Emote { .. })).count();
                        let a = m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default();
                        let badges: Vec<_> = m.author.iter().flat_map(|a| a.badges.iter().map(|b| b.title.to_string())).collect();
                        println!("[{:?}] {a} {badges:?}: {}", m.kind, m.plain_text);
                    }
                    other => println!("{other:?}"),
                }
            }
            drop(conn);
            println!("{chats} messages ({after_backlog} live after backlog), {emotes} emote segments");
            assert!(connected, "never connected");
            assert!(chats >= 3, "too few messages");
        });
    }
}
