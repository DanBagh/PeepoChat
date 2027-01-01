//! 7TV: global/channel emote sets, linked accounts, cosmetics, EventAPI.

use crate::cache::{self, From};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use serde_json::Value;

use crate::channel::ChannelState;
use crate::model::{Badge, ChannelKey, Emote, EmoteProvider, EmoteScope, Paint, PaintKind, PaintShadow, Platform, rgba_u32};
use serde_json::json;

const API: &str = "https://7tv.io/v3";

// ---------------------------------------------------------------------------
// Parsing helpers (lenient, `serde_json::Value` based)
// ---------------------------------------------------------------------------

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// `//cdn.7tv.app/emote/<id>` -> `https://cdn.7tv.app/emote/<id>`.
fn host_base(host: &Value) -> Option<String> {
    let url = str_of(host, "url")?;
    Some(if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_string()
    })
}

/// Names of the webp files in a 7TV `host.files` array.
fn webp_files(host: &Value) -> Vec<(&str, &Value)> {
    host.get("files")
        .and_then(Value::as_array)
        .map(|files| {
            files
                .iter()
                .filter_map(|f| {
                    let name = str_of(f, "name")?;
                    let is_webp = name.ends_with(".webp")
                        || str_of(f, "format").is_some_and(|fmt| fmt.eq_ignore_ascii_case("webp"));
                    is_webp.then_some((name, f))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Convert a 7TV colour (signed 32-bit RGBA) to `Rgba`.
fn seventv_color(v: &Value) -> Option<gpui_kit::Rgba> {
    let n = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    Some(rgba_u32(n as u32))
}

/// Parse an ActiveEmote (`{id, name, flags, data:{...}}`) into an [`Emote`].
/// Also accepts a bare emote object (no `data`).
pub(crate) fn parse_active_emote(active: &Value, scope: EmoteScope) -> Option<Emote> {
    let data = active.get("data").filter(|d| d.is_object()).unwrap_or(active);
    let id = str_of(active, "id").or_else(|| str_of(data, "id"))?.to_string();
    let name = str_of(active, "name").or_else(|| str_of(data, "name"))?.to_string();
    let original = str_of(data, "name").unwrap_or(&name).to_string();
    let host = data.get("host")?;
    let base = host_base(host)?;

    let active_flags = active.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let data_flags = data.get("flags").and_then(Value::as_u64).unwrap_or(0);
    let zero_width = active_flags & 1 != 0 || data_flags & 256 != 0;
    let animated = data.get("animated").and_then(Value::as_bool).unwrap_or(false);

    let files = webp_files(host);
    let (mut width, mut height) = (28.0f32, 28.0f32);
    if let Some((_, f)) = files.iter().find(|(n, _)| n.starts_with("1x")) {
        width = f.get("width").and_then(Value::as_f64).unwrap_or(28.0) as f32;
        height = f.get("height").and_then(Value::as_f64).unwrap_or(28.0) as f32;
    }
    let has = |n: &str| files.is_empty() || files.iter().any(|(f, _)| *f == n);
    let url = if has("2x.webp") { format!("{base}/2x.webp") } else { format!("{base}/1x.webp") };
    let preview_url = if has("4x.webp") {
        format!("{base}/4x.webp")
    } else if has("3x.webp") {
        format!("{base}/3x.webp")
    } else {
        url.clone()
    };

    let owner_name = data
        .get("owner")
        .and_then(|o| str_of(o, "display_name").or_else(|| str_of(o, "username")))
        .map(str::to_string);
    // Aliased emotes: keep the original name visible in the tooltip.
    let owner = if original != name {
        Some(match owner_name {
            Some(o) => format!("{o} (alias of {original})"),
            None => format!("alias of {original}"),
        })
    } else {
        owner_name
    };

    Some(Emote {
        id,
        name: name.into(),
        provider: EmoteProvider::SevenTv,
        scope,
        url,
        preview_url,
        width,
        height,
        zero_width,
        animated,
        owner,
    })
}

fn parse_emote_list(emotes: Option<&Value>, scope: EmoteScope) -> HashMap<String, Arc<Emote>> {
    emotes
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|e| parse_active_emote(e, scope))
                .map(|e| (e.name.to_string(), Arc::new(e)))
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a 7TV paint (`cosmetic.create` data or `/v3/cosmetics` entry).
pub(crate) fn parse_paint(data: &Value) -> Option<Paint> {
    let id = str_of(data, "id")?.to_string();
    let name = str_of(data, "name").unwrap_or("").to_string();
    let shadows_src = data;
    // Multi-layer paints carry their layers in `gradients`; if the top-level
    // gradient is empty, use the first layer.
    let top_empty = data.get("stops").and_then(Value::as_array).is_none_or(|s| s.is_empty())
        && str_of(data, "image_url").is_none_or(str::is_empty);
    let data = match data.get("gradients").and_then(Value::as_array).and_then(|g| g.first()) {
        Some(layer) if top_empty => layer,
        _ => data,
    };
    let repeat = data.get("repeat").and_then(Value::as_bool).unwrap_or(false);
    let function = str_of(data, "function").unwrap_or("LINEAR_GRADIENT");
    let kind = match function {
        "RADIAL_GRADIENT" => PaintKind::Radial { repeat },
        "URL" => PaintKind::Image { url: str_of(data, "image_url").unwrap_or("").to_string() },
        _ => PaintKind::Linear {
            angle: data.get("angle").and_then(Value::as_f64).unwrap_or(90.0) as f32,
            repeat,
        },
    };
    let mut stops: Vec<(f32, gpui_kit::Rgba)> = data
        .get("stops")
        .and_then(Value::as_array)
        .map(|s| {
            s.iter()
                .filter_map(|st| {
                    let at = st.get("at").and_then(Value::as_f64)? as f32;
                    let c = seventv_color(st.get("color")?)?;
                    Some((at.clamp(0.0, 1.0), c))
                })
                .collect()
        })
        .unwrap_or_default();
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    let color = shadows_src.get("color").and_then(seventv_color);
    let shadows = shadows_src
        .get("shadows")
        .and_then(Value::as_array)
        .map(|s| {
            s.iter()
                .filter_map(|sh| {
                    Some(PaintShadow {
                        x: sh.get("x_offset").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                        y: sh.get("y_offset").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                        radius: sh.get("radius").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                        color: seventv_color(sh.get("color")?)?,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(Paint { id, name: name.into(), kind, stops, color, shadows })
}

/// Parse a 7TV badge cosmetic.
pub(crate) fn parse_badge(data: &Value) -> Option<Badge> {
    let id = str_of(data, "id")?.to_string();
    let title = str_of(data, "tooltip").or_else(|| str_of(data, "name")).unwrap_or("7TV badge").to_string();
    let host = data.get("host")?;
    let base = host_base(host)?;
    let files = webp_files(host);
    let names: Vec<&str> = files.iter().map(|(n, _)| *n).collect();
    let url_name = ["2x.webp", "3x.webp", "1x.webp"]
        .into_iter()
        .find(|n| names.contains(n))
        .or_else(|| names.last().copied())
        .unwrap_or("2x.webp");
    let preview_name = ["4x.webp", "3x.webp", "2x.webp"]
        .into_iter()
        .find(|n| names.contains(n))
        .unwrap_or(url_name);
    Some(Badge {
        id,
        title: title.into(),
        url: format!("{base}/{url_name}"),
        preview_url: format!("{base}/{preview_name}"),
        provider: EmoteProvider::SevenTv,
    })
}

// ---------------------------------------------------------------------------
// REST
// ---------------------------------------------------------------------------

/// Tell 7TV you are active in a channel, as their extension and Chatterino7
/// do when you send a message (at most once a minute per channel). That is
/// what makes your paint and badge show for other 7TV users there.
pub fn send_presence(channel: ChannelKey) {
    use parking_lot::Mutex;
    use std::time::{Duration, Instant};
    static LAST: OnceLock<Mutex<HashMap<ChannelKey, Instant>>> = OnceLock::new();
    // Your 7TV user id per (platform, platform user id); None when you have no 7TV account.
    static IDS: OnceLock<Mutex<HashMap<(Platform, String), Option<String>>>> = OnceLock::new();
    {
        let mut last = LAST.get_or_init(Default::default).lock();
        if last.get(&channel).is_some_and(|t| t.elapsed() < Duration::from_secs(60)) {
            return;
        }
        last.insert(channel.clone(), Instant::now());
    }
    let Some(me) = crate::config::account(channel.platform) else { return };
    crate::rt::spawn(async move {
        let key = (channel.platform, me.user_id.clone());
        let cached = IDS.get_or_init(Default::default).lock().get(&key).cloned();
        let id = match cached {
            Some(id) => id,
            None => {
                let id = match fetch_user(channel.platform, &me.user_id, From::Network).await {
                    Ok(user) => user.and_then(|u| u.get("user").and_then(|u| str_of(u, "id")).map(str::to_string)),
                    Err(err) => {
                        log::debug!("7tv presence: user lookup failed: {err:#}");
                        return;
                    }
                };
                IDS.get_or_init(Default::default).lock().insert(key, id.clone());
                id
            }
        };
        let Some(id) = id else { return };
        let body = json!({ "kind": 1, "data": { "id": channel.id, "platform": channel.platform.seventv_key() } });
        match crate::rt::http().post(format!("{API}/users/{id}/presences")).json(&body).send().await {
            Ok(r) if r.status().is_success() => log::debug!("7tv presence sent for {:?}", channel),
            Ok(r) => log::debug!("7tv presence: {}", r.status()),
            Err(err) => log::debug!("7tv presence: {err:#}"),
        }
    });
}

/// GET a 7TV user by platform id. `Ok(None)` when they have no 7TV account.
async fn fetch_user(platform: Platform, id: &str, from: From) -> anyhow::Result<Option<Value>> {
    let url = format!("{API}/users/{}/{}", platform.seventv_slug(), id);
    cache::json(&url, from).await
}

/// Fetch an emote set's emotes by id.
pub(crate) async fn fetch_emote_set(set_id: &str, scope: EmoteScope) -> anyhow::Result<HashMap<String, Arc<Emote>>> {
    let v: Value = crate::rt::get_json(&format!("{API}/emote-sets/{set_id}")).await?;
    Ok(parse_emote_list(v.get("emotes"), scope))
}

/// Load the 7TV global emote set into `emotes::global().seventv`.
pub async fn load_global(from: From) -> anyhow::Result<()> {
    let v = cache::json(&format!("{API}/emote-sets/global"), from).await?.unwrap_or_default();
    let emotes = parse_emote_list(v.get("emotes"), EmoteScope::Global);
    log::info!("7tv: loaded {} global emotes", emotes.len());
    crate::emotes::global().write().seventv = emotes;
    Ok(())
}

/// Load the channel's active 7TV emote set (works for Twitch, Kick and
/// YouTube channel ids) into `channel.emotes` (seventv, seventv_set_id,
/// seventv_user_id).
pub async fn load_channel(channel: Arc<ChannelState>, from: From) -> anyhow::Result<()> {
    let Some(user) = fetch_user(channel.key.platform, &channel.key.id, from).await? else {
        let mut e = channel.emotes.write();
        e.seventv.clear();
        e.seventv_set_id = None;
        e.seventv_user_id = None;
        return Ok(());
    };
    let set = user.get("emote_set").filter(|s| s.is_object());
    let emotes = parse_emote_list(set.and_then(|s| s.get("emotes")), EmoteScope::Channel);
    let set_id = set
        .and_then(|s| str_of(s, "id"))
        .or_else(|| str_of(&user, "emote_set_id"))
        .map(str::to_string);
    let user_id = user.get("user").and_then(|u| str_of(u, "id")).map(str::to_string);

    // The channel owner's own paint / badge are in `user.style`.
    if let Some(style) = user.get("user").and_then(|u| u.get("style")) {
        let mut cos = crate::emotes::cosmetics().write();
        let k = (channel.key.platform, channel.key.id.clone());
        if let Some(p) = str_of(style, "paint_id") {
            cos.user_paint.entry(k.clone()).or_insert_with(|| p.to_string());
        }
        if let Some(b) = str_of(style, "badge_id") {
            cos.user_badge.entry(k).or_insert_with(|| b.to_string());
        }
    }

    log::info!("7tv: loaded {} emotes for {:?}", emotes.len(), channel.key);
    let mut e = channel.emotes.write();
    e.seventv = emotes;
    e.seventv_set_id = set_id;
    e.seventv_user_id = user_id;
    Ok(())
}

/// A platform account linked to the same 7TV user.
#[derive(Clone, Debug)]
pub struct LinkedAccount {
    pub platform: Platform,
    pub id: String,
    pub username: String,
    pub display_name: String,
}

/// Accounts on other platforms linked to the same 7TV profile as
/// `(platform, id)`. Includes the queried account itself.
pub async fn linked_accounts(platform: Platform, id: &str) -> anyhow::Result<Vec<LinkedAccount>> {
    let Some(user) = fetch_user(platform, id, From::Network).await? else {
        return Ok(Vec::new());
    };
    Ok(parse_connections(user.get("user").and_then(|u| u.get("connections"))))
}

fn parse_connections(v: Option<&Value>) -> Vec<LinkedAccount> {
    v.and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|c| {
                    let platform = Platform::from_seventv_key(str_of(c, "platform")?)?;
                    let id = str_of(c, "id")?.to_string();
                    let username = str_of(c, "username").unwrap_or("").to_string();
                    let display_name = str_of(c, "display_name").unwrap_or(&username).to_string();
                    Some(LinkedAccount { platform, id, username, display_name })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub mod events {
    //! 7TV EventAPI (`wss://events.7tv.io/v3`): live emote-set updates,
    //! paints, badges and personal emotes.
    //!
    //! One shared websocket for the whole app, owned by a single tokio task.
    //! Subscriptions are refcounted by `(type, condition)` so two channels
    //! sharing an emote set (e.g. a streamer's Twitch and Kick channels) never
    //! subscribe twice (7TV closes the socket with 4009 when that happens).

    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::sync::{Arc, OnceLock, Weak};
    use std::time::Duration;

    use futures::{SinkExt, StreamExt};
    use parking_lot::Mutex;
    use serde_json::{Value, json};
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;

    use super::{parse_active_emote, parse_badge, parse_paint, str_of};
    use crate::channel::ChannelState;
    use crate::model::{ChannelKey, ChatEvent, ChatMessage, EmoteScope, Platform};

    const URL: &str = "wss://events.7tv.io/v3";

    /// A subscription: event type + condition map.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub(crate) struct Sub {
        pub kind: &'static str,
        pub condition: BTreeMap<&'static str, String>,
    }

    impl Sub {
        fn object(kind: &'static str, id: &str) -> Self {
            Self { kind, condition: BTreeMap::from([("object_id", id.to_string())]) }
        }

        fn channel_ctx(kind: &'static str, key: &ChannelKey) -> Self {
            Self {
                kind,
                condition: BTreeMap::from([
                    ("ctx", "channel".to_string()),
                    ("platform", key.platform.seventv_key().to_string()),
                    ("id", key.id.clone()),
                ]),
            }
        }

        fn payload(&self, op: u8) -> String {
            json!({ "op": op, "d": { "type": self.kind, "condition": self.condition } }).to_string()
        }
    }

    enum Cmd {
        Subscribe(Sub),
        Unsubscribe(Sub),
    }

    struct Entry {
        channel: Weak<ChannelState>,
        txs: Vec<futures::channel::mpsc::UnboundedSender<ChatEvent>>,
        subs: Vec<Sub>,
    }

    #[derive(Default)]
    struct State {
        channels: HashMap<ChannelKey, Entry>,
        refs: HashMap<Sub, usize>,
        /// Personal emote sets being fetched (dedupe).
        fetching_sets: HashSet<String>,
    }

    struct Manager {
        state: Mutex<State>,
        cmd_tx: mpsc::UnboundedSender<Cmd>,
    }

    static MANAGER: OnceLock<Manager> = OnceLock::new();

    fn manager() -> &'static Manager {
        MANAGER.get_or_init(|| {
            let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
            crate::rt::spawn(run(cmd_rx));
            Manager { state: Mutex::new(State::default()), cmd_tx }
        })
    }

    impl State {
        fn acquire(&mut self, sub: Sub, cmd: &mpsc::UnboundedSender<Cmd>) {
            let n = self.refs.entry(sub.clone()).or_insert(0);
            *n += 1;
            if *n == 1 {
                let _ = cmd.send(Cmd::Subscribe(sub));
            }
        }

        fn release(&mut self, sub: &Sub, cmd: &mpsc::UnboundedSender<Cmd>) {
            if let Some(n) = self.refs.get_mut(sub) {
                *n -= 1;
                if *n == 0 {
                    self.refs.remove(sub);
                    let _ = cmd.send(Cmd::Unsubscribe(sub.clone()));
                }
            }
        }
    }

    fn desired_subs(channel: &ChannelState) -> Vec<Sub> {
        let mut subs = Vec::new();
        if crate::config::config().read().settings.seventv_live_updates {
            let e = channel.emotes.read();
            if let Some(set) = &e.seventv_set_id {
                subs.push(Sub::object("emote_set.update", set));
            }
            if let Some(user) = &e.seventv_user_id {
                subs.push(Sub::object("user.update", user));
            }
        }
        for kind in ["cosmetic.create", "entitlement.create", "entitlement.delete"] {
            subs.push(Sub::channel_ctx(kind, &channel.key));
        }
        subs
    }

    /// Recompute a channel's subscriptions (after its emote set changed).
    fn refresh_subs(key: &ChannelKey) {
        let m = manager();
        let mut st = m.state.lock();
        let Some(channel) = st.channels.get(key).and_then(|e| e.channel.upgrade()) else {
            return;
        };
        let want = desired_subs(&channel);
        let have = std::mem::take(&mut st.channels.get_mut(key).unwrap().subs);
        for s in want.iter().filter(|s| !have.contains(s)) {
            st.acquire(s.clone(), &m.cmd_tx);
        }
        for s in have.iter().filter(|s| !want.contains(s)) {
            st.release(s, &m.cmd_tx);
        }
        st.channels.get_mut(key).unwrap().subs = want;
    }

    /// Subscribe to live updates for a channel. Emote changes are applied to
    /// `channel.emotes` and announced with a `ChatEvent::Message` system message
    /// on `tx`; cosmetics go into `emotes::cosmetics()`.
    ///
    /// Calling this again for the same channel (another room) adds `tx` as an
    /// additional receiver and refreshes the subscriptions.
    pub fn subscribe_channel(channel: Arc<ChannelState>, tx: futures::channel::mpsc::UnboundedSender<ChatEvent>) {
        let m = manager();
        let key = channel.key.clone();
        {
            let mut st = m.state.lock();
            let entry = st.channels.entry(key.clone()).or_insert_with(|| Entry {
                channel: Arc::downgrade(&channel),
                txs: Vec::new(),
                subs: Vec::new(),
            });
            entry.channel = Arc::downgrade(&channel);
            entry.txs.retain(|t| !t.is_closed());
            if !entry.txs.iter().any(|t| t.same_receiver(&tx)) {
                entry.txs.push(tx);
            }
        }
        refresh_subs(&key);
    }

    /// Stop updates for a channel (when it is removed from every room).
    pub fn unsubscribe_channel(key: &ChannelKey) {
        let Some(m) = MANAGER.get() else { return };
        let mut st = m.state.lock();
        if let Some(entry) = st.channels.remove(key) {
            for s in &entry.subs {
                st.release(s, &m.cmd_tx);
            }
        }
    }

    // -----------------------------------------------------------------------
    // Connection task
    // -----------------------------------------------------------------------

    async fn run(mut cmd_rx: mpsc::UnboundedReceiver<Cmd>) {
        let mut backoff = Duration::from_secs(1);
        loop {
            // Nothing to listen to: wait for the first subscription.
            if manager().state.lock().refs.is_empty() {
                match cmd_rx.recv().await {
                    Some(_) => continue,
                    None => return,
                }
            }
            let started = std::time::Instant::now();
            match connection(&mut cmd_rx).await {
                Ok(()) => log::info!("7tv eventapi: connection closed"),
                Err(err) => log::warn!("7tv eventapi: {err:#}"),
            }
            if started.elapsed() > Duration::from_secs(60) {
                backoff = Duration::from_secs(1);
            }
            tokio::time::sleep(backoff + Duration::from_millis(rand::random::<u64>() % 1000)).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }

    async fn connection(cmd_rx: &mut mpsc::UnboundedReceiver<Cmd>) -> anyhow::Result<()> {
        let (ws, _) = tokio_tungstenite::connect_async(URL).await?;
        let (mut sink, mut stream) = ws.split();
        log::info!("7tv eventapi: connected");

        // Subscriptions actually sent on this socket.
        let mut sent: HashSet<Sub> = HashSet::new();
        // Commands queued before the snapshot are covered by it.
        while cmd_rx.try_recv().is_ok() {}
        let snapshot: Vec<Sub> = manager().state.lock().refs.keys().cloned().collect();
        for sub in snapshot {
            sink.send(Message::text(sub.payload(35))).await?;
            sent.insert(sub);
        }

        let mut heartbeat = Duration::from_secs(45);
        let mut deadline = tokio::time::Instant::now() + heartbeat * 3;
        loop {
            tokio::select! {
                cmd = cmd_rx.recv() => {
                    match cmd {
                        None => return Ok(()),
                        Some(Cmd::Subscribe(s)) => {
                            if sent.insert(s.clone()) {
                                sink.send(Message::text(s.payload(35))).await?;
                            }
                        }
                        Some(Cmd::Unsubscribe(s)) => {
                            if sent.remove(&s) {
                                sink.send(Message::text(s.payload(36))).await?;
                            }
                        }
                    }
                    if sent.is_empty() {
                        // Nobody is listening any more; drop the socket.
                        let _ = sink.close().await;
                        return Ok(());
                    }
                }
                msg = stream.next() => {
                    let Some(msg) = msg else { return Ok(()) };
                    let text = match msg? {
                        Message::Text(t) => t.to_string(),
                        Message::Ping(p) => { sink.send(Message::Pong(p)).await?; continue; }
                        Message::Close(frame) => anyhow::bail!("closed by server: {frame:?}"),
                        _ => continue,
                    };
                    deadline = tokio::time::Instant::now() + heartbeat * 3;
                    let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
                    let d = v.get("d").cloned().unwrap_or(Value::Null);
                    match v.get("op").and_then(Value::as_u64).unwrap_or(u64::MAX) {
                        1 => {
                            if let Some(ms) = d.get("heartbeat_interval").and_then(Value::as_u64) {
                                heartbeat = Duration::from_millis(ms.max(1000));
                                deadline = tokio::time::Instant::now() + heartbeat * 3;
                            }
                            log::debug!("7tv eventapi hello: {d}");
                        }
                        0 => handle_dispatch(&d),
                        2 => {}
                        4 => anyhow::bail!("server requested reconnect"),
                        5 => log::debug!("7tv eventapi ack: {d}"),
                        6 => log::warn!("7tv eventapi error: {d}"),
                        7 => anyhow::bail!("end of stream: {d}"),
                        _ => {}
                    }
                }
                _ = tokio::time::sleep_until(deadline) => {
                    anyhow::bail!("heartbeat timeout");
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Dispatch handling
    // -----------------------------------------------------------------------

    fn handle_dispatch(d: &Value) {
        let kind = str_of(d, "type").unwrap_or("");
        let body = d.get("body").cloned().unwrap_or(Value::Null);
        log::trace!("7tv dispatch {kind}: {body}");
        match kind {
            "emote_set.create" => on_emote_set_create(&body),
            "emote_set.update" => on_emote_set_update(&body),
            "user.update" => on_user_update(&body),
            "cosmetic.create" => on_cosmetic_create(&body),
            "entitlement.create" => on_entitlement(&body, true),
            "entitlement.delete" => on_entitlement(&body, false),
            _ => {}
        }
    }

    type Receivers = Vec<(Arc<ChannelState>, Vec<futures::channel::mpsc::UnboundedSender<ChatEvent>>)>;

    fn live_channels(filter: impl Fn(&ChannelState) -> bool) -> Receivers {
        let st = manager().state.lock();
        st.channels
            .values()
            .filter_map(|e| {
                let ch = e.channel.upgrade()?;
                filter(&ch).then(|| (ch, e.txs.clone()))
            })
            .collect()
    }

    fn announce(channel: &ChannelState, txs: &[futures::channel::mpsc::UnboundedSender<ChatEvent>], text: &str) {
        for tx in txs {
            let msg = ChatMessage::system(channel.key.clone(), text.to_string());
            let _ = tx.unbounded_send(ChatEvent::Message(Arc::new(msg)));
        }
    }

    /// Emote changes in an emote_set.update body: (added, removed, renamed).
    pub(crate) struct SetChanges {
        pub added: Vec<Value>,
        pub removed: Vec<Value>,
        pub updated: Vec<(Value, Value)>,
    }

    pub(crate) fn set_changes(body: &Value) -> SetChanges {
        let list = |k: &str| -> Vec<&Value> {
            body.get(k)
                .and_then(Value::as_array)
                .map(|a| a.iter().filter(|c| str_of(c, "key") == Some("emotes")).collect())
                .unwrap_or_default()
        };
        SetChanges {
            added: list("pushed").into_iter().filter_map(|c| c.get("value").filter(|v| !v.is_null()).cloned()).collect(),
            removed: list("pulled")
                .into_iter()
                .filter_map(|c| c.get("old_value").filter(|v| !v.is_null()).cloned())
                .collect(),
            updated: list("updated")
                .into_iter()
                .filter_map(|c| Some((c.get("old_value")?.clone(), c.get("value")?.clone())))
                .collect(),
        }
    }

    /// Personal emote sets arrive as `emote_set.create` (empty) followed by
    /// `emote_set.update` pushing their emotes, then `entitlement.create`.
    fn on_emote_set_create(body: &Value) {
        let Some(id) = body.get("object").and_then(|o| str_of(o, "id")).or_else(|| str_of(body, "id")) else {
            return;
        };
        crate::emotes::cosmetics().write().personal_sets.entry(id.to_string()).or_default();
    }

    fn on_emote_set_update(body: &Value) {
        let Some(set_id) = str_of(body, "id") else { return };
        let actor = body
            .get("actor")
            .and_then(|a| str_of(a, "display_name").or_else(|| str_of(a, "username")))
            .unwrap_or("Someone")
            .to_string();
        let changes = set_changes(body);

        // Personal sets.
        {
            let mut cos = crate::emotes::cosmetics().write();
            if let Some(set) = cos.personal_sets.get_mut(set_id) {
                apply_changes(set, &changes, EmoteScope::Personal);
            }
        }

        for (channel, txs) in live_channels(|c| c.emotes.read().seventv_set_id.as_deref() == Some(set_id)) {
            let mut lines = Vec::new();
            {
                let mut e = channel.emotes.write();
                lines.extend(apply_changes(&mut e.seventv, &changes, EmoteScope::Channel));
            }
            for line in lines {
                announce(&channel, &txs, &format!("7TV: {actor} {line}"));
            }
        }
        crate::rt::request_redraw();
    }

    /// Apply changes to an emote map; returns human-readable descriptions.
    fn apply_changes(
        set: &mut HashMap<String, Arc<crate::model::Emote>>,
        changes: &SetChanges,
        scope: EmoteScope,
    ) -> Vec<String> {
        let mut lines = Vec::new();
        let name_of = |v: &Value| str_of(v, "name").map(str::to_string);
        for old in &changes.removed {
            if let Some(name) = name_of(old) {
                set.remove(&name);
                lines.push(format!("removed {name}"));
            }
        }
        for (old, new) in &changes.updated {
            let old_name = name_of(old);
            if let Some(n) = &old_name {
                set.remove(n);
            }
            if let Some(e) = parse_active_emote(new, scope) {
                let new_name = e.name.to_string();
                match old_name {
                    Some(o) if o != new_name => lines.push(format!("renamed {o} to {new_name}")),
                    _ => lines.push(format!("updated {new_name}")),
                }
                set.insert(new_name, Arc::new(e));
            }
        }
        for new in &changes.added {
            if let Some(e) = parse_active_emote(new, scope) {
                lines.push(format!("added {}", e.name));
                set.insert(e.name.to_string(), Arc::new(e));
            }
        }
        lines
    }

    fn on_user_update(body: &Value) {
        let Some(user_id) = str_of(body, "id").map(str::to_string) else { return };
        for (channel, txs) in live_channels(|c| c.emotes.read().seventv_user_id.as_deref() == Some(&user_id)) {
            crate::rt::spawn(async move {
                let before = channel.emotes.read().seventv_set_id.clone();
                if let Err(err) = super::load_channel(channel.clone(), crate::cache::From::Network).await {
                    log::warn!("7tv: reload after user.update failed: {err:#}");
                    return;
                }
                let after = channel.emotes.read().seventv_set_id.clone();
                if before != after {
                    let n = channel.emotes.read().seventv.len();
                    announce(&channel, &txs, &format!("7TV: active emote set changed ({n} emotes)"));
                    refresh_subs(&channel.key);
                }
                crate::rt::request_redraw();
            });
        }
    }

    fn on_cosmetic_create(body: &Value) {
        let Some(obj) = body.get("object") else { return };
        let data = obj.get("data").unwrap_or(obj);
        let kind = str_of(obj, "kind").unwrap_or("");
        let mut cos = crate::emotes::cosmetics().write();
        match kind {
            "PAINT" => {
                if let Some(p) = parse_paint(data) {
                    cos.paints.insert(p.id.clone(), Arc::new(p));
                }
            }
            "BADGE" => {
                if let Some(b) = parse_badge(data) {
                    cos.badges.insert(b.id.clone(), Arc::new(b));
                }
            }
            _ => return,
        }
        drop(cos);
        crate::rt::request_redraw();
    }

    /// `(platform, platform user id)` for every connection of an entitlement's user.
    pub(crate) fn entitlement_users(obj: &Value) -> Vec<(Platform, String)> {
        obj.get("user")
            .and_then(|u| u.get("connections"))
            .and_then(Value::as_array)
            .map(|cs| {
                cs.iter()
                    .filter_map(|c| {
                        Some((Platform::from_seventv_key(str_of(c, "platform")?)?, str_of(c, "id")?.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn on_entitlement(body: &Value, create: bool) {
        let Some(obj) = body.get("object") else { return };
        let kind = str_of(obj, "kind").unwrap_or("");
        let Some(ref_id) = str_of(obj, "ref_id").map(str::to_string) else { return };
        let users = entitlement_users(obj);
        if users.is_empty() {
            return;
        }
        let mut fetch_set = false;
        {
            let mut cos = crate::emotes::cosmetics().write();
            for user in users {
                match (kind, create) {
                    ("PAINT", true) => {
                        cos.user_paint.insert(user, ref_id.clone());
                    }
                    ("PAINT", false) => {
                        if cos.user_paint.get(&user) == Some(&ref_id) {
                            cos.user_paint.remove(&user);
                        }
                    }
                    ("BADGE", true) => {
                        cos.user_badge.insert(user, ref_id.clone());
                    }
                    ("BADGE", false) => {
                        if cos.user_badge.get(&user) == Some(&ref_id) {
                            cos.user_badge.remove(&user);
                        }
                    }
                    ("EMOTE_SET", true) => {
                        let sets = cos.user_sets.entry(user).or_default();
                        if !sets.contains(&ref_id) {
                            sets.push(ref_id.clone());
                        }
                        fetch_set = true;
                    }
                    ("EMOTE_SET", false) => {
                        if let Some(sets) = cos.user_sets.get_mut(&user) {
                            sets.retain(|s| s != &ref_id);
                            if sets.is_empty() {
                                cos.user_sets.remove(&user);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if fetch_set && cos.personal_sets.contains_key(&ref_id) {
                fetch_set = false;
            }
        }
        if fetch_set {
            fetch_personal_set(ref_id);
        }
        crate::rt::request_redraw();
    }

    fn fetch_personal_set(set_id: String) {
        if !manager().state.lock().fetching_sets.insert(set_id.clone()) {
            return;
        }
        crate::rt::spawn(async move {
            match super::fetch_emote_set(&set_id, EmoteScope::Personal).await {
                Ok(set) => {
                    // Merge: the EventAPI may have pushed emotes meanwhile.
                    let mut cos = crate::emotes::cosmetics().write();
                    let entry = cos.personal_sets.entry(set_id.clone()).or_default();
                    for (k, v) in set {
                        entry.entry(k).or_insert(v);
                    }
                    drop(cos);
                    crate::rt::request_redraw();
                }
                Err(err) => log::warn!("7tv: personal set {set_id}: {err:#}"),
            }
            manager().state.lock().fetching_sets.remove(&set_id);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_active_emote_with_alias_and_zero_width() {
        let v = json!({
            "id": "abc", "name": "Alias", "flags": 0,
            "data": {
                "id": "abc", "name": "Original", "flags": 256, "animated": true,
                "owner": {"display_name": "Owner"},
                "host": {"url": "//cdn.7tv.app/emote/abc", "files": [
                    {"name": "1x.webp", "width": 32, "height": 30, "format": "WEBP"},
                    {"name": "2x.webp", "width": 64, "height": 60, "format": "WEBP"},
                    {"name": "4x.webp", "width": 128, "height": 120, "format": "WEBP"},
                    {"name": "1x.avif", "width": 32, "height": 30, "format": "AVIF"}
                ]}
            }
        });
        let e = parse_active_emote(&v, EmoteScope::Channel).unwrap();
        assert_eq!(e.name.as_ref(), "Alias");
        assert!(e.zero_width && e.animated);
        assert_eq!(e.url, "https://cdn.7tv.app/emote/abc/2x.webp");
        assert_eq!(e.preview_url, "https://cdn.7tv.app/emote/abc/4x.webp");
        assert_eq!((e.width, e.height), (32.0, 30.0));
        assert_eq!(e.owner.as_deref(), Some("Owner (alias of Original)"));
    }

    #[test]
    fn parses_paint_and_badge() {
        let p = parse_paint(&json!({
            "id": "p1", "name": "Sunset", "function": "LINEAR_GRADIENT", "angle": 45, "repeat": false,
            "stops": [{"at": 1.0, "color": -16776961}, {"at": 0.0, "color": 255}],
            "color": null,
            "shadows": [{"x_offset": 0, "y_offset": 0, "radius": 4, "color": -1}]
        }))
        .unwrap();
        assert_eq!(p.stops.len(), 2);
        assert_eq!(p.stops[0].0, 0.0);
        // -16776961 == 0xFF0000FF (opaque red).
        assert_eq!(p.stops[1].1, rgba_u32(0xFF0000FF));
        assert_eq!(p.shadows.len(), 1);
        assert!(matches!(p.kind, PaintKind::Linear { .. }));

        let b = parse_badge(&json!({
            "id": "b1", "tooltip": "7TV Subscriber",
            "host": {"url": "//cdn.7tv.app/badge/b1", "files": [
                {"name": "1x.webp"}, {"name": "2x.webp"}, {"name": "3x.webp"}
            ]}
        }))
        .unwrap();
        assert_eq!(b.url, "https://cdn.7tv.app/badge/b1/2x.webp");
        assert_eq!(b.preview_url, "https://cdn.7tv.app/badge/b1/3x.webp");
        assert_eq!(b.title.as_ref(), "7TV Subscriber");
    }

    #[test]
    fn paint_layer_fallback_and_url_paint() {
        let p = parse_paint(&json!({
            "id": "p2", "name": "Layered", "function": "LINEAR_GRADIENT", "stops": [], "image_url": "",
            "gradients": [{"function": "RADIAL_GRADIENT", "repeat": true, "stops": [{"at": 0.5, "color": -1}]}],
            "shadows": [{"x_offset": 1.0, "y_offset": 1.0, "radius": 0.0, "color": 587221759}]
        }))
        .unwrap();
        assert!(matches!(p.kind, PaintKind::Radial { repeat: true }));
        assert_eq!(p.stops.len(), 1);
        assert_eq!(p.shadows.len(), 1);

        let p = parse_paint(&json!({
            "id": "p3", "name": "Miami Ocean", "color": null, "gradients": [], "function": "URL",
            "image_url": "https://cdn.7tv.app/paint/x/layer/y/1x.webp", "stops": [], "shadows": []
        }))
        .unwrap();
        assert!(matches!(p.kind, PaintKind::Image { ref url } if url.ends_with("1x.webp")));
    }

    #[test]
    fn parses_connections_skipping_unknown() {
        let accounts = parse_connections(Some(&json!([
            {"platform": "TWITCH", "id": "71092938", "username": "xqc", "display_name": "xQc"},
            {"platform": "DISCORD", "id": "1", "username": "x", "display_name": "x"},
            {"platform": "KICK", "id": "676", "username": "xqc", "display_name": "xQc"}
        ])));
        assert_eq!(accounts.len(), 2);
        assert_eq!(accounts[1].platform, Platform::Kick);
        assert_eq!(accounts[1].id, "676");
    }

    #[test]
    fn emote_set_changes() {
        let body = json!({
            "id": "set",
            "pushed": [{"key": "emotes", "index": 0, "value": {"id": "a", "name": "A", "data": {"host": {"url": "//x/a", "files": []}}}}],
            "pulled": [{"key": "emotes", "index": 1, "old_value": {"id": "b", "name": "B"}}],
            "updated": [{"key": "emotes", "old_value": {"id": "c", "name": "C"}, "value": {"id": "c", "name": "D", "data": {"host": {"url": "//x/c", "files": []}}}}]
        });
        let c = events::set_changes(&body);
        assert_eq!((c.added.len(), c.removed.len(), c.updated.len()), (1, 1, 1));
    }

    #[test]
    #[ignore]
    fn rest_live() {
        use crate::model::ChannelInfo;
        crate::rt::runtime().block_on(async {
            crate::emotes::load_globals().await;
            {
                let g = crate::emotes::global().read();
                println!("globals: 7tv {} bttv {} ffz {} badges {}", g.seventv.len(), g.bttv.len(), g.ffz.len(), g.twitch_badges.len());
                assert!(!g.seventv.is_empty() && !g.bttv.is_empty() && !g.ffz.is_empty() && !g.twitch_badges.is_empty());
            }
            for (platform, id, login) in [(Platform::Twitch, "71092938", "xqc"), (Platform::Kick, "676", "xqc")] {
                let ch = ChannelState::new(ChannelInfo {
                    platform, id: id.into(), login: login.into(), display_name: login.into(), avatar_url: None,
                    kick_chatroom_id: None, kick_channel_id: None, live: None, last_title: None,
                });
                load_channel(ch.clone(), crate::cache::From::Network).await.unwrap();
                if platform == Platform::Twitch {
                    crate::emotes::bttv::load_channel(ch.clone(), crate::cache::From::Network).await.unwrap();
                    crate::emotes::ffz::load_channel(ch.clone(), crate::cache::From::Network).await.unwrap();
                    crate::emotes::twitch::load_channel_badges(ch.clone(), crate::cache::From::Network).await.unwrap();
                }
                let e = ch.emotes.read();
                println!("{platform:?} {id}: 7tv {} set {:?} user {:?} bttv {} ffz {} badges {}",
                    e.seventv.len(), e.seventv_set_id, e.seventv_user_id, e.bttv.len(), e.ffz.len(), ch.badges.read().len());
                assert!(e.seventv_set_id.is_some());
            }
            let linked = linked_accounts(Platform::Twitch, "71092938").await.unwrap();
            println!("{linked:?}");
            assert!(linked.iter().any(|a| a.platform == Platform::Kick && a.id == "676"));
            assert!(linked_accounts(Platform::Twitch, "1").await.unwrap().is_empty());
        });
    }

    /// Runs the real subscription manager against xQc's Twitch channel.
    #[test]
    #[ignore]
    fn manager_live() {
        use crate::model::ChannelInfo;
        let _ = env_logger::builder().is_test(true).filter_level(log::LevelFilter::Debug).try_init();
        crate::rt::runtime().block_on(async {
            let ch = ChannelState::new(ChannelInfo {
                platform: Platform::Twitch, id: "71092938".into(), login: "xqc".into(), display_name: "xQc".into(),
                avatar_url: None, kick_chatroom_id: None, kick_channel_id: None, live: None, last_title: None,
            });
            load_channel(ch.clone(), crate::cache::From::Network).await.unwrap();
            let (tx, _rx) = futures::channel::mpsc::unbounded();
            events::subscribe_channel(ch.clone(), tx.clone());
            events::subscribe_channel(ch.clone(), tx);
            tokio::time::sleep(std::time::Duration::from_secs(40)).await;
            let cos = crate::emotes::cosmetics().read();
            println!(
                "paints {} badges {} user_paint {} user_badge {} user_sets {} personal_sets {} (non-empty {})",
                cos.paints.len(), cos.badges.len(), cos.user_paint.len(), cos.user_badge.len(),
                cos.user_sets.len(), cos.personal_sets.len(), cos.personal_sets.values().filter(|s| !s.is_empty()).count()
            );
            // Dispatches depend on chat activity; nothing to assert reliably.
            drop(cos);
            events::unsubscribe_channel(&ch.key);
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        });
    }

    /// Connects to the real EventAPI and prints dispatches for xQc's Twitch
    /// channel. `cargo test -- --ignored --nocapture eventapi_live`
    #[test]
    #[ignore]
    fn eventapi_live() {
        use futures::{SinkExt, StreamExt};
        crate::rt::runtime().block_on(async {
            let (mut ws, _) = tokio_tungstenite::connect_async("wss://events.7tv.io/v3").await.unwrap();
            for kind in ["cosmetic.create", "entitlement.create", "entitlement.delete"] {
                let msg = json!({"op": 35, "d": {"type": kind, "condition": {"ctx": "channel", "platform": "TWITCH", "id": "71092938"}}});
                ws.send(tokio_tungstenite::tungstenite::Message::text(msg.to_string())).await.unwrap();
            }
            let end = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
            let mut n = 0;
            let mut seen: HashMap<String, usize> = HashMap::new();
            while let Ok(Some(Ok(msg))) = tokio::time::timeout_at(end, ws.next()).await {
                if let tokio_tungstenite::tungstenite::Message::Text(t) = msg {
                    n += 1;
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    let kind = v["d"]["type"].as_str().unwrap_or("-").to_string();
                    let c = seen.entry(kind).or_default();
                    *c += 1;
                    if *c <= 2 {
                        println!("{}", &t[..t.len().min(1500)]);
                    }
                }
            }
            println!("{seen:?}");
            println!("received {n} messages");
        });
    }
}
