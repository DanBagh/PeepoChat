//! Link previews ("compact embeds"): a tiny inline chip with site, title,
//! thumbnail and a few facts (duration, views, file size…).
//!
//! [`preview`] is called from render code: it never blocks. The first call
//! for a URL spawns a fetch on tokio; the result is cached and the UI is asked
//! to redraw when it arrives.
use crate::rt::BrowserUa;
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use crate::rt::Instant;

use gpui_kit::Rgba;
use parking_lot::Mutex;
use serde_json::Value;

use crate::model::parse_hex_color;

#[derive(Clone, Debug, PartialEq)]
pub enum LinkKind {
    Page,
    /// YouTube / Twitch VOD / clip etc.
    Video,
    Image,
    Audio,
    /// Direct video file (.mp4/.webm).
    VideoFile,
    /// Tweet / X post.
    Post,
}

#[derive(Clone, Debug)]
pub struct LinkPreview {
    pub url: String,
    pub kind: LinkKind,
    /// Short site label ("YouTube", "github.com").
    pub site: String,
    pub title: Option<String>,
    pub description: Option<String>,
    /// Author / channel / uploader.
    pub author: Option<String>,
    pub thumbnail: Option<String>,
    /// Extra compact facts: duration, views, file size…
    pub facts: Vec<String>,
    pub theme_color: Option<Rgba>,
    /// The site's own icon (favicon), shown in place of its name.
    pub icon: Option<String>,
}

impl LinkPreview {
    /// A preview built from the URL alone (no network).
    pub fn basic(url: &str) -> Self {
        let kind = classify(url);
        let thumbnail = (kind == LinkKind::Image).then(|| url.to_string());
        let title = match kind {
            LinkKind::Page | LinkKind::Video | LinkKind::Post => None,
            _ if vocaroo_id(url).is_some() => Some("Vocaroo recording".to_string()),
            _ => file_name(url),
        };
        Self {
            url: url.to_string(),
            kind,
            site: site_label(url),
            title,
            description: None,
            author: None,
            thumbnail,
            facts: Vec::new(),
            theme_color: None,
            icon: None,
        }
    }
}

/// Classify a URL without any network access.
/// Recording id of a Vocaroo link (voca.ro/<id> or vocaroo.com/<id>).
fn vocaroo_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").to_ascii_lowercase();
    if host != "voca.ro" && host != "vocaroo.com" {
        return None;
    }
    let mut segs = u.path_segments()?.filter(|s| !s.is_empty());
    let id = segs.next()?;
    (segs.next().is_none() && (10..=16).contains(&id.len()) && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_string())
}

/// Clip id of a Clyp link (clyp.it/<id>).
fn clyp_id(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_start_matches("www.").to_ascii_lowercase();
    if host != "clyp.it" {
        return None;
    }
    let mut segs = u.path_segments()?.filter(|s| !s.is_empty());
    let id = segs.next()?;
    (segs.next().is_none() && id.len() == 8 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_ascii_lowercase())
}

fn is_soundcloud(url: &str) -> bool {
    host_of(url).is_some_and(|h| h == "soundcloud.com" || h == "m.soundcloud.com" || h == "on.soundcloud.com")
}

async fn clyp_info(id: &str) -> anyhow::Result<Value> {
    let url = crate::rt::page_url(&format!("https://api.clyp.it/{id}"));
    Ok(crate::rt::http().get(url).send().await?.error_for_status()?.json().await?)
}

/// The URL of the audio file itself. Audio sites without a file extension point to their media server (Vocaroo) or are looked up (Clyp's file links are signed and expire); direct links stay as they are.
pub async fn media_url(url: &str) -> anyhow::Result<String> {
    if let Some(id) = vocaroo_id(url) {
        return Ok(format!("https://media1.vocaroo.com/mp3/{id}"));
    }
    if let Some(id) = clyp_id(url) {
        let v = clyp_info(&id).await?;
        return v.get("SecureMp3Url").or_else(|| v.get("Mp3Url")).and_then(Value::as_str).map(str::to_string).ok_or_else(|| anyhow::anyhow!("This Clyp clip isn't available"));
    }
    Ok(url.to_string())
}

pub fn classify(url: &str) -> LinkKind {
    if vocaroo_id(url).is_some() || clyp_id(url).is_some() {
        return LinkKind::Audio;
    }
    let lower = url.to_ascii_lowercase();
    let path = lower.split(['?', '#']).next().unwrap_or("");
    if [".mp3", ".ogg", ".oga", ".wav", ".flac", ".m4a", ".aac", ".opus"].iter().any(|e| path.ends_with(e)) {
        LinkKind::Audio
    } else if [".png", ".jpg", ".jpeg", ".gif", ".webp", ".avif"].iter().any(|e| path.ends_with(e)) {
        LinkKind::Image
    } else if [".mp4", ".webm", ".mov", ".mkv"].iter().any(|e| path.ends_with(e)) {
        LinkKind::VideoFile
    } else {
        LinkKind::Page
    }
}

