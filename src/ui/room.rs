//! A room: one chat view that can merge channels from several platforms.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use gpui_kit::{Context, ListAlignment, ListState, SharedString, Task, px};

use crate::channel::ChannelState;
use crate::config::{self, SavedRoom};
use crate::model::{ChannelInfo, ChannelKey, ChatEvent, ChatMessage, ConnStatus, Outgoing, Platform};
use crate::platforms::{self, Connection};

/// A change to a channel's 7TV emote set.
#[derive(Clone)]
pub struct EmoteChange {
    pub channel: ChannelKey,
    pub id: String,
    /// Its name now: in the set, or its own if it isn't there yet.
    pub name: String,
    pub url: String,
    pub edit: crate::emotes::edit::Edit,
}

/// A message of yours on its way out.
struct Draft {
    text: String,
    reply: Option<Arc<ChatMessage>>,
    platform: Platform,
    /// The text made ready for the translator, and the language.
    translate: Option<(String, String)>,
}

pub struct Room {
    pub name: String,
    pub pinned: bool,
    /// Sidebar folder id, if the chat is in one.
    pub folder: Option<String>,
    /// Notify when one of its channels goes live.
    pub live_alert: bool,
    /// Set with `set_translation`.
    pub translation: config::ChatTranslation,
    /// Messages to translate with the next request.
    to_translate: Vec<Arc<ChatMessage>>,
    translate_task: Option<Task<()>>,
    /// Messages of yours being translated, or waiting for one that is so they go out in order.
    outbox: VecDeque<Draft>,
    outbox_task: Option<Task<()>>,
    pub channels: Vec<Arc<ChannelState>>,
    pub status: HashMap<ChannelKey, ConnStatus>,
    pub messages: VecDeque<Arc<ChatMessage>>,
    pub list: ListState,
    /// Messages received while the room was not visible.
    pub unread: usize,
    pub unread_mention: bool,
    pub is_active: bool,
    /// Platform used for sending (must be one of the room's platforms).
    pub send_platform: Option<Platform>,
    /// Paging back through older messages.
    older: OlderHistory,
    /// Channels whose live status has been reported at least once.
    live_known: std::collections::HashSet<ChannelKey>,
    pub reply_to: Option<Arc<ChatMessage>>,
    /// Text to add to the message box of the pane showing this room (e.g. a
    /// mention from a user card window).
    pub pending_insert: Option<String>,
    /// Put the cursor in the message box.
    pub pending_focus: bool,
    /// A command of yours was picked for a message: the pane showing this room runs or sends this.
    pub pending_command: Option<String>,
    /// A reply line was clicked: the pane showing this room opens its thread.
    pub pending_thread: Option<Arc<ChatMessage>>,
    /// An emote whose new name should be asked for.
    pub pending_emote: Option<EmoteChange>,
    /// Messages added so far, for gliding new ones in.
    pub pushed: u64,
    /// Message jumped to from the Mentions page, highlighted for a moment.
    pub flash: Option<(Arc<ChatMessage>, std::time::Instant)>,
    flash_task: Option<Task<()>>,
    /// A mention waiting to be shown as a desktop notification, and when the last one was.
    to_notify: Option<(crate::mentions::Mention, Option<crate::sounds::Sound>)>,
    notified: Option<std::time::Instant>,
    /// Channels on other platforms that probably belong to the same streamer,
    /// offered in the sidebar's right-click menu.
    pub suggestions: Vec<crate::sister::SisterCandidate>,
    /// Sister-channel detection is running.
    pub detecting: bool,
    detect_task: Option<Task<()>>,
    connections: HashMap<ChannelKey, Connection>,
    /// Channels that have been connected, with when they last were: a new connection fetches what was missed.
    joined: HashMap<ChannelKey, std::time::Instant>,
    tx: futures::channel::mpsc::UnboundedSender<ChatEvent>,
    _tasks: Vec<Task<()>>,
}