fn kind_from_content_type(ct: &str) -> Option<LinkKind> {
    let ct = ct.to_ascii_lowercase();
    if ct.starts_with("image/") {
        Some(LinkKind::Image)
    } else if ct.starts_with("audio/") {
        Some(LinkKind::Audio)
    } else if ct.starts_with("video/") {
        Some(LinkKind::VideoFile)
    } else {
        None
    }
}

fn host_of(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    Some(u.host_str()?.trim_start_matches("www.").to_ascii_lowercase())
}

fn site_label(url: &str) -> String {
    host_of(url).unwrap_or_else(|| url.to_string())
}

fn file_name(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let last = u.path_segments()?.filter(|s| !s.is_empty()).next_back()?;
    let decoded = percent_decode(last);
    (!decoded.is_empty()).then_some(decoded)
}

fn percent_decode(s: &str) -> String {
    url::form_urlencoded::parse(format!("x={}", s.replace('+', "%2B")).as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
        .unwrap_or_else(|| s.to_string())
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

const CACHE_CAP: usize = 2000;
const TTL_OK: Duration = Duration::from_secs(60 * 60);
const TTL_FAIL: Duration = Duration::from_secs(10 * 60);

enum Slot {
    Loading,
    Ready { preview: Option<Arc<LinkPreview>>, at: Instant },
}

#[derive(Default)]
struct Cache {
    map: HashMap<String, Slot>,
    order: VecDeque<String>,
    /// Previews built without network (link previews disabled).
    offline: HashMap<String, Arc<LinkPreview>>,
}

fn cache() -> &'static Mutex<Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    C.get_or_init(Default::default)
}

impl Cache {
    fn insert(&mut self, url: String, slot: Slot) {
        if self.map.insert(url.clone(), slot).is_none() {
            self.order.push_back(url);
        }
        while self.map.len() > CACHE_CAP {
            let Some(old) = self.order.pop_front() else { break };
            self.map.remove(&old);
        }
        // `order` can accumulate keys that were re-inserted; keep it bounded.
        if self.order.len() > CACHE_CAP * 2 {
            let map = &self.map;
            let mut seen = std::collections::HashSet::new();
            self.order.retain(|k| map.contains_key(k) && seen.insert(k.clone()));
        }
    }
}

/// Cached preview for `url`, or `None` while loading / on failure. The first
/// call starts a background fetch and calls `rt::request_redraw()` when done.
pub fn preview(url: &str) -> Option<Arc<LinkPreview>> {
    let enabled = crate::config::config().read().settings.link_previews && !crate::streamer::active();
    let mut c = cache().lock();
    if !enabled {
        if c.offline.len() > CACHE_CAP {
            c.offline.clear();
        }
        return Some(c.offline.entry(url.to_string()).or_insert_with(|| Arc::new(LinkPreview::basic(url))).clone());
    }
    match c.map.get(url) {
        Some(Slot::Loading) => return None,
        Some(Slot::Ready { preview, at }) => {
            let ttl = if preview.is_some() { TTL_OK } else { TTL_FAIL };
            if at.elapsed() < ttl {
                return preview.clone();
            }
        }
        None => {}
    }
    c.insert(url.to_string(), Slot::Loading);
    drop(c);

    let url = url.to_string();
    crate::rt::spawn(async move {
        let result = match crate::rt::timeout(Duration::from_secs(20), fetch(&url)).await {
            Ok(Ok(p)) => Some(Arc::new(p)),
            Ok(Err(err)) => {
                log::debug!("link preview {url}: {err:#}");
                None
            }
            Err(_) => {
                log::debug!("link preview {url}: timed out");
                None
            }
        };
        cache().lock().insert(url, Slot::Ready { preview: result, at: Instant::now() });
        crate::rt::request_redraw();
    });
    None
}

// ---------------------------------------------------------------------------
// Fetch strategies
// ---------------------------------------------------------------------------

async fn fetch(url: &str) -> anyhow::Result<LinkPreview> {
    let mut p = fetch_any(url).await?;
    if p.icon.is_none() {
        p.icon = default_icon(url);
    }
    Ok(p)
}

/// The usual favicon address of the link's site. Twitter links live on x.com now.
fn default_icon(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    let host = match host.trim_start_matches("www.").trim_start_matches("mobile.") {
        "twitter.com" | "fxtwitter.com" | "vxtwitter.com" | "fixupx.com" => "x.com".to_string(),
        "youtu.be" | "m.youtube.com" | "music.youtube.com" => "www.youtube.com".to_string(),
        "clips.twitch.tv" | "m.twitch.tv" => "www.twitch.tv".to_string(),
        "voca.ro" => "vocaroo.com".to_string(),
        _ => host.clone(),
    };
    Some(format!("{}://{host}/favicon.ico", u.scheme()))
}

async fn fetch_any(url: &str) -> anyhow::Result<LinkPreview> {
    let parsed = url::Url::parse(url)?;
    if !matches!(parsed.scheme(), "http" | "https") {
        anyhow::bail!("unsupported scheme");
    }
    if let Some(id) = youtube_video_id(&parsed) {
        return fetch_youtube(url, &id).await;
    }
    if let Some((user, id)) = tweet_id(&parsed) {
        if let Ok(p) = fetch_tweet(url, &user, &id).await {
            return Ok(p);
        }
    }
    if let Some(id) = clyp_id(url) {
        return fetch_clyp(url, &id).await;
    }
    if let Some(id) = seventv_emote_id(&parsed) {
        if let Ok(p) = fetch_seventv_emote(url, &id).await {
            return Ok(p);
        }
    }
    if is_soundcloud(url) {
        if let Ok(p) = fetch_soundcloud(url).await {
            return Ok(p);
        }
    }
    match classify(url) {
        LinkKind::Page => {}
        kind => return Ok(fetch_file(url, kind).await),
    }
    let mut p = fetch_page(url).await?;
    if is_twitch_video(&parsed) {
        p.kind = LinkKind::Video;
        p.site = "Twitch".into();
    }
    Ok(p)
}

/// YouTube video id from watch / youtu.be / shorts / live / embed URLs.
pub(crate) fn youtube_video_id(u: &url::Url) -> Option<String> {
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
    let id = match host {
        "youtu.be" => segs.first().map(|s| s.to_string()),
        "youtube.com" | "youtube-nocookie.com" => match segs.as_slice() {
            ["watch", ..] => u.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.into_owned()),
            ["shorts" | "live" | "embed" | "v", id, ..] => Some(id.to_string()),
            _ => None,
        },
        _ => None,
    }?;
    let valid = id.len() >= 6 && id.len() <= 20 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    valid.then_some(id)
}

/// `(user, status id)` for X / Twitter status URLs.
pub(crate) fn tweet_id(u: &url::Url) -> Option<(String, String)> {
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("mobile.");
    if !matches!(host, "x.com" | "twitter.com" | "fxtwitter.com" | "vxtwitter.com" | "fixupx.com") {
        return None;
    }
    let segs: Vec<&str> = u.path_segments()?.filter(|p| !p.is_empty()).collect();
    match segs.as_slice() {
        [user, "status" | "statuses", id, ..] if id.chars().all(|c| c.is_ascii_digit()) => {
            Some((user.to_string(), id.to_string()))
        }
        _ => None,
    }
}

fn is_twitch_video(u: &url::Url) -> bool {
    let host = u.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("m.");
    if host == "clips.twitch.tv" {
        return true;
    }
    if host != "twitch.tv" {
        return false;
    }
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|p| !p.is_empty()).collect()).unwrap_or_default();
    matches!(segs.as_slice(), ["videos", ..] | [_, "clip", ..] | [_, "v", ..])
}

async fn fetch_youtube(url: &str, video_id: &str) -> anyhow::Result<LinkPreview> {
    let oembed = url::Url::parse_with_params("https://www.youtube.com/oembed", &[("url", url), ("format", "json")])?;
    let mut p = LinkPreview {
        url: url.to_string(),
        kind: LinkKind::Video,
        site: "YouTube".into(),
        title: None,
        description: None,
        author: None,
        thumbnail: Some(format!("https://i.ytimg.com/vi/{video_id}/hqdefault.jpg")),
        facts: Vec::new(),
        theme_color: Some(crate::model::rgba_u32(0xFF0033FF)),
        icon: None,
    };
    let key = crate::config::credentials().youtube_api_key;
    let api = async {
        if key.is_empty() {
            return None;
        }
        let api_url = url::Url::parse_with_params(
            "https://www.googleapis.com/youtube/v3/videos",
            &[("part", "snippet,contentDetails,statistics,liveStreamingDetails"), ("id", video_id), ("key", &key)],
        )
        .ok()?;
        crate::rt::get_json::<Value>(api_url.as_str()).await.ok()
    };
    let (oe, api) = futures::join!(crate::rt::get_json::<Value>(oembed.as_str()), api);
    if let Ok(oe) = &oe {
        p.title = oe.get("title").and_then(Value::as_str).map(str::to_string);
        p.author = oe.get("author_name").and_then(Value::as_str).map(str::to_string);
        if let Some(t) = oe.get("thumbnail_url").and_then(Value::as_str) {
            p.thumbnail = Some(t.to_string());
        }
    }
    if let Some(item) = api.as_ref().and_then(|v| v.get("items")).and_then(|i| i.get(0)) {
        let snippet = item.get("snippet");
        if p.title.is_none() {
            p.title = snippet.and_then(|s| s.get("title")).and_then(Value::as_str).map(str::to_string);
        }
        if p.author.is_none() {
            p.author = snippet.and_then(|s| s.get("channelTitle")).and_then(Value::as_str).map(str::to_string);
        }
        let live = snippet.and_then(|s| s.get("liveBroadcastContent")).and_then(Value::as_str) == Some("live");
        if live {
            p.facts.push("LIVE".into());
            if let Some(n) = item
                .get("liveStreamingDetails")
                .and_then(|l| l.get("concurrentViewers"))
                .and_then(json_u64)
            {
                p.facts.push(format!("{} watching", compact_count(n)));
            }
        } else {
            if let Some(d) = item
                .get("contentDetails")
                .and_then(|c| c.get("duration"))
                .and_then(Value::as_str)
                .and_then(format_iso8601_duration)
            {
                p.facts.push(d);
            }
            if let Some(n) = item.get("statistics").and_then(|s| s.get("viewCount")).and_then(json_u64) {
                p.facts.push(format!("{} views", compact_count(n)));
            }
        }
    } else if url.contains("/live/") {
        p.facts.push("LIVE".into());
    }
    if p.title.is_none() {
        // Private / removed video or oEmbed failure: fall back to the page.
        if let Err(err) = oe {
            anyhow::bail!("youtube oembed: {err:#}");
        }
    }
    Ok(p)
}