impl Room {
    pub fn new(saved: SavedRoom, cx: &mut Context<Self>) -> Self {
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<ChatEvent>();

        // Receive loop: drain bursts in one update so busy chats stay cheap.
        let recv = cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut batch = vec![first];
                while let Ok(ev) = rx.try_recv() {
                    batch.push(ev);
                    if batch.len() >= 256 {
                        break;
                    }
                }
                if this.update(cx, |room, cx| room.handle_batch(batch, cx)).is_err() {
                    break;
                }
            }
        });

        // Periodically refresh live status / titles.
        let live = cx.spawn(async move |this, cx| {
            let mut first = true;
            loop {
                let wait = if first { 2 } else { 90 };
                first = false;
                cx.background_executor().timer(Duration::from_secs(wait)).await;
                let Ok(infos) = this.update(cx, |room, _| room.channels.iter().map(|c| c.info()).collect::<Vec<_>>()) else {
                    break;
                };
                for info in infos {
                    let query = if info.platform == Platform::YouTube { info.id.clone() } else { info.login.clone() };
                    let res = crate::rt::run(async move { platforms::lookup(info.platform, &query).await }).await;
                    if let Ok(fresh) = res {
                        let _ = this.update(cx, |room, cx| room.apply_channel_update(fresh, cx));
                    }
                }
            }
        });

        let mut room = Self {
            name: saved.name,
            pinned: saved.pinned,
            folder: saved.folder,
            live_alert: saved.live_alert,
            translation: saved.translation,
            to_translate: Vec::new(),
            translate_task: None,
            outbox: VecDeque::new(),
            outbox_task: None,
            channels: Vec::new(),
            joined: HashMap::new(),
            status: HashMap::new(),
            messages: VecDeque::new(),
            list: ListState::new(0, ListAlignment::Bottom, px(600.)),
            unread: 0,
            unread_mention: false,
            is_active: false,
            send_platform: None,
            live_known: Default::default(),
            older: OlderHistory::default(),
            reply_to: None,
            pending_insert: None,
            pending_focus: false,
            pending_command: None,
            pending_thread: None,
            pending_emote: None,
            pushed: 0,
            flash: None,
            flash_task: None,
            to_notify: None,
            notified: None,
            suggestions: Vec::new(),
            detecting: false,
            detect_task: None,
            connections: HashMap::new(),
            tx,
            _tasks: vec![recv, live],
        };
        room.list.set_follow_mode(gpui_kit::FollowMode::Tail);
        // Scrolling to the top loads older messages.
        let weak = cx.entity().downgrade();
        room.list.set_scroll_handler(move |ev, _, cx| {
            if ev.visible_range.start <= 3 && ev.is_scrolled && !ev.is_following_tail {
                // Later, not now: the list is still busy scrolling and can't take new rows yet.
                let weak = weak.clone();
                cx.defer(move |cx| {
                    let _ = weak.update(cx, |r, cx| r.load_older(cx));
                });
            }
        });
        for info in saved.channels {
            room.add_channel(info, cx);
        }
        room.pick_send_platform();
        room
    }

    /// Stable identity used by saved layouts: the first channel's platform and id.
    pub fn key(&self) -> String {
        self.channels.first().map(|c| format!("{}:{}", c.key.platform.label(), c.key.id)).unwrap_or_else(|| self.name.clone())
    }

    pub fn to_saved(&self) -> SavedRoom {
        SavedRoom { name: self.name.clone(), channels: self.channels.iter().map(|c| c.info()).collect(), pinned: self.pinned, folder: self.folder.clone(), live_alert: self.live_alert, translation: self.translation.clone() }
    }

    pub fn platforms(&self) -> Vec<Platform> {
        let mut p: Vec<Platform> = self.channels.iter().map(|c| c.key.platform).collect();
        p.sort();
        p.dedup();
        p
    }

    /// Platforms in this room that can be chatted on (not read-only ones like TikTok).
    pub fn send_platforms(&self) -> Vec<Platform> {
        self.platforms().into_iter().filter(|p| !p.read_only()).collect()
    }

    pub fn channel(&self, key: &ChannelKey) -> Option<&Arc<ChannelState>> {
        self.channels.iter().find(|c| &c.key == key)
    }

    pub fn primary(&self) -> Option<&Arc<ChannelState>> {
        self.channels.first()
    }

    /// The 7TV paint for the chat's name: its first channel's, or that of the same streamer elsewhere.
    pub fn paint(&self) -> Option<Arc<crate::model::Paint>> {
        self.channels
            .iter()
            .enumerate()
            .filter(|(i, c)| *i == 0 || c.info.read().display_name.to_lowercase() == self.name.to_lowercase())
            .find_map(|(_, c)| crate::emotes::owner_paint(&c.key))
    }

    pub fn is_live(&self) -> bool {
        self.channels.iter().any(|c| c.info.read().live.is_some())
    }

    pub fn has_channel(&self, platform: Platform, id: &str) -> bool {
        self.channels.iter().any(|c| c.key.platform == platform && c.key.id == id)
    }

    pub fn add_channel(&mut self, info: ChannelInfo, cx: &mut Context<Self>) {
        if self.has_channel(info.platform, &info.id) {
            return;
        }
        self.suggestions.retain(|c| !(c.info.platform == info.platform && c.info.id == info.id));
        let channel = ChannelState::new(info);
        self.status.insert(channel.key.clone(), ConnStatus::Connecting);
        let conn = platforms::connect(channel.clone(), self.tx.clone());
        self.connections.insert(channel.key.clone(), conn);
        let (ch, tx) = (channel.clone(), self.tx.clone());
        let emotes = crate::rt::spawn(crate::emotes::load_channel(ch, tx));
        // Fill in recent chat so the channel doesn't open empty.
        let ch = channel.clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            // History is parsed once, so wait for the channel's emotes first
            // (a slow 7TV answer left them as plain words), but not forever.
            let Ok(history) = crate::rt::run(async move {
                let _ = tokio::time::timeout(Duration::from_secs(10), emotes).await;
                anyhow::Ok(platforms::history(ch).await)
            })
            .await
            else {
                return;
            };
            let _ = this.update(cx, |room, cx| room.insert_history(history, cx));
        }));
        self.channels.push(channel);
        self.pick_send_platform();
        cx.notify();
    }

    /// Look for this streamer's channels on the other platforms in the background.
    pub fn detect_sisters(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(info) = self.primary().map(|c| c.info()) else { return };
        self.detecting = true;
        self.detect_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let found = crate::rt::spawn(async move { crate::sister::detect(&info).await }).await.unwrap_or_default();
            let _ = this.update(cx, |room, cx| {
                room.detecting = false;
                room.set_suggestions(found);
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Keep only suggestions for platforms and channels not already in the room.
    pub fn set_suggestions(&mut self, found: Vec<crate::sister::SisterCandidate>) {
        self.suggestions = found.into_iter().filter(|c| !self.has_channel(c.info.platform, &c.info.id)).collect();
    }

    pub fn remove_channel(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        self.connections.remove(key);
        self.channels.retain(|c| &c.key != key);
        self.status.remove(key);
        crate::emotes::seventv::events::unsubscribe_channel(key);
        self.pick_send_platform();
        cx.notify();
    }

    /// Reconnect every channel (e.g. after logging in or out).
    pub fn reconnect(&mut self, cx: &mut Context<Self>) {
        self.connections.clear();
        for ch in &self.channels {
            self.status.insert(ch.key.clone(), ConnStatus::Connecting);
            let conn = platforms::connect(ch.clone(), self.tx.clone());
            self.connections.insert(ch.key.clone(), conn);
        }
        self.pick_send_platform();
        cx.notify();
    }

    /// Fetch the channels' 7TV, BTTV, FFZ and platform emotes again.
    pub fn reload_emotes(&self) {
        for ch in &self.channels {
            crate::rt::spawn(crate::emotes::load_channel(ch.clone(), self.tx.clone()));
        }
    }

    /// Clear the messages shown here (nothing is deleted on the platform).
    /// Load a page of messages from before the oldest one shown (Twitch channels, from logs.ivr.fi). Other platforms have no history to page through.
    pub fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.older.loading || self.messages.is_empty() {
            return;
        }
        let channels: Vec<Arc<ChannelState>> = self.channels.iter().filter(|c| c.key.platform == Platform::Twitch && !self.older.done.contains(&c.key)).cloned().collect();
        if channels.is_empty() {
            if !self.older.noted {
                self.older.noted = true;
                let first = self.messages.front().map(|m| m.channel.clone());
                if let Some(key) = first {
                    let msg = Arc::new(ChatMessage::system(key, "Start of the loaded chat. Older messages are only available for logged Twitch channels."));
                    self.messages.push_front(msg);
                    self.list.splice(0..0, 1);
                    cx.notify();
                }
            }
            return;
        }
        let before = self.messages.front().map(|m| m.received_at).unwrap_or_else(chrono::Local::now);
        self.older.loading = true;
        cx.spawn(async move |this, cx| {
            let mut pages = Vec::new();
            for ch in channels {
                let key = ch.key.clone();
                let res = crate::rt::run(async move { platforms::twitch::history_before(&ch, before, 150).await }).await;
                pages.push((key, res));
            }
            let _ = this.update(cx, |room, cx| {
                room.older.loading = false;
                let mut older: Vec<Arc<ChatMessage>> = Vec::new();
                for (key, res) in pages {
                    match res {
                        Ok(msgs) if !msgs.is_empty() => older.extend(msgs),
                        Ok(_) => {
                            room.older.done.insert(key);
                        }
                        Err(err) => {
                            log::warn!("older history for {}: {err:#}", key.id);
                            room.older.done.insert(key);
                        }
                    }
                }
                room.prepend(older, cx);
            });
        })
        .detach();
    }

    /// Put older messages above the ones shown, keeping the scroll position.
    fn prepend(&mut self, mut older: Vec<Arc<ChatMessage>>, cx: &mut Context<Self>) {
        let front = self.messages.front().map(|m| m.received_at);
        let seen: std::collections::HashSet<&str> = self.messages.iter().filter(|m| !m.id.is_empty()).map(|m| m.id.as_str()).collect();
        older.retain(|m| front.is_none_or(|f| m.received_at <= f) && (m.id.is_empty() || !seen.contains(m.id.as_str())) && !crate::highlights::dropped(m));
        older.sort_by_key(|m| m.received_at);
        let n = older.len();
        if n == 0 {
            // Nothing new on this page (all duplicates): the next scroll tries further back.
            cx.notify();
            return;
        }
        for m in older.into_iter().rev() {
            self.messages.push_front(m);
        }
        self.list.splice(0..0, n);
        cx.notify();
    }

    pub fn clear_local(&mut self, cx: &mut Context<Self>) {
        self.messages.clear();
        self.list.reset(0);
        self.list.scroll_to_end();
        cx.notify();
    }

    /// Choose a sensible default send platform: keep the current one if still
    /// valid, else the first platform in the room we're logged into.
    pub fn pick_send_platform(&mut self) {
        let platforms = self.send_platforms();
        if let Some(p) = self.send_platform {
            if platforms.contains(&p) && config::account(p).is_some() {
                return;
            }
        }
        self.send_platform = platforms
            .iter()
            .copied()
            .find(|p| config::account(*p).is_some())
            .or_else(|| platforms.first().copied());
    }

    pub fn set_send_platform(&mut self, p: Platform, cx: &mut Context<Self>) {
        self.send_platform = Some(p);
        cx.notify();
    }

    /// Answer `msg` with the next message, from its own platform when signed in there.
    pub fn start_reply(&mut self, msg: Arc<ChatMessage>, cx: &mut Context<Self>) {
        let on = msg.channel.platform;
        if self.send_platforms().contains(&on) && config::account(on).is_some() {
            self.send_platform = Some(on);
        }
        self.reply_to = Some(msg);
        self.pending_focus = true;
        cx.notify();
    }

    /// What your own commands can fill in here.
    pub fn command_context(&self) -> crate::commands::Context {
        let mut c = crate::commands::Context::default();
        let Some(platform) = self.send_platform.or_else(|| self.platforms().first().copied()) else { return c };
        if let Some(a) = config::account(platform) {
            c.set("my.name", a.login);
            c.set("my.id", a.user_id);
        }
        if let Some(info) = self.channels.iter().find(|c| c.key.platform == platform).map(|c| c.info()) {
            c.set("channel.name", info.login.trim_start_matches('@'));
            c.set("channel.id", info.id.clone());
            if let Some(live) = &info.live {
                c.set("stream.title", live.title.clone());
                c.set("stream.game", live.category.clone().unwrap_or_default());
            }
        }
        c
    }

    pub fn send(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(platform) = self.send_platform else { return };
        if !self.channels.iter().any(|c| c.key.platform == platform) {
            return;
        }
        let reply = self.reply_to.take();
        let translate = self.translation.write.clone().and_then(|to| {
            let marked = crate::translate::mark_yours(&text, |w| crate::emotes::typed_emote(&self.channels, w).is_some())?;
            Some((marked, to))
        });
        if translate.is_none() && self.outbox_task.is_none() {
            return self.deliver(text, reply, platform, cx);
        }
        self.outbox.push_back(Draft { text, reply, platform, translate });
        if self.outbox_task.is_none() {
            self.outbox_task = Some(cx.spawn(async move |this, cx| {
                loop {
                    let next = this.update(cx, |r, _| {
                        let next = r.outbox.pop_front();
                        if next.is_none() {
                            r.outbox_task = None;
                        }
                        next
                    });
                    let Ok(Some(d)) = next else { break };
                    let result = match d.translate {
                        Some((marked, to)) => crate::rt::run(crate::translate::yours(marked, to)).await,
                        None => Ok(None),
                    };
                    let sent = this.update(cx, |r, cx| match result {
                        Ok(translated) => r.deliver(translated.unwrap_or(d.text), d.reply, d.platform, cx),
                        Err(err) => {
                            log::warn!("translate: {err:#}");
                            // Back in the message box, rather than out in the wrong language.
                            r.pending_insert = Some(d.text);
                            r.reply_to = r.reply_to.take().or(d.reply);
                            r.note("Couldn't translate your message, so it wasn't sent.", cx);
                        }
                    });
                    if sent.is_err() {
                        break;
                    }
                }
            }));
        }
        cx.notify();
    }

    pub fn set_translation(&mut self, translation: config::ChatTranslation, cx: &mut Context<Self>) {
        self.translation = translation;
        // Saved from here, as the chat may be open in a window of its own.
        let key = self.channels.first().map(|c| c.key.clone());
        if let Some(saved) = config::config().write().rooms.iter_mut().find(|s| s.channels.first().map(|c| c.key()) == key) {
            saved.translation = self.translation.clone();
        }
        config::save();
        self.translate_recent(cx);
        cx.notify();
    }

    /// Translate the last few messages, which came in before the chat was on screen or translating was turned on.
    pub fn translate_recent(&mut self, cx: &mut Context<Self>) {
        if !self.translation.read {
            self.to_translate.clear();
            return;
        }
        let mut recent: Vec<_> = self.messages.iter().rev().take(40).filter(|m| crate::translate::is_new(m)).take(20).cloned().collect();
        recent.reverse();
        self.to_translate = recent;
        self.translate_waiting(cx);
    }

    /// Send what's waiting to the translator, in one request at a time.
    fn translate_waiting(&mut self, cx: &mut Context<Self>) {
        if self.to_translate.is_empty() || self.translate_task.is_some() {
            return;
        }
        self.translate_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(700)).await;
                let batch = this.update(cx, |r, _| {
                    let batch = std::mem::take(&mut r.to_translate);
                    if batch.is_empty() {
                        r.translate_task = None;
                    }
                    batch
                });
                let Ok(batch) = batch else { break };
                if batch.is_empty() {
                    break;
                }
                if let Err(err) = crate::rt::run(crate::translate::all(batch)).await {
                    log::warn!("translate: {err:#}");
                    // Probably too many requests: leave it alone for a while.
                    cx.background_executor().timer(Duration::from_secs(30)).await;
                }
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        }));
    }

    fn deliver(&mut self, text: String, reply: Option<Arc<ChatMessage>>, platform: Platform, cx: &mut Context<Self>) {
        let Some(channel) = self.channels.iter().find(|c| c.key.platform == platform) else { return };
        let out = say(text, reply.as_deref(), platform);
        if let Some(conn) = self.connections.get(&channel.key) {
            let _ = conn.outgoing.send(out);
            if config::config().read().settings.seventv_paints {
                crate::emotes::seventv::send_presence(channel.key.clone());
            }
        }
        cx.notify();
    }

    fn apply_channel_update(&mut self, fresh: ChannelInfo, cx: &mut Context<Self>) {
        let key = fresh.key();
        // Only a change seen after the first update counts as going live, so opening the app doesn't announce every channel that is already live.
        let known = !self.live_known.insert(key.clone());
        if let Some(ch) = self.channels.iter().find(|c| c.key == key).cloned() {
            let was_live = ch.info.read().live.is_some();
            if known && !was_live {
                if let Some(lv) = &fresh.live {
                    let title = lv.title.clone();
                    self.note(format!("{} went live on {}{}", fresh.display_name, fresh.platform.label(), if title.is_empty() { String::new() } else { format!(": {title}") }), cx);
                    if config::config().read().settings.live_notifications && self.live_alert && !crate::streamer::active() {
                        crate::notify::went_live(&fresh.display_name, fresh.platform.label(), &title, key.clone());
                    }
                }
            }
            let mut info = ch.info.write();
            if let Some(lv) = &fresh.live {
                info.last_title = Some(lv.title.clone());
            } else if fresh.last_title.is_some() {
                info.last_title = fresh.last_title;
            }
            info.live = fresh.live;
            info.display_name = fresh.display_name;
            if fresh.avatar_url.is_some() {
                info.avatar_url = fresh.avatar_url;
            }
            if fresh.kick_chatroom_id.is_some() {
                info.kick_chatroom_id = fresh.kick_chatroom_id;
            }
        }
        cx.notify();
    }

    fn handle_batch(&mut self, batch: Vec<ChatEvent>, cx: &mut Context<Self>) {
        for ev in batch {
            match ev {
                // Some platforms send the latest messages again after a reconnect.
                ChatEvent::Message(msg) if self.repeated(&msg) => {}
                ChatEvent::Message(msg) => self.push(msg),
                ChatEvent::Status { channel, status } => {
                    if matches!(status, ConnStatus::Connected) && !matches!(self.status.get(&channel), Some(ConnStatus::Connected)) && self.joined.insert(channel.clone(), std::time::Instant::now()).is_some() {
                        self.catch_up(&channel, cx);
                    }
                    self.status.insert(channel, status);
                }
                ChatEvent::ClearUser { channel, user_id } => {
                    for m in self.messages.iter().rev().take(2000) {
                        if m.channel == channel && m.author.as_ref().is_some_and(|a| a.id == user_id) {
                            m.mark_deleted();
                        }
                    }
                }
                ChatEvent::DeleteMessage { channel, message_id } => {
                    if let Some(m) = self.messages.iter().rev().find(|m| m.channel == channel && m.id == message_id) {
                        m.mark_deleted();
                    }
                }
                ChatEvent::ClearChat { channel } => {
                    for m in self.messages.iter().filter(|m| m.channel == channel) {
                        m.mark_deleted();
                    }
                    self.push(Arc::new(ChatMessage::system(channel, "Chat was cleared by a moderator")));
                }
                ChatEvent::ChannelUpdated(info) => self.apply_channel_update(info, cx),
                ChatEvent::EmotesLoaded { channel } => self.fill_emotes(&channel),
            }
        }
        self.translate_waiting(cx);
        // One per batch, and a few seconds apart, so a burst of mentions doesn't bury the screen.
        if let Some((m, sound)) = self.to_notify.take() {
            let due = self.notified.is_none_or(|t| t.elapsed() > Duration::from_secs(4));
            if due && !crate::streamer::active() {
                self.notified = Some(std::time::Instant::now());
                crate::notify::mention(m, sound, super::in_front(cx));
            }
        }
        cx.notify();
    }

    fn push(&mut self, msg: Arc<ChatMessage>) {
        if crate::highlights::dropped(&msg) {
            return;
        }
        // A highlight rule can make a message count as a mention too.
        let covered = crate::highlights::blurred(&msg);
        let named = msg.mentions_me && !covered && !crate::highlights::is_quiet(&msg);
        let hit = if covered { None } else { crate::highlights::check(&msg) };
        let mention = named || hit.is_some_and(|h| h.mention);
        let notify = (named && config::config().read().settings.mention_notifications) || hit.is_some_and(|h| h.notify);
        if (mention || notify) && !msg.historical {
            let name = self.channels.iter().find(|c| c.key == msg.channel).map(|c| c.info().display_name.clone()).unwrap_or_else(|| self.name.clone());
            if let Some(m) = crate::mentions::Mention::from_message(&msg, &name) {
                if notify && !m.whisper {
                    self.to_notify = Some((m.clone(), hit.and_then(|h| h.sound)));
                }
                if mention {
                    crate::mentions::record(m);
                }
            }
        }
        if !self.is_active && msg.author.is_some() {
            self.unread += 1;
            if mention {
                self.unread_mention = true;
            }
        }
        if self.translation.read && self.is_active && !msg.historical && crate::translate::is_new(&msg) {
            // In a chat too fast to keep up with, the newest ones.
            if self.to_translate.len() >= 40 {
                self.to_translate.remove(0);
            }
            self.to_translate.push(msg.clone());
        }
        let len = self.messages.len();
        self.messages.push_back(msg);
        self.pushed += 1;
        self.list.splice(len..len, 1);
        let mut max = config::config().read().settings.max_messages.max(100);
        // While you're scrolled up reading older messages, don't pull them out from under you.
        if !self.list.is_following_tail() {
            max *= 5;
        }
        if self.messages.len() > max {
            // Trim in chunks so the list isn't spliced on every message.
            let n = (self.messages.len() - max).max(max / 10).min(self.messages.len());
            self.messages.drain(..n);
            self.list.splice(0..n, 0);
        }
    }

    /// Put emotes into messages that were shown before the channel's emotes had loaded.
    fn fill_emotes(&mut self, key: &ChannelKey) {
        let Some(channel) = self.channel(key).cloned() else { return };
        for (ix, msg) in self.messages.iter_mut().enumerate() {
            if &msg.channel != key {
                continue;
            }
            let Some(author) = &msg.author else { continue };
            if let Some(segments) = crate::tokenize::fill_emotes(&msg.segments, |w| crate::emotes::lookup(&channel, author.platform, &author.id, w)) {
                *msg = Arc::new(msg.with_segments(segments));
                self.list.remeasure_items(ix..ix + 1);
            }
        }
    }

    /// Whether a message that came right after reconnecting is one already shown.
    fn repeated(&self, msg: &ChatMessage) -> bool {
        !msg.id.is_empty()
            && self.joined.get(&msg.channel).is_some_and(|t| t.elapsed() < Duration::from_secs(30))
            && self.messages.iter().rev().any(|m| m.id == msg.id && m.channel == msg.channel)
    }

    /// Fetch what was said while a channel was disconnected.
    fn catch_up(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        let Some(channel) = self.channel(key).cloned() else { return };
        let since = self.messages.iter().rev().find(|m| &m.channel == key && m.author.is_some()).map(|m| m.received_at);
        cx.spawn(async move |this, cx| {
            let Ok(mut missed) = crate::rt::run(async move { anyhow::Ok(platforms::history(channel).await) }).await else { return };
            for m in &mut missed {
                // Not old messages, just late ones.
                if since.is_some_and(|t| m.received_at > t) {
                    if let Some(m) = Arc::get_mut(m) {
                        m.historical = false;
                    }
                }
            }
            let _ = this.update(cx, |room, cx| room.insert_history(missed, cx));
        })
        .detach();
    }

    /// Merge loaded history into the timeline. Messages already shown are swapped for the history's copy, which was read with the channel's badges and emotes loaded.
    fn insert_history(&mut self, mut history: Vec<Arc<ChatMessage>>, cx: &mut Context<Self>) {
        let shown: HashMap<String, usize> = self.messages.iter().enumerate().filter(|(_, m)| !m.id.is_empty() && !m.historical).map(|(ix, m)| (m.id.clone(), ix)).collect();
        for m in &mut history {
            let Some(&ix) = shown.get(&m.id) else { continue };
            if let Some(copy) = Arc::get_mut(m) {
                copy.historical = false;
                if self.messages[ix].is_deleted() {
                    copy.mark_deleted();
                }
                self.messages[ix] = m.clone();
                self.list.remeasure_items(ix..ix + 1);
            }
        }
        let seen: std::collections::HashSet<&str> = self.messages.iter().filter(|m| !m.id.is_empty()).map(|m| m.id.as_str()).collect();
        let fresh: Vec<Arc<ChatMessage>> = history.into_iter().filter(|m| (m.id.is_empty() || !seen.contains(m.id.as_str())) && !crate::highlights::dropped(m)).collect();
        if fresh.is_empty() {
            cx.notify();
            return;
        }
        // What's at the top of the view stays there.
        let top = self.list.logical_scroll_top();
        let anchor = self.messages.get(top.item_ix).cloned();
        let mut all: Vec<Arc<ChatMessage>> = fresh.into_iter().chain(self.messages.drain(..)).collect();
        all.sort_by_key(|m| m.received_at);
        let max = config::config().read().settings.max_messages.max(100);
        if all.len() > max {
            all.drain(..all.len() - max);
        }
        self.messages = all.into();
        let following = self.list.is_following_tail();
        self.list.reset(self.messages.len());
        if following {
            self.list.scroll_to_end();
        } else if let Some(ix) = anchor.and_then(|a| self.messages.iter().position(|m| Arc::ptr_eq(m, &a))) {
            self.list.scroll_to(gpui_kit::ListOffset { item_ix: ix, offset_in_item: top.offset_in_item });
        }
        if self.is_active {
            self.translate_recent(cx);
        }
        cx.notify();
    }

    pub fn push_local(&mut self, msg: ChatMessage, cx: &mut Context<Self>) {
        self.push(Arc::new(msg));
        cx.notify();
    }

    /// Scroll to a message (by id, else the one closest in time) and stop
    /// following new messages so it stays in view. Returns false when the
    /// message is older than anything still loaded.
    /// Messages matching a search, oldest first. Words must all appear
    /// (case-insensitive); `from:name`, `has:link`, `has:emote`,
    /// `is:mention`, `is:first` and `is:reply` narrow it further.
    pub fn search(&self, query: &str) -> Vec<Arc<ChatMessage>> {
        use crate::model::Segment;
        let mut words: Vec<String> = Vec::new();
        let mut from: Vec<String> = Vec::new();
        let (mut link, mut emote, mut mention, mut first, mut reply) = (false, false, false, false, false);
        for w in query.split_whitespace() {
            let lw = w.to_lowercase();
            match lw.split_once(':') {
                Some(("from", name)) if !name.is_empty() => from.push(name.trim_start_matches('@').to_string()),
                Some(("has", "link")) => link = true,
                Some(("has", "emote")) => emote = true,
                Some(("is", "mention")) => mention = true,
                Some(("is", "first")) => first = true,
                Some(("is", "reply")) => reply = true,
                _ => words.push(lw),
            }
        }
        if words.is_empty() && from.is_empty() && !(link || emote || mention || first || reply) {
            return Vec::new();
        }
        self.messages
            .iter()
            .filter(|m| {
                let Some(a) = &m.author else { return false };
                if !from.is_empty() && !from.iter().any(|f| a.login.to_lowercase().contains(f.as_str()) || a.display_name.to_lowercase().contains(f.as_str())) {
                    return false;
                }
                if link && !m.segments.iter().any(|s| matches!(s, Segment::Link(_))) {
                    return false;
                }
                if emote && !m.segments.iter().any(|s| matches!(s, Segment::Emote { .. })) {
                    return false;
                }
                if (mention && !m.mentions_me) || (first && !matches!(m.kind, crate::model::MessageKind::FirstMessage)) || (reply && m.reply.is_none()) {
                    return false;
                }
                let text = m.plain_text.to_lowercase();
                words.iter().all(|w| text.contains(w.as_str()))
            })
            .cloned()
            .collect()
    }

    pub fn reveal(&mut self, id: &str, at: chrono::DateTime<chrono::Local>, cx: &mut Context<Self>) -> bool {
        let found = (!id.is_empty()).then(|| self.messages.iter().position(|m| m.id == id)).flatten();
        let ix = found.unwrap_or_else(|| self.messages.partition_point(|m| m.received_at < at));
        let shown = found.is_some() || self.messages.front().is_some_and(|m| m.received_at <= at);
        if self.messages.is_empty() {
            return false;
        }
        let ix = ix.min(self.messages.len() - 1);
        self.list.set_follow_mode(gpui_kit::FollowMode::Normal);
        self.list.scroll_to_reveal_item(ix);
        self.flash = Some((self.messages[ix].clone(), std::time::Instant::now()));
        self.flash_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(2500)).await;
            let _ = this.update(cx, |r, cx| {
                r.flash = None;
                cx.notify();
            });
        }));
        cx.notify();
        shown
    }

    /// Add words to the message box of the pane showing this chat, if you can write in it.
    pub fn add_to_message(&mut self, words: &str, cx: &mut Context<Self>) {
        if self.send_platform.and_then(crate::config::account).is_none() {
            return;
        }
        // Several quick clicks can come before the pane picks the text up.
        self.pending_insert.get_or_insert_default().push_str(&format!("{words} "));
        cx.notify();
    }

    pub fn mark_read(&mut self) {
        self.unread = 0;
        self.unread_mention = false;
    }

    /// The channel in this room on `platform` (merged rooms have one per platform).
    pub fn channel_on(&self, platform: Platform) -> Option<crate::model::ChannelInfo> {
        self.channels.iter().find(|c| c.key.platform == platform).map(|c| c.info())
    }

    /// Whether you can ban or time out `author`, whose role here is `role`.
    pub fn mod_access(&self, author: &crate::model::Author, role: platforms::users::Role) -> platforms::users::ModAccess {
        use platforms::users::{ModAccess, Role, mod_access};
        let Some(account) = config::account(author.platform) else { return ModAccess::Hidden };
        let Some(channel) = self.channels.iter().find(|c| c.key.platform == author.platform) else { return ModAccess::Hidden };
        if author.id.is_empty() {
            return ModAccess::Hidden;
        }
        let mine = if account.user_id == channel.key.id { Some(Role::Broadcaster) } else { *channel.my_role.read() };
        let target = if author.id == channel.key.id { Role::Broadcaster } else { role };
        mod_access(author.platform, mine, account.user_id == author.id, target)
    }

    /// The chatter behind an @mention: their last message here if any, else just the name.
    pub fn find_author(&self, name: &str, platform: Platform) -> crate::model::Author {
        let login = name.trim_start_matches('@').trim_end_matches([',', '.', ':', '!', '?']).to_lowercase();
        let known = self
            .messages
            .iter()
            .rev()
            .filter_map(|m| m.author.as_ref())
            .find(|a| a.platform == platform && (a.login.eq_ignore_ascii_case(&login) || a.display_name.to_lowercase() == login))
            .cloned();
        known.unwrap_or_else(|| crate::model::Author::named(platform, name))
    }

    /// The thread a message belongs to: its first message's id, and every loaded message in it, oldest first.
    pub fn thread(&self, of: &ChatMessage) -> (String, Vec<Arc<ChatMessage>>) {
        let root = of.reply.as_ref().and_then(|r| r.thread_id.clone().or_else(|| r.parent_id.clone())).unwrap_or_else(|| of.id.clone());
        (root.clone(), self.thread_by_root(&root))
    }

    pub fn thread_by_root(&self, root: &str) -> Vec<Arc<ChatMessage>> {
        let mut ids: std::collections::HashSet<String> = std::collections::HashSet::from([root.to_string()]);
        let mut out = Vec::new();
        for m in &self.messages {
            let linked = m.reply.as_ref().is_some_and(|r| r.thread_id.as_ref().is_some_and(|t| ids.contains(t)) || r.parent_id.as_ref().is_some_and(|p| ids.contains(p)));
            if linked || ids.contains(&m.id) {
                if !m.id.is_empty() {
                    ids.insert(m.id.clone());
                }
                out.push(m.clone());
            }
        }
        out
    }

    /// A grey note in this chat (command output and errors).
    pub fn note(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let key = self.send_platform.and_then(|p| self.channels.iter().find(|c| c.key.platform == p)).or(self.channels.first()).map(|c| c.key.clone());
        if let Some(key) = key {
            self.push(Arc::new(ChatMessage::system(key, text)));
            cx.notify();
        }
    }

    /// Moderate a chatter by name, looking up their id when they haven't chatted here.
    pub fn moderate_name(&mut self, name: &str, action: platforms::users::ModAction, cx: &mut Context<Self>) {
        let Some(platform) = self.send_platform else { return };
        if config::account(platform).is_none() {
            self.note(format!("Sign in to {} to moderate.", platform.label()), cx);
            return;
        }
        let mut author = self.find_author(name, platform);
        let channel = self.channel_on(platform);
        cx.spawn(async move |this, cx| {
            if author.id.is_empty() {
                let (Some(channel), login) = (channel, author.login.clone()) else { return };
                match crate::rt::run(async move { platforms::users::profile(&channel, &login).await }).await {
                    Ok(p) if p.user_id.is_some() => author.id = p.user_id.unwrap_or_default(),
                    _ => {
                        let _ = this.update(cx, |room, cx| room.note(format!("Couldn't find {} on {}.", author.display_name, platform.label()), cx));
                        return;
                    }
                }
            }
            if let Ok(task) = this.update(cx, |room, cx| room.moderate(&author, action, cx)) {
                let _ = task.await;
            }
        })
        .detach();
    }

    /// Run a moderation action. The outcome is shown in chat and returned
    /// (Ok: what was done, Err: why it failed).
    pub fn moderate(&mut self, author: &crate::model::Author, action: platforms::users::ModAction, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let channel = self.channel_on(author.platform);
        let key = self.channels.iter().find(|c| c.key.platform == author.platform).map(|c| c.key.clone());
        let (user_id, who) = (author.id.clone(), author.display_name.to_string());
        cx.spawn(async move |this, cx| {
            let (Some(channel), Some(key)) = (channel, key) else { return Err("This chat has no channel on that platform".to_string()) };
            let act = action.clone();
            let res = crate::rt::run(async move { platforms::users::moderate(&channel, &user_id, &act).await }).await;
            let out = match &res {
                Ok(()) => Ok(action.describe(&who)),
                Err(err) => Err(format!("{err:#}")),
            };
            let _ = this.update(cx, |room, cx| {
                if let (Ok(()), platforms::users::ModAction::Delete(id)) = (&res, &action) {
                    room.mark_deleted(id);
                }
                let text = match &out {
                    Ok(t) => t.clone(),
                    Err(e) => format!("Moderation failed: {e}"),
                };
                room.push(Arc::new(ChatMessage::system(key, text)));
                cx.notify();
            });
            out
        })
    }

    /// Let someone back in or not, and say so in the chat.
    pub fn answer_unban(&mut self, channel: &ChannelKey, req: &platforms::moderation::UnbanRequest, approve: bool, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let (key, id, name) = (channel.clone(), req.id.clone(), req.name.clone());
        cx.spawn(async move |this, cx| {
            let out = match crate::rt::run(async move { platforms::moderation::answer_unban(&key, &id, approve).await }).await {
                Ok(()) if approve => Ok(format!("Unbanned {name}")),
                Ok(()) => Ok(format!("Denied {name}'s unban request")),
                Err(err) => Err(format!("Couldn't answer {name}'s unban request: {err:#}")),
            };
            let (Ok(text) | Err(text)) = out.clone();
            let _ = this.update(cx, |room, cx| room.note(text, cx));
            out
        })
    }

    /// The channels here that the account you chat as moderates.
    pub fn moderated(&self) -> Vec<Arc<ChannelState>> {
        self.channels.iter().filter(|c| c.i_moderate()).cloned().collect()
    }

    /// Turn a chat mode on or off for everyone. The chat itself says when it worked.
    pub fn set_mode(&mut self, key: &ChannelKey, mode: platforms::moderation::Mode, to: Option<u64>, cx: &mut Context<Self>) {
        let Some(state) = self.channels.iter().find(|c| &c.key == key).cloned() else { return };
        let before = state.modes.read().get(mode);
        // Shown at once, and put back if it's refused.
        state.modes.write().set(mode, to);
        cx.notify();
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let k = key.clone();
            if let Err(err) = crate::rt::run(async move { platforms::moderation::set_mode(&k, mode, to).await }).await {
                state.modes.write().set(mode, before);
                let _ = this.update(cx, |r, cx| r.note_in(key, format!("Couldn't change {}: {err:#}", mode.label().to_lowercase()), cx));
            }
        })
        .detach();
    }

    pub fn clear_for_everyone(&mut self, key: &ChannelKey, cx: &mut Context<Self>) {
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let k = key.clone();
            if let Err(err) = crate::rt::run(async move { platforms::moderation::clear_chat(&k).await }).await {
                let _ = this.update(cx, |r, cx| r.note_in(key, format!("Couldn't clear chat: {err:#}"), cx));
            }
        })
        .detach();
    }

    /// Change an emote in a channel's 7TV set. The live update shows it in chat.
    pub fn edit_emote(&mut self, change: EmoteChange, cx: &mut Context<Self>) {
        let Some(state) = self.channels.iter().find(|c| c.key == change.channel).cloned() else { return };
        let Some(set) = state.emotes.read().seventv_set_id.clone() else { return };
        cx.spawn(async move |this, cx| {
            let ch = change.clone();
            let res = crate::rt::run(async move {
                crate::emotes::edit::apply(set, ch.id, ch.name, ch.edit).await?;
                if !config::config().read().settings.seventv_live_updates {
                    let _ = crate::emotes::seventv::load_channel(state, crate::cache::From::Network).await;
                }
                Ok(())
            })
            .await;
            if let Err(err) = res {
                let _ = this.update(cx, |r, cx| r.note_in(change.channel, format!("7TV: couldn't change {}: {err:#}", change.name), cx));
            }
        })
        .detach();
    }

    fn note_in(&mut self, key: ChannelKey, text: String, cx: &mut Context<Self>) {
        self.push(Arc::new(ChatMessage::system(key, text)));
        cx.notify();
    }

    /// The messages a nuke would hit now. Moderators, the broadcaster and you are never among them.
    pub fn nuke_hits(&self, nuke: &platforms::moderation::Nuke, key: &ChannelKey) -> Vec<Arc<ChatMessage>> {
        use platforms::users::{ModAccess, Role};
        nuke.hits(self.messages.iter(), key, chrono::Local::now(), |a| {
            let role = Role::of(a);
            matches!(role, Role::Moderator | Role::Broadcaster | Role::Staff) || self.mod_access(a, role) != ModAccess::Allowed
        })
    }

    /// Delete every message it hits, or time out or ban everyone who sent one.
    pub fn nuke(&mut self, nuke: &platforms::moderation::Nuke, key: &ChannelKey, action: platforms::users::ModAction, cx: &mut Context<Self>) {
        use platforms::users::ModAction;
        let Some(channel) = self.channels.iter().find(|c| &c.key == key).map(|c| c.info()) else { return };
        let hits = self.nuke_hits(nuke, key);
        let deleting = matches!(action, ModAction::Delete(_));
        let targets = if deleting { hits } else { platforms::moderation::people(&hits) };
        if targets.is_empty() {
            return;
        }
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let act = action.clone();
            // A few at a time, so a big one neither takes long nor trips the platform's limits.
            let results: anyhow::Result<Vec<(String, anyhow::Result<()>)>> = crate::rt::run(async move {
                let all = futures::stream::iter(targets)
                    .map(|m| {
                        let (channel, action) = (channel.clone(), if deleting { ModAction::Delete(m.id.clone()) } else { act.clone() });
                        async move {
                            let user = m.author.as_ref().map(|a| a.id.clone()).unwrap_or_default();
                            (m.id.clone(), platforms::users::moderate(&channel, &user, &action).await)
                        }
                    })
                    .buffer_unordered(4)
                    .collect()
                    .await;
                Ok(all)
            })
            .await;
            let Ok(results) = results else { return };
            let done = results.iter().filter(|(_, r)| r.is_ok()).count();
            let failed = results.len() - done;
            let _ = this.update(cx, |r, cx| {
                if deleting {
                    for (id, _) in results.iter().filter(|(_, r)| r.is_ok()) {
                        r.mark_deleted(id);
                    }
                }
                let mut text = match action {
                    ModAction::Delete(_) => format!("Nuke: deleted {done} messages"),
                    ModAction::Timeout(s) => format!("Nuke: timed out {done} for {}", platforms::users::short_duration(s)),
                    _ => format!("Nuke: banned {done}"),
                };
                if let Some(err) = results.iter().find_map(|(_, r)| r.as_ref().err()) {
                    text += &format!("; {failed} failed: {err:#}");
                }
                r.note_in(key, text, cx);
            });
        })
        .detach();
    }

    fn mark_deleted(&mut self, id: &str) {
        if let Some(m) = self.messages.iter().find(|m| m.id == id) {
            m.deleted.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Every message here from one chatter, oldest first (for the user card).
    pub fn messages_by(&self, author: &crate::model::Author) -> Vec<Arc<ChatMessage>> {
        self.messages
            .iter()
            .filter(|m| {
                m.author.as_ref().is_some_and(|a| {
                    a.platform == author.platform && if author.id.is_empty() || a.id.is_empty() { a.login.eq_ignore_ascii_case(&author.login) } else { a.id == author.id }
                })
            })
            .cloned()
            .collect()
    }
}

#[derive(Default)]
struct OlderHistory {
    loading: bool,
    /// Channels with nothing older to load.
    done: std::collections::HashSet<ChannelKey>,
    /// The "start of the loaded chat" note was added.
    noted: bool,
}

/// Whether a message can be answered with a real reply from `platform`; otherwise its author is mentioned instead.
pub fn can_reply(msg: &ChatMessage, platform: Platform) -> bool {
    // Our own messages have a made-up id until the platform confirms them.
    matches!(platform, Platform::Twitch | Platform::Kick) && msg.channel.platform == platform && !msg.id.is_empty() && !msg.id.starts_with("local-")
}

/// What to send for `text`, typed as an answer to `target`.
fn say(text: String, target: Option<&ChatMessage>, platform: Platform) -> Outgoing {
    let Some(m) = target else { return Outgoing::Say { text, reply_to: None, reply: None } };
    let who = m.author.as_ref().map(|a| a.display_name.clone()).unwrap_or_default();
    if !can_reply(m, platform) {
        let mention = format!("@{who}");
        let plain = who.is_empty() || text.starts_with('/') || text.to_lowercase().starts_with(&mention.to_lowercase());
        return Outgoing::Say { text: if plain { text } else { format!("{mention} {text}") }, reply_to: None, reply: None };
    }
    let reply = crate::model::ReplyRef {
        author: who,
        text: m.plain_text.clone().into(),
        parent_id: Some(m.id.clone()),
        thread_id: m.reply.as_ref().and_then(|r| r.thread_id.clone()).or_else(|| Some(m.id.clone())),
    };
    Outgoing::Say { text, reply_to: Some(m.id.clone()), reply: Some(reply) }
}

#[cfg(test)]
mod reply_tests {
    use super::*;

    fn message(platform: Platform, id: &str) -> ChatMessage {
        let key = crate::model::ChannelKey { platform, id: "1".into() };
        let author = crate::model::Author { platform, id: "2".into(), login: "bob".into(), display_name: "Bob".into(), color: None, badges: Vec::new(), paint: None };
        let reply = crate::model::ReplyRef { author: "Ann".into(), text: "hi".into(), parent_id: Some("p".into()), thread_id: Some("root".into()) };
        ChatMessage { id: id.into(), author: Some(author), reply: Some(reply), ..ChatMessage::system(key, "hello") }
    }

    #[test]
    fn answers_in_the_thread() {
        let Outgoing::Say { text, reply_to, reply } = say("yo".into(), Some(&message(Platform::Twitch, "m1")), Platform::Twitch) else { panic!() };
        assert_eq!((text.as_str(), reply_to.as_deref(), reply.unwrap().thread_id.as_deref()), ("yo", Some("m1"), Some("root")));
    }

    #[test]
    fn mentions_where_it_cannot_reply() {
        let sent = |text: &str, m: &ChatMessage, p| match say(text.into(), Some(m), p) {
            Outgoing::Say { text, reply_to: None, reply: None } => text,
            _ => panic!("sent as a reply"),
        };
        assert_eq!(sent("yo", &message(Platform::Kick, "m1"), Platform::Twitch), "@Bob yo");
        assert_eq!(sent("yo", &message(Platform::YouTube, "m1"), Platform::YouTube), "@Bob yo");
        assert_eq!(sent("@bob yo", &message(Platform::Twitch, "local-5"), Platform::Twitch), "@bob yo");
    }
}