fn json_u64(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

async fn fetch_tweet(url: &str, user: &str, id: &str) -> anyhow::Result<LinkPreview> {
    let v: Value = crate::rt::get_json(&format!("https://api.fxtwitter.com/{user}/status/{id}")).await?;
    let t = v.get("tweet").ok_or_else(|| anyhow::anyhow!("no tweet"))?;
    let s = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_string);
    let author = t.get("author");
    let name = s(author.and_then(|a| a.get("name")));
    let handle = s(author.and_then(|a| a.get("screen_name")));
    let author = match (name, handle) {
        (Some(n), Some(h)) => Some(format!("{n} (@{h})")),
        (n, h) => n.or(h.map(|h| format!("@{h}"))),
    };
    let media = t.get("media");
    let thumbnail = media
        .and_then(|m| m.get("photos"))
        .and_then(|p| p.get(0))
        .and_then(|p| p.get("url"))
        .or_else(|| media.and_then(|m| m.get("videos")).and_then(|p| p.get(0)).and_then(|p| p.get("thumbnail_url")))
        .or_else(|| media.and_then(|m| m.get("all")).and_then(|p| p.get(0)).and_then(|p| p.get("thumbnail_url")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut facts = Vec::new();
    if let Some(n) = t.get("likes").and_then(json_u64) {
        facts.push(format!("{} likes", compact_count(n)));
    }
    if media.and_then(|m| m.get("videos")).and_then(Value::as_array).is_some_and(|v| !v.is_empty()) {
        facts.push("video".into());
    }
    Ok(LinkPreview {
        url: url.to_string(),
        kind: LinkKind::Post,
        site: "X".into(),
        title: author.clone(),
        description: s(t.get("text")).map(|d| truncate(&d, 300)),
        author,
        thumbnail,
        facts,
        theme_color: None,
        icon: None,
    })
}

/// Direct media file: HEAD for size / type. Never fails (falls back to the
/// URL-only preview).
/// The emote a 7TV link is about, named once its preview has loaded.
pub fn seventv_emote(url: &str) -> Option<crate::model::Emote> {
    let id = seventv_emote_id(&url::Url::parse(url).ok()?)?;
    let name = preview(url)?.title.clone()?;
    Some(crate::model::Emote {
        name: name.into(),
        provider: crate::model::EmoteProvider::SevenTv,
        scope: crate::model::EmoteScope::Channel,
        url: format!("https://cdn.7tv.app/emote/{id}/2x.webp"),
        preview_url: format!("https://cdn.7tv.app/emote/{id}/4x.webp"),
        width: 28.,
        height: 28.,
        zero_width: false,
        animated: false,
        owner: None,
        id,
    })
}

/// The emote id in a 7TV emote page link (`7tv.app/emotes/<id>`, old `/emote/<id>` too).
fn seventv_emote_id(u: &url::Url) -> Option<String> {
    let host = u.host_str()?.trim_start_matches("www.").trim_start_matches("old.");
    if host != "7tv.app" {
        return None;
    }
    let mut seg = u.path_segments()?;
    match seg.next()? {
        "emotes" | "emote" => {}
        _ => return None,
    }
    let id = seg.next()?;
    (id.len() >= 20 && id.chars().all(|c| c.is_ascii_alphanumeric())).then(|| id.to_string())
}

/// 7TV's site is drawn by script and has no page metadata, so the emote's name, owner and image come from the 7TV API.
async fn fetch_seventv_emote(url: &str, id: &str) -> anyhow::Result<LinkPreview> {
    let v: Value = crate::rt::http().get(format!("https://7tv.io/v3/emotes/{id}")).send().await?.error_for_status()?.json().await?;
    let name = v.get("name").and_then(Value::as_str).unwrap_or("").to_string();
    let owner = v.pointer("/owner/display_name").and_then(Value::as_str).map(str::to_string);
    let mut facts = Vec::new();
    if v.get("animated").and_then(Value::as_bool) == Some(true) {
        facts.push("Animated".to_string());
    }
    Ok(LinkPreview {
        url: url.to_string(),
        kind: LinkKind::Page,
        site: "7TV".into(),
        title: (!name.is_empty()).then_some(name),
        description: Some("7TV emote".into()),
        author: owner,
        thumbnail: Some(format!("https://cdn.7tv.app/emote/{id}/4x.webp")),
        facts,
        theme_color: Some(crate::model::rgba_u32(0x29B6F6FF)),
        icon: None,
    })
}

async fn fetch_clyp(url: &str, id: &str) -> anyhow::Result<LinkPreview> {
    let v = clyp_info(id).await?;
    let mut p = LinkPreview::basic(url);
    p.site = "Clyp".into();
    p.title = v.get("Title").and_then(Value::as_str).filter(|t| !t.is_empty()).map(str::to_string).or(p.title);
    if let Some(d) = v.get("Duration").and_then(Value::as_f64) {
        let s = d.round() as u64;
        p.facts.push(format!("{}:{:02}", s / 60, s % 60));
    }
    Ok(p)
}

/// SoundCloud track, playlist or profile as a card (title, artist, artwork) through its public oEmbed endpoint. Playing happens on SoundCloud.
async fn fetch_soundcloud(url: &str) -> anyhow::Result<LinkPreview> {
    let api = url::Url::parse_with_params("https://soundcloud.com/oembed", &[("url", url), ("format", "json")])?;
    let v: Value = crate::rt::http().get(api.as_str()).send().await?.error_for_status()?.json().await?;
    let full = v.get("title").and_then(Value::as_str).unwrap_or("").to_string();
    let author = v.get("author_name").and_then(Value::as_str).map(str::to_string);
    // oEmbed titles read "Track by Artist"; show the track alone with the artist as author.
    let title = match &author {
        Some(a) => full.strip_suffix(&format!(" by {a}")).unwrap_or(&full).to_string(),
        None => full,
    };
    Ok(LinkPreview {
        url: url.to_string(),
        kind: LinkKind::Audio,
        site: "SoundCloud".into(),
        title: (!title.is_empty()).then_some(title),
        description: None,
        author,
        thumbnail: v.get("thumbnail_url").and_then(Value::as_str).map(str::to_string),
        facts: Vec::new(),
        theme_color: Some(crate::model::rgba_u32(0xFF5500FF)),
        icon: None,
    })
}

async fn fetch_file(url: &str, kind: LinkKind) -> LinkPreview {
    let mut p = LinkPreview::basic(url);
    p.kind = kind;
    let media = media_url(url).await.unwrap_or_else(|_| url.to_string());
    // In the browser the site's Worker looks the file up: it answers with the
    // file's type and size but no body (see rt::page_url).
    #[cfg(target_family = "wasm")]
    let req = crate::rt::http().get(crate::rt::page_url(&media));
    #[cfg(not(target_family = "wasm"))]
    let req = {
        let mut req = crate::rt::http().head(&media).browser_ua();
        if media.contains("vocaroo.com/") {
            req = req.header(reqwest::header::REFERER, "https://vocaroo.com/");
        }
        req
    };
    let resp = req
        .send()
        .await;
    if let Ok(resp) = resp.and_then(|r| r.error_for_status()) {
        if let Some(len) = upstream_length(&resp) {
            p.facts.push(format_size(len));
        }
        if let Some(k) = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .and_then(kind_from_content_type)
        {
            p.kind = k;
        }
    }
    p.thumbnail = (p.kind == LinkKind::Image).then(|| url.to_string());
    p
}

const MAX_HTML: usize = 512 * 1024;

/// The size of the file behind `resp`, if the server said. Through the
/// browser build's proxy that's the `X-Upstream-Length` header.
fn upstream_length(resp: &reqwest::Response) -> Option<u64> {
    let header = if cfg!(target_family = "wasm") { "x-upstream-length" } else { "content-length" };
    resp.headers().get(header).and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok())
}

async fn fetch_page(url: &str) -> anyhow::Result<LinkPreview> {
    #[cfg_attr(target_family = "wasm", allow(unused_mut))]
    let mut resp = crate::rt::http()
        .get(crate::rt::page_url(url))
        .browser_ua()
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml;q=0.9,*/*;q=0.5")
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.8")
        .send()
        .await?
        .error_for_status()?;
    // Through the browser build's proxy, the page's address after redirects
    // comes in a header.
    let final_url = match resp.headers().get("x-final-url").and_then(|v| v.to_str().ok()) {
        Some(u) if cfg!(target_family = "wasm") => u.to_string(),
        _ => resp.url().to_string(),
    };
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let length = upstream_length(&resp);

    if !content_type.is_empty() && !content_type.contains("html") {
        let mut p = LinkPreview::basic(url);
        p.kind = kind_from_content_type(&content_type).unwrap_or(LinkKind::Page);
        p.title = p.title.or_else(|| file_name(url));
        if let Some(len) = length {
            p.facts.push(format_size(len));
        }
        p.thumbnail = (p.kind == LinkKind::Image).then(|| url.to_string());
        return Ok(p);
    }

    // Only the head of a page matters; desktop stops downloading there.
    #[cfg(not(target_family = "wasm"))]
    let body = {
        let mut body = Vec::new();
        while let Some(chunk) = resp.chunk().await? {
            body.extend_from_slice(&chunk);
            if body.len() >= MAX_HTML {
                body.truncate(MAX_HTML);
                break;
            }
        }
        body
    };
    #[cfg(target_family = "wasm")]
    let body = {
        let mut body = resp.bytes().await?.to_vec();
        body.truncate(MAX_HTML);
        body
    };
    let html = String::from_utf8_lossy(&body);
    let meta = extract_meta(&html);

    let base = url::Url::parse(&final_url).ok();
    let resolve = |s: String| -> String {
        match &base {
            Some(b) => b.join(&s).map(|u| u.to_string()).unwrap_or(s),
            None => s,
        }
    };
    let title = meta.og_title.or(meta.twitter_title).or(meta.title);
    let description = meta.og_description.or(meta.description).map(|d| truncate(&d, 300));
    if title.is_none() && description.is_none() {
        anyhow::bail!("no metadata");
    }
    Ok(LinkPreview {
        url: url.to_string(),
        kind: if meta.og_type.as_deref().is_some_and(|t| t.starts_with("video")) { LinkKind::Video } else { LinkKind::Page },
        site: meta.og_site_name.unwrap_or_else(|| site_label(&final_url)),
        title,
        description,
        author: meta.author,
        thumbnail: meta.og_image.or(meta.twitter_image).map(resolve),
        facts: Vec::new(),
        theme_color: meta.theme_color.as_deref().and_then(parse_hex_color),
        icon: meta.icon.map(resolve),
    })
}

// ---------------------------------------------------------------------------
// HTML meta extraction (no HTML parser dependency)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq)]
pub(crate) struct PageMeta {
    pub title: Option<String>,
    pub og_title: Option<String>,
    pub og_site_name: Option<String>,
    pub og_description: Option<String>,
    pub og_image: Option<String>,
    pub og_type: Option<String>,
    pub description: Option<String>,
    pub twitter_title: Option<String>,
    pub twitter_image: Option<String>,
    pub theme_color: Option<String>,
    pub author: Option<String>,
    /// Best `<link rel="icon">` address, as written in the page.
    pub icon: Option<String>,
}

/// Extract `<title>` and `<meta>` information from (possibly truncated) HTML.
pub(crate) fn extract_meta(html: &str) -> PageMeta {
    let lower = html.to_ascii_lowercase();
    let mut meta = PageMeta::default();

    // <title>…</title>, skipping any <title> inside inline <svg>.
    let mut from = 0;
    while let Some(i) = lower[from..].find("<title") {
        let start = from + i;
        let after = lower.as_bytes().get(start + 6).copied().unwrap_or(b'>');
        if !(after == b'>' || after.is_ascii_whitespace()) {
            from = start + 6;
            continue;
        }
        let in_svg = lower[..start].rfind("<svg").is_some_and(|s| !lower[s..start].contains("</svg"));
        let Some(gt) = lower[start..].find('>') else { break };
        let content_start = start + gt + 1;
        let Some(end) = lower[content_start..].find("</title") else { break };
        if !in_svg {
            let t = clean_text(&html[content_start..content_start + end]);
            if !t.is_empty() {
                meta.title = Some(t);
                break;
            }
        }
        from = content_start + end;
    }

    // Every <meta …> tag.
    let mut from = 0;
    while let Some(i) = lower[from..].find("<meta") {
        let start = from + i + 5;
        let Some(end) = find_tag_end(&html[start..]) else { break };
        let attrs = parse_attrs(&html[start..start + end]);
        from = start + end;
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        let key = get("property").or_else(|| get("name")).or_else(|| get("itemprop")).map(str::to_ascii_lowercase);
        let (Some(key), Some(content)) = (key, get("content")) else { continue };
        let content = clean_text(content);
        if content.is_empty() {
            continue;
        }
        let slot = match key.as_str() {
            "og:title" => &mut meta.og_title,
            "og:site_name" => &mut meta.og_site_name,
            "og:description" => &mut meta.og_description,
            "og:image" | "og:image:url" | "og:image:secure_url" => &mut meta.og_image,
            "og:type" => &mut meta.og_type,
            "description" => &mut meta.description,
            "twitter:title" => &mut meta.twitter_title,
            "twitter:image" | "twitter:image:src" => &mut meta.twitter_image,
            "theme-color" => &mut meta.theme_color,
            "author" | "article:author" => &mut meta.author,
            _ => continue,
        };
        if slot.is_none() {
            *slot = Some(content);
        }
    }

    // <link rel="icon" …>: a PNG or SVG icon beats an .ico, which beats the big apple-touch-icon.
    let mut best: Option<(u8, String)> = None;
    let mut from = 0;
    while let Some(i) = lower[from..].find("<link") {
        let start = from + i + 5;
        let Some(end) = find_tag_end(&html[start..]) else { break };
        let attrs = parse_attrs(&html[start..start + end]);
        from = start + end;
        let get = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.trim());
        let (Some(rel), Some(href)) = (get("rel"), get("href")) else { continue };
        let rel = rel.to_ascii_lowercase();
        if href.is_empty() || href.starts_with("data:") || !rel.split_whitespace().any(|r| r == "icon" || r == "apple-touch-icon") {
            continue;
        }
        let h = href.to_ascii_lowercase();
        let kind = get("type").unwrap_or("").to_ascii_lowercase();
        let rank = if rel.contains("apple") {
            1
        } else if kind.contains("png") || kind.contains("svg") || h.contains(".png") || h.contains(".svg") {
            3
        } else {
            2
        };
        if best.as_ref().is_none_or(|(r, _)| rank > *r) {
            best = Some((rank, href.to_string()));
        }
    }
    meta.icon = best.map(|(_, h)| h);
    meta
}

/// Index of the `>` closing a tag, respecting quoted attribute values.
fn find_tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            (None, '<') => return Some(i), // malformed; stop at the next tag
            _ => {}
        }
    }
    None
}

/// Parse `name="value" name='value' name=value flag` attributes.
fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'=' && b[i] != b'/' {
            i += 1;
        }
        if name_start == i {
            i += 1;
            continue;
        }
        let name = s[name_start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            let value = if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                let v = &s[vs..i];
                i += 1;
                v
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                &s[vs..i]
            };
            out.push((name, value.to_string()));
        } else {
            out.push((name, String::new()));
        }
    }
    out
}

/// Decode entities and collapse whitespace.
fn clean_text(s: &str) -> String {
    let decoded = decode_entities(s);
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let decoded = end.filter(|&e| rest.as_bytes()[e] == b';' && e <= 12).and_then(|e| {
            let ent = &rest[1..e];
            let c = match ent {
                "amp" => Some('&'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "nbsp" => Some(' '),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                "rsquo" => Some('’'),
                "lsquo" => Some('‘'),
                "rdquo" => Some('”'),
                "ldquo" => Some('“'),
                "middot" => Some('·'),
                "copy" => Some('©'),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                }
                _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
                _ => None,
            }?;
            Some((c, e + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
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

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let mut t: String = s.chars().take(max_chars).collect();
        t = t.trim_end().to_string();
        t.push('…');
        t
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// `PT1H2M3S` -> `1:02:03`, `PT12M34S` -> `12:34`, `PT45S` -> `0:45`.
/// Returns `None` for zero / unparseable durations (e.g. live streams' `P0D`).
pub(crate) fn format_iso8601_duration(s: &str) -> Option<String> {
    let s = s.strip_prefix('P')?;
    let (date, time) = s.split_once('T').unwrap_or((s, ""));
    let mut total: u64 = 0;
    let mut parse = |part: &str, units: &[(char, u64)]| -> Option<()> {
        let mut num = String::new();
        for c in part.chars() {
            if c.is_ascii_digit() || c == '.' {
                num.push(c);
            } else {
                let mult = units.iter().find(|(u, _)| *u == c)?.1;
                let n: f64 = num.parse().ok()?;
                total += (n * mult as f64) as u64;
                num.clear();
            }
        }
        num.is_empty().then_some(())
    };
    parse(date, &[('W', 604_800), ('D', 86_400)])?;
    parse(time, &[('H', 3600), ('M', 60), ('S', 1)])?;
    if total == 0 {
        return None;
    }
    let (h, m, sec) = (total / 3600, (total % 3600) / 60, total % 60);
    Some(if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m}:{sec:02}") })
}

/// 999 -> "999", 1234 -> "1.2K", 1_250_000 -> "1.3M".
pub(crate) fn compact_count(n: u64) -> String {
    fn fmt(v: f64, suffix: &str) -> String {
        if v >= 100.0 {
            format!("{v:.0}{suffix}")
        } else {
            let s = format!("{v:.1}");
            format!("{}{suffix}", s.trim_end_matches(".0"))
        }
    }
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => fmt(n as f64 / 1e3, "K"),
        1_000_000..=999_999_999 => fmt(n as f64 / 1e6, "M"),
        _ => fmt(n as f64 / 1e9, "B"),
    }
}

/// 2_400_000 -> "2.3 MB".
pub(crate) fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if u == 0 { format!("{bytes} B") } else if v >= 100.0 { format!("{v:.0} {}", UNITS[u]) } else { format!("{v:.1} {}", UNITS[u]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_extraction() {
        let html = r##"<!doctype html><HTML><head>
            <svg><title>icon</title></svg>
            <title>  Fallback &amp; Title </title>
            <meta property="og:title" content="Rust &quot;Book&quot; &#39;x&#39; &#x263A;">
            <meta content='Site' property='og:site_name' />
            <META NAME="description" CONTENT="A &lt;desc&gt;">
            <meta property=og:image content=/img/a.png>
            <meta name="theme-color" content="#ff8800">
            <meta property="og:description" content="Use > in quotes">
        </head><body></body></html>"##;
        let m = extract_meta(html);
        assert_eq!(m.title.as_deref(), Some("Fallback & Title"));
        assert_eq!(m.og_title.as_deref(), Some("Rust \"Book\" 'x' ☺"));
        assert_eq!(m.og_site_name.as_deref(), Some("Site"));
        assert_eq!(m.description.as_deref(), Some("A <desc>"));
        assert_eq!(m.og_image.as_deref(), Some("/img/a.png"));
        assert_eq!(m.theme_color.as_deref(), Some("#ff8800"));
        assert_eq!(m.og_description.as_deref(), Some("Use > in quotes"));
    }

    #[test]
    fn meta_extraction_truncated_html() {
        let m = extract_meta("<title>Hi</title><meta property=\"og:title\" content=\"cut");
        assert_eq!(m.title.as_deref(), Some("Hi"));
        assert_eq!(m.og_title, None);
    }

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &amp b &amp; c &unknown; &#65;&#x42;"), "a &amp b & c &unknown; AB");
    }

    #[test]
    fn iso8601() {
        assert_eq!(format_iso8601_duration("PT12M34S").as_deref(), Some("12:34"));
        assert_eq!(format_iso8601_duration("PT1H2M3S").as_deref(), Some("1:02:03"));
        assert_eq!(format_iso8601_duration("PT45S").as_deref(), Some("0:45"));
        assert_eq!(format_iso8601_duration("PT3H").as_deref(), Some("3:00:00"));
        assert_eq!(format_iso8601_duration("P1DT2H").as_deref(), Some("26:00:00"));
        assert_eq!(format_iso8601_duration("P0D"), None);
        assert_eq!(format_iso8601_duration("garbage"), None);
    }

    #[test]
    fn counts_and_sizes() {
        assert_eq!(compact_count(999), "999");
        assert_eq!(compact_count(1234), "1.2K");
        assert_eq!(compact_count(1_000), "1K");
        assert_eq!(compact_count(1_260_000), "1.3M");
        assert_eq!(compact_count(250_000), "250K");
        assert_eq!(format_size(512), "512 B");
        assert_eq!(format_size(2_400_000), "2.3 MB");
    }

    #[test]
    fn classification() {
        assert_eq!(classify("https://x.com/a/song.MP3?dl=1"), LinkKind::Audio);
        assert_eq!(classify("https://voca.ro/1kxyWzRgrkkH"), LinkKind::Audio);
        assert_eq!(classify("https://clyp.it/cywmbuxn"), LinkKind::Audio);
        assert_eq!(classify("https://soundcloud.com/forss/flickermood"), LinkKind::Page);
        assert_eq!(classify("https://vocaroo.com/upload"), LinkKind::Page);
        assert_eq!(classify("https://i.imgur.com/a.png#frag"), LinkKind::Image);
        assert_eq!(classify("https://cdn.x/clip.webm"), LinkKind::VideoFile);
        assert_eq!(classify("https://github.com/rust-lang/rust"), LinkKind::Page);

        let u = |s: &str| url::Url::parse(s).unwrap();
        assert_eq!(youtube_video_id(&u("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1")).as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(youtube_video_id(&u("https://youtu.be/dQw4w9WgXcQ?si=x")).as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(youtube_video_id(&u("https://m.youtube.com/shorts/abcdefghijk")).as_deref(), Some("abcdefghijk"));
        assert_eq!(youtube_video_id(&u("https://youtube.com/live/abcdefghijk")).as_deref(), Some("abcdefghijk"));
        assert_eq!(youtube_video_id(&u("https://youtube.com/@LofiGirl")), None);
        assert_eq!(tweet_id(&u("https://x.com/jack/status/20")), Some(("jack".into(), "20".into())));
        assert_eq!(tweet_id(&u("https://twitter.com/jack/status/20/photo/1")), Some(("jack".into(), "20".into())));
        assert_eq!(tweet_id(&u("https://x.com/jack")), None);
        assert!(is_twitch_video(&u("https://clips.twitch.tv/SomeSlug")));
        assert!(is_twitch_video(&u("https://www.twitch.tv/xqc/clip/SomeSlug")));
        assert!(is_twitch_video(&u("https://twitch.tv/videos/123")));
        assert!(!is_twitch_video(&u("https://twitch.tv/xqc")));

        let b = LinkPreview::basic("https://example.com/files/My%20Song.mp3");
        assert_eq!(b.kind, LinkKind::Audio);
        assert_eq!(b.title.as_deref(), Some("My Song.mp3"));
        assert_eq!(b.site, "example.com");
    }

    #[test]
    #[ignore]
    fn live_previews() {
        for url in [
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
            "https://x.com/jack/status/20",
            "https://github.com/rust-lang/rust",
            "https://soundcloud.com/forss/flickermood",
            "https://clyp.it/cywmbuxn",
"https://7tv.app/emotes/01KZ6X1AHFTN3TKGFDKYC754DS",
        ] {
            let p = crate::rt::runtime().block_on(fetch(url));
            println!("{url}: {p:#?}");
            assert!(p.is_ok());
        }
        let media = crate::rt::runtime().block_on(media_url("https://clyp.it/cywmbuxn")).unwrap();
        println!("clyp file: {}", &media[..60]);
        assert!(media.starts_with("https://audio.clyp.it/"));
    }

    #[test]
    fn picks_a_page_icon() {
        let m = extract_meta(
            r#"<link rel="apple-touch-icon" href="/apple.png"><link rel="shortcut icon" href="/favicon.ico"><link rel="icon" type="image/png" href="/icon-32.png"><title>x</title>"#,
        );
        assert_eq!(m.icon.as_deref(), Some("/icon-32.png"));
        let m = extract_meta(r#"<link rel="stylesheet" href="/a.css"><link rel="apple-touch-icon" href="/apple.png">"#);
        assert_eq!(m.icon.as_deref(), Some("/apple.png"));
        assert_eq!(default_icon("https://youtu.be/abc").as_deref(), Some("https://www.youtube.com/favicon.ico"));
    }
}
