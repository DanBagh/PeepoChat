//! The main window: custom title bar, sidebar of rooms, one or more chat
//! panes side by side, and overlays.

pub mod add_channel;
pub mod autoscroll;
pub mod banners;
pub mod chatters;
pub mod embed;
pub mod emote_edit;
pub mod mentions;
pub mod message;
pub mod mod_panel;
pub mod msg_menu;
pub mod pane;
pub mod place;
#[cfg(windows)]
pub mod pointer;
pub mod points_panel;
pub mod popup;
pub mod room;
pub mod scrollbar;
pub mod select;
pub mod settings;
pub mod splits;
pub mod theme_editor;
pub mod theme;
#[cfg_attr(target_family = "wasm", path = "../web/uploads.rs")]
pub mod uploads;
pub mod usercard;
pub mod widgets;

use std::time::Duration;

use crate::rt::Instant;

use futures::StreamExt;
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::Focusable;
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, div, prelude::*, px,
};

use crate::config::{self, RoomSort, SavedRoom};
use crate::model::Platform;
use crate::model::ChannelInfo;
use add_channel::{AddChannel, AddChannelEvent};
use pane::{DraggedMentions, DraggedRoom, DropSide, Pane, PaneEvent};
use splits::Slot;
use room::Room;
use settings::{Page as SettingsPage, SettingsEvent, SettingsPanel};
use theme::*;
use widgets::{TooltipContent, TooltipView, icon, icon_button, platform_glyph};

/// Set while a split divider is being dragged (so panes don't show drop zones).
pub static RESIZING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Narrowest a split can be resized to.
const MIN_PANE: f32 = 180.0;
/// Lowest a stacked split can be resized to.
const MIN_STACKED: f32 = 140.0;

/// Drag payload for a split divider: the index of the column on its left.
struct DividerDrag(usize);

/// The same for the line between two stacked splits: the index of the upper one.
struct StackDrag(usize);

/// Invisible drag preview.
struct NoPreview;
impl Render for NoPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Size of the button that shows and hides the sidebar.
const SIDEBAR_BUTTON: f32 = 32.;
/// The sidebar button is as tall as the message box but narrow.
const SIDEBAR_BUTTON_W: f32 = 20.;

/// Below this pane width a pane drops secondary details.
const NARROW_PANE: f32 = 440.0;

/// The sidebar as its own view: chat traffic and emote animation in the panes
/// then never rebuild it. It re-renders when the workspace notifies.
struct SidebarView {
    ws: WeakEntity<Workspace>,
}

impl Render for SidebarView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ws.update(cx, |ws, cx| ws.render_sidebar(cx)).unwrap_or_else(|_| div().into_any_element())
    }
}

/// The 7TV paints the sidebar shows, and whether the pictures some are made of have loaded.
fn sidebar_paints(rooms: &[Entity<Room>], cx: &App) -> Vec<Option<(String, bool)>> {
    let of = |key: &crate::model::ChannelKey| {
        crate::emotes::owner_paint(key).map(|p| {
            let ready = match &p.kind {
                crate::model::PaintKind::Image { url } if !url.is_empty() => crate::images::colour_stops(url).is_some(),
                _ => true,
            };
            (p.id.clone(), ready)
        })
    };
    rooms.iter().flat_map(|r| r.read(cx).channels.iter().map(|c| of(&c.key)).collect::<Vec<_>>()).collect()
}

/// What the sidebar and menus show of a room; the workspace redraws only
/// when this changes, not on every chat message.
fn sidebar_fingerprint(r: &Room) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    r.name.hash(&mut h);
    r.pinned.hash(&mut h);
    r.live_alert.hash(&mut h);
    r.folder.hash(&mut h);
    (r.unread > 0).hash(&mut h);
    r.unread_mention.hash(&mut h);
    r.detecting.hash(&mut h);
    r.suggestions.len().hash(&mut h);
    for ch in &r.channels {
        let i = ch.info.read();
        i.id.hash(&mut h);
        i.display_name.hash(&mut h);
        i.avatar_url.hash(&mut h);
        i.live.as_ref().map(|lv| lv.viewers).hash(&mut h);
    }
    h.finish()
}

pub struct Workspace {
    sidebar: Entity<SidebarView>,
    /// Last sidebar fingerprint of each room.
    room_fps: std::collections::HashMap<gpui_kit::EntityId, u64>,
    /// 7TV paints last drawn in the sidebar.
    sidebar_paints: Vec<Option<(String, bool)>>,
    rooms: Vec<Entity<Room>>,
    panes: Vec<(Entity<Pane>, Subscription)>,
    focused: usize,
    /// The unpinned split last used, where picked chats go while a pinned one has the focus.
    last_open: Option<WeakEntity<Pane>>,
    window: gpui_kit::AnyWindowHandle,
    add_dialog: Option<(Entity<AddChannel>, Subscription)>,
    /// The settings window, while open.
    settings: Option<(gpui_kit::WeakEntity<SettingsPanel>, gpui_kit::AnyWindowHandle, Subscription)>,
    /// The browser has one window, so Settings opens inside it instead.
    #[cfg(target_family = "wasm")]
    settings_overlay: Option<(Entity<SettingsPanel>, Subscription)>,
    /// Settings asked for, opened at the next render (which has the window).
    #[cfg(target_family = "wasm")]
    settings_request: Option<(SettingsPage, Option<Platform>)>,
    /// The browser has one window, so a user card opens inside it: the card,
    /// where it was asked for (window coordinates), and its close subscription.
    #[cfg(target_family = "wasm")]
    card_overlay: Option<(Entity<usercard::UserCard>, gpui_kit::Point<gpui_kit::Pixels>, gpui_kit::Size<gpui_kit::Pixels>, Subscription)>,
    /// Chats popped out into windows of their own.
    popouts: Vec<(WeakEntity<Room>, gpui_kit::AnyWindowHandle, Subscription)>,
    /// Layout being renamed: (index, name input).
    renaming: Option<(Rename, Entity<InputState>, Subscription)>,
    /// Channel search popup input.
    search: Option<(Entity<InputState>, Subscription)>,
    /// Open sidebar menu and where it was opened.
    menu: Option<(SideMenu, gpui_kit::Point<gpui_kit::Pixels>, gpui_kit::Anchor)>,
    /// The menu or dialog on screen in a pop-up.
    shown_popup: Option<WsPopup>,
    /// Sidebar width currently on screen, and the slide in progress (start, from, to).
    sidebar_shown: f32,
    sidebar_anim: Option<(crate::rt::Instant, f32, f32)>,
    /// The Mentions page, shown in place of the chats while open.
    mentions_page: Option<(Entity<mentions::MentionsPage>, Subscription)>,
    /// Mentions store version last drawn (sidebar badge).
    mention_version: u64,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Repaint when background work finishes (images, previews, emotes).
        let mut redraw_rx = crate::rt::install_redraw_channel();
        // Only the chats (and popups) are redrawn, not the sidebar, plus any
        // view that painted an image which was still downloading.
        let redraw = cx.spawn(async move |this, cx| {
            while redraw_rx.next().await.is_some() {
                while redraw_rx.try_recv().is_ok() {}
                let res = this.update(cx, |this, cx| {
                    for id in crate::images::take_waiting_views() {
                        App::notify(cx, id);
                    }
                    this.notify_content(cx);
                    let paints = sidebar_paints(&this.rooms, cx);
                    if paints != this.sidebar_paints {
                        this.sidebar_paints = paints;
                        cx.notify();
                    }
                });
                if res.is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(16)).await;
            }
        });

        // Shared animation clock: redraw only the views whose animated emotes
        // reached their next frame, at most 40 times a second, plus live reload
        // of the active theme file.
        let ticker = cx.spawn_in(window, async move |this, cx| {
            let mut tick: u32 = 0;
            let mut last_frame = Instant::now();
            loop {
                cx.background_executor().timer(Duration::from_millis(10)).await;
                tick = tick.wrapping_add(1);
                // Never faster than 40fps, the old fixed rate.
                let due = if last_frame.elapsed() >= Duration::from_millis(25) { crate::images::take_due_views() } else { Vec::new() };
                if !due.is_empty() {
                    last_frame = Instant::now();
                }
                // Whispers and AutoMod from Twitch, and which channels to watch for AutoMod.
                let events = crate::platforms::eventsub::drain();
                if !events.is_empty() || tick % 500 == 0 {
                    let res = this.update(cx, |this, cx| {
                        if tick % 500 == 0 {
                            let ids = this.rooms.iter().flat_map(|r| r.read(cx).channels.iter().filter(|c| c.key.platform == Platform::Twitch).map(|c| c.key.id.clone()).collect::<Vec<_>>()).collect();
                            crate::platforms::eventsub::set_channels(ids);
                        }
                        if !events.is_empty() {
                            this.handle_eventsub(events, cx);
                        }
                    });
                    if res.is_err() {
                        break;
                    }
                }
                let clicked = crate::notify::clicked();
                let show = crate::background::take_show();
                if show || !clicked.is_empty() {
                    let res = this.update_in(cx, |this, window, cx| {
                        crate::background::show(window, cx);
                        for target in clicked {
                            this.open_target(target, cx);
                        }
                    });
                    if res.is_err() {
                        break;
                    }
                }
                if crate::background::take_quit() {
                    let _ = this.update(cx, |_, cx| cx.quit());
                    break;
                }
                if tick % 100 == 0 {
                    place::save();
                }
                let reload = tick % 100 == 0 && theme::poll_reload();
                if !due.is_empty() || reload {
                    let res = this.update(cx, |_, cx| {
                        for id in due {
                            App::notify(cx, id);
                        }
                        if reload {
                            theme::sync_kit(cx);
                            cx.refresh_windows();
                        }
                    });
                    if res.is_err() {
                        break;
                    }
                }
            }
        });

        crate::rt::spawn(crate::emotes::load_globals());
        #[cfg(not(target_family = "wasm"))]
        crate::rt::spawn(async {
            crate::rt::sleep(Duration::from_secs(60)).await;
            let _ = crate::rt::spawn_blocking(crate::cache::tidy).await;
        });
        crate::emotes::edit::start();
        crate::platforms::eventsub::restart();

        // Connections don't survive the computer sleeping, but can look alive for minutes after.
        let waker = cx.spawn(async move |this, cx| {
            const EVERY: Duration = Duration::from_secs(5);
            let mut last = crate::rt::SystemTime::now();
            loop {
                cx.background_executor().timer(EVERY).await;
                let now = crate::rt::SystemTime::now();
                let slept = crate::rt::slept(std::mem::replace(&mut last, now), now, EVERY);
                if slept && this.update(cx, |this, cx| this.woke(cx)).is_err() {
                    break;
                }
            }
        });

        // Follow the OS light/dark setting when the theme is "System".
        let appearance_dark = |w: &Window| matches!(w.appearance(), gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark);
        if theme::set_system_dark(appearance_dark(window)) {
            theme::sync_kit(cx);
        }
        let appearance_sub = window.observe_window_appearance(move |window, cx| {
            if theme::set_system_dark(appearance_dark(window)) {
                theme::sync_kit(cx);
                cx.refresh_windows();
            }
        });

        window.on_window_should_close(cx, crate::background::may_close);
        if crate::background::started_hidden() {
            window.defer(cx, |window, cx| {
                if !crate::background::hide(window, cx) {
                    window.activate_window();
                }
            });
        }

        place::remember(window, cx);
        let (saved, saved_panes, saved_mentions, saved_pins, saved_slots) = {
            let cfg = config::config().read();
            (cfg.rooms.clone(), cfg.settings.panes.clone(), cfg.settings.pane_mentions, cfg.settings.pane_pinned.clone(), slots_from(&cfg.settings.pane_weights, &cfg.settings.pane_heights, &cfg.settings.pane_below))
        };
        let ws = cx.entity();
        let sidebar = cx.new(|cx| {
            cx.observe(&ws, |_, _, cx| cx.notify()).detach();
            SidebarView { ws: ws.downgrade() }
        });
        let mut this = Self {
            sidebar,
            room_fps: std::collections::HashMap::new(),
            sidebar_paints: Vec::new(),
            rooms: Vec::new(),
            panes: Vec::new(),
            focused: 0,
            last_open: None,
            window: window.window_handle(),
            add_dialog: None,
            shown_popup: None,
            settings: None,
            #[cfg(target_family = "wasm")]
            settings_overlay: None,
            #[cfg(target_family = "wasm")]
            settings_request: None,
            #[cfg(target_family = "wasm")]
            card_overlay: None,
            popouts: Vec::new(),
            renaming: None,
            search: None,
            menu: None,
            sidebar_shown: if config::config().read().settings.sidebar_expanded { bar_size() } else { 0. },
            sidebar_anim: None,
            mentions_page: None,
            mention_version: crate::mentions::version(),
            _subs: vec![
                appearance_sub,
                cx.observe_window_activation(window, |_, window, cx| {
                    if !window.is_window_active() {
                        popup::owner_deactivated(cx);
                    }
                }),
                cx.observe_window_bounds(window, |_, window, cx| place::remember(window, cx)),
            ],
            _tasks: vec![redraw, ticker, waker],
        };
        for (i, room) in saved.into_iter().enumerate() {
            let room = cx.new(|cx| {
                let mut r = Room::new(room, cx);
                // Look for channels on other platforms, staggered so startup stays light.
                r.detect_sisters(Duration::from_secs(8 + 4 * i as u64), cx);
                r
            });
            this.observe_room(&room, cx);
            this.rooms.push(room);
        }
        let mut layout: Vec<Shown> = saved_panes.into_iter().filter_map(|i| this.rooms.get(i).cloned().map(Shown::Chat)).collect();
        if let Some(at) = saved_mentions.filter(|_| !this.rooms.is_empty()) {
            layout.insert(at.min(layout.len()), Shown::Mentions);
        }
        if layout.is_empty() {
            match this.rooms.first().cloned() {
                Some(room) => layout.push(Shown::Chat(room)),
                None => _ = this.add_pane(None, 0, DropSide::Right, window, cx),
            }
        }
        for what in layout {
            this.append_pane(what, window, cx);
        }
        if saved_slots.len() == this.panes.len() {
            this.set_slots(&saved_slots, cx);
            this.set_pins(&saved_pins, cx);
        }
        this.sync_active(cx);

        theme::set_zoom(config::config().read().settings.zoom);

        // Developer hooks for screenshots / manual testing without clicking.
        if let Ok(q) = std::env::var("PEEPOCHAT_DEV_ADD") {
            this.open_add_dialog(None, window, cx);
            if let Some((dialog, _)) = &this.add_dialog {
                dialog.update(cx, |d, cx| d.prefill_and_search(&q, window, cx));
            }
        } else if std::env::var("PEEPOCHAT_DEV_SETTINGS").is_ok() {
            this.open_settings(SettingsPage::Accounts, None, cx);
        } else if let Ok(q) = std::env::var("PEEPOCHAT_DEV_SEARCH") {
            // Wait for some chat to arrive, then search the last split.
            let last = this.panes.last().map(|(p, _)| p.downgrade());
            window.spawn(cx, async move |cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(20)).await;
                let _ = cx.update(|window, cx| {
                    if let Some(p) = last.and_then(|p| p.upgrade()) {
                        p.update(cx, |p, cx| p.dev_search(&q, window, cx));
                    }
                });
            })
            .detach();
        }
        this
    }

    /// Redraw the workspace when something the sidebar shows changes in a room.
    fn observe_room(&mut self, room: &Entity<Room>, cx: &mut Context<Self>) {
        self.room_fps.insert(room.entity_id(), sidebar_fingerprint(room.read(cx)));
        self._subs.push(cx.observe(room, |this, room, cx| {
            let fp = sidebar_fingerprint(room.read(cx));
            let mut redraw = this.room_fps.insert(room.entity_id(), fp) != Some(fp);
            // A new mention: update the sidebar badge and the open Mentions page.
            let mv = crate::mentions::version();
            if mv != this.mention_version {
                this.mention_version = mv;
                redraw = true;
                for page in this.mention_pages(cx) {
                    page.update(cx, |pg, cx| {
                        // Seen right away, so an open list doesn't leave a count on the button.
                        pg.refresh(false);
                        cx.notify();
                    });
                }
                this.mention_version = crate::mentions::version();
            }
            if redraw {
                cx.notify();
            }
        }));
    }

    /// Redraw the chats and popups (not the sidebar), e.g. after link previews load.
    fn notify_content(&self, cx: &mut App) {
        for (pane, _) in &self.panes {
            pane.update(cx, |_, cx| cx.notify());
        }
    }

    // -----------------------------------------------------------------------
    // Panes
    // -----------------------------------------------------------------------

    fn slots(&self, cx: &App) -> Vec<Slot> {
        self.panes.iter().map(|(p, _)| p.read(cx).slot).collect()
    }

    fn set_slots(&self, slots: &[Slot], cx: &mut App) {
        for ((pane, _), slot) in self.panes.iter().zip(slots) {
            pane.update(cx, |p, _| p.slot = *slot);
        }
    }

    /// Open a split on a side of split `target`, and return where it is in the list.
    fn add_pane(&mut self, room: Option<Entity<Room>>, target: usize, side: DropSide, window: &mut Window, cx: &mut Context<Self>) -> usize {
        let pane = cx.new(|cx| Pane::new(room, window, cx));
        let sub = cx.subscribe_in(&pane, window, |this, pane, ev: &PaneEvent, window, cx| {
            let Some(ix) = this.panes.iter().position(|(p, _)| p == pane) else { return };
            match ev {
                // Typing and picking a chat stay with the chat you were in.
                PaneEvent::Focus if pane.read(cx).mentions.is_some() && this.panes.len() > 1 => {}
                PaneEvent::Focus => {
                    this.focused = ix;
                    this.remember_open(cx);
                }
                PaneEvent::Drop { room, side } => this.drop_room(*room, ix, *side, window, cx),
                PaneEvent::DropMentions(side) => this.drop_mentions(ix, *side, window, cx),
                PaneEvent::SignInAgain(platform) => this.open_settings(SettingsPage::Accounts, Some(*platform), cx),
                PaneEvent::Pin => {
                    pane.update(cx, |p, cx| {
                        p.pinned = !p.pinned;
                        cx.notify();
                    });
                    this.persist(cx);
                }
                PaneEvent::SignIn(at) => {
                    this.menu = None;
                    this.open_menu(SideMenu::Account, *at, gpui_kit::Anchor::BottomLeft, cx);
                }
                PaneEvent::Close => this.close_pane(ix, cx),
                PaneEvent::Show(room_ix) => {
                    this.focused = ix;
                    this.show_room(*room_ix, cx);
                }
                PaneEvent::AddChannel => {
                    this.focused = ix;
                    this.open_add_dialog(None, window, cx);
                }
            }
            cx.notify();
        });
        let mut slots = self.slots(cx);
        let at = splits::insert(&mut slots, target, side);
        self.panes.insert(at, (pane, sub));
        self.set_slots(&slots, cx);
        at
    }

    /// Open a split after the others.
    fn append_pane(&mut self, what: Shown, window: &mut Window, cx: &mut Context<Self>) {
        let end = self.panes.len();
        match what {
            Shown::Chat(room) => _ = self.add_pane(Some(room), end, DropSide::Right, window, cx),
            Shown::Mentions => {
                let at = self.add_pane(None, end, DropSide::Right, window, cx);
                let page = self.new_mentions_split(cx);
                self.panes[at].0.update(cx, |p, cx| p.set_mentions(page, cx));
            }
        }
    }

    /// A Mentions page for a split.
    fn new_mentions_split(&mut self, cx: &mut Context<Self>) -> (Entity<mentions::MentionsPage>, Subscription) {
        let page = cx.new(mentions::MentionsPage::new);
        let sub = cx.subscribe(&page, |this, _, ev: &mentions::MentionsEvent, cx| match ev {
            mentions::MentionsEvent::Close => {
                if let Some(ix) = this.mentions_split(cx) {
                    this.close_pane(ix, cx);
                    cx.notify();
                }
            }
            mentions::MentionsEvent::Jump(m) => this.jump_to_mention(m, cx),
        });
        (page, sub)
    }

    /// The split showing Mentions, if one does.
    fn mentions_split(&self, cx: &App) -> Option<usize> {
        self.panes.iter().position(|(p, _)| p.read(cx).mentions.is_some())
    }

    /// Every open Mentions page: the one over the chats, and the one in a split.
    fn mention_pages(&self, cx: &App) -> Vec<Entity<mentions::MentionsPage>> {
        let split = self.panes.iter().filter_map(|(p, _)| p.read(cx).mentions.as_ref().map(|m| m.0.clone()));
        self.mentions_page.iter().map(|m| m.0.clone()).chain(split).collect()
    }

    fn take_pane(&mut self, ix: usize, cx: &mut Context<Self>) {
        let mut slots = self.slots(cx);
        splits::remove(&mut slots, ix);
        drop(self.panes.remove(ix));
        self.set_slots(&slots, cx);
    }

    fn close_pane(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.panes.len() <= 1 || ix >= self.panes.len() {
            return;
        }
        self.take_pane(ix, cx);
        if ix < self.focused {
            self.focused -= 1;
        }
        self.focused = self.focused.min(self.panes.len() - 1);
        self.sync_active(cx);
        self.persist(cx);
    }

    /// Put whispers in the chat you're looking at, and held AutoMod messages in their channel's chat.
    fn handle_eventsub(&mut self, events: Vec<crate::platforms::eventsub::Event>, cx: &mut Context<Self>) {
        use crate::model::{Author, ChannelKey, ChatMessage, MessageKind, Segment, rgba_u32};
        use crate::platforms::eventsub::Event;
        let message = |key: ChannelKey, id: String, author: Author, text: String, header: String, accent: u32, mention: bool| ChatMessage {
            id,
            channel: key,
            received_at: chrono::Local::now(),
            author: Some(author),
            segments: vec![Segment::Text(text.clone().into())],
            kind: MessageKind::Event { accent: rgba_u32(accent) },
            reply: None,
            system_text: Some(header.into()),
            mentions_me: mention,
            plain_text: text,
            deleted: std::sync::atomic::AtomicBool::new(false),
            historical: false,
        };
        let author = |id: String, login: String, name: String| Author {
            platform: Platform::Twitch,
            id,
            display_name: if name.is_empty() { login.clone().into() } else { name.into() },
            login,
            color: None,
            badges: Vec::new(),
            paint: None,
        };
        for ev in events {
            match ev {
                Event::Whisper { incoming, other_id, other_login, other_name, text } => {
                    let shown = if other_name.is_empty() { other_login.clone() } else { other_name.clone() };
                    let room = self.panes.get(self.focused).and_then(|(p, _)| p.read(cx).room.clone()).or_else(|| self.rooms.first().cloned());
                    let Some(room) = room else { continue };
                    let Some(key) = room.read(cx).channels.iter().find(|c| c.key.platform == Platform::Twitch).or(room.read(cx).channels.first()).map(|c| c.key.clone()) else { continue };
                    let (who, header) = if incoming {
                        (author(other_id, other_login.clone(), other_name), format!("Whisper · reply with /w {other_login}"))
                    } else {
                        let me = config::account(Platform::Twitch);
                        (author(me.as_ref().map(|a| a.user_id.clone()).unwrap_or_default(), me.as_ref().map(|a| a.login.clone()).unwrap_or_default(), me.map(|a| a.display_name).unwrap_or_default()), format!("Whisper to {shown}"))
                    };
                    let chat = key.clone();
                    let msg = message(key, String::new(), who, text.clone(), header, 0xA970FFFF, incoming);
                    room.update(cx, |r, cx| r.push_local(msg, cx));
                    if incoming && !in_front(cx) && !crate::streamer::active() {
                        crate::notify::whisper(&shown, &text, chat);
                    }
                }
                Event::AutomodHold { broadcaster_id, message_id, user_id, user_login, user_name, text, reason } => {
                    let key = ChannelKey::new(Platform::Twitch, broadcaster_id);
                    let Some(room) = self.rooms.iter().find(|r| r.read(cx).channels.iter().any(|c| c.key == key)).cloned() else { continue };
                    let msg = message(key, format!("automod:{message_id}"), author(user_id, user_login, user_name), text, format!("AutoMod held this message for {reason}. Only moderators can see it."), 0xF5A524FF, false);
                    room.update(cx, |r, cx| r.push_local(msg, cx));
                }
                Event::AutomodUpdate { .. } => cx.refresh_windows(),
            }
        }
    }

    /// Open a chat in a window of its own (or bring that window forward).
    fn pop_out(&mut self, room_ix: usize, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        if self.focus_popout(&room, cx) {
            return;
        }
        // One chat can't scroll in two places at once, so it leaves the main window.
        for (p, _) in &self.panes {
            if p.read(cx).room.as_ref() == Some(&room) {
                p.update(cx, |p, cx| p.set_room(None, cx));
            }
        }
        let name = room.read(cx).name.clone();
        let (bounds, display_id) = place::centered(gpui_kit::size(px(420.), px(720.)), cx);
        let options = gpui_kit::WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            window_min_size: Some(gpui_kit::size(px(260.), px(240.))),
            titlebar: Some(gpui_kit::TitlebarOptions { title: Some(format!("{name} - PeepoChat").into()), ..TitleBar::title_bar_options() }),
            ..TitleBar::window_options()
        };
        let weak = room.downgrade();
        let title: SharedString = name.into();
        let task = gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| {
                let pane = cx.new(|cx| {
                    let mut p = Pane::new(Some(room.clone()), window, cx);
                    p.focused = true;
                    p
                });
                Popout { pane, title }
            })
        });
        cx.spawn(async move |this, cx| {
            let Ok((handle, view)) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                let sub = cx.observe_release(&view, move |this, _, cx| {
                    this.popouts.retain(|(_, h, _)| *h != handle);
                    this.sync_active(cx);
                    cx.notify();
                });
                let pane = view.read(cx).pane.clone();
                cx.subscribe(&pane, |this, _, ev: &PaneEvent, cx| {
                    if let PaneEvent::SignInAgain(platform) = ev {
                        this.open_settings(SettingsPage::Accounts, Some(*platform), cx);
                    }
                })
                .detach();
                this.popouts.push((weak, handle, sub));
                this.sync_active(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Bring forward the window a chat is popped out into, if it is.
    fn focus_popout(&self, room: &Entity<Room>, cx: &mut App) -> bool {
        let Some((_, handle, _)) = self.popouts.iter().find(|(r, _, _)| r.upgrade().as_ref() == Some(room)) else { return false };
        handle.update(cx, |_, window, _| window.activate_window()).is_ok()
    }

    /// The computer was asleep: connect everything again.
    fn woke(&mut self, cx: &mut Context<Self>) {
        log::info!("back from sleep, reconnecting");
        crate::platforms::eventsub::restart();
        for room in self.rooms.clone() {
            room.update(cx, |r, cx| r.reconnect(cx));
        }
    }

    /// Whether a picked chat may replace what's in split `ix`.
    fn is_open(&self, ix: usize, cx: &App) -> bool {
        self.panes.get(ix).is_some_and(|(p, _)| {
            let p = p.read(cx);
            !p.pinned && p.mentions.is_none()
        })
    }

    fn remember_open(&mut self, cx: &App) {
        if self.is_open(self.focused, cx) {
            self.last_open = Some(self.panes[self.focused].0.downgrade());
        }
    }

    /// The split a picked chat goes in: the one you're in, or another that isn't pinned. None if they all are.
    fn open_split(&self, cx: &App) -> Option<usize> {
        let last = self.last_open.as_ref().and_then(|l| self.panes.iter().position(|(p, _)| p == l));
        let nearest = (0..self.panes.len()).filter(|i| self.is_open(*i, cx)).min_by_key(|i| i.abs_diff(self.focused));
        // Mentions gives way when there's nothing else.
        let only = (self.panes.len() == 1 && !self.panes[0].0.read(cx).pinned).then_some(0);
        Some(self.focused).filter(|i| self.is_open(*i, cx)).or(last.filter(|i| self.is_open(*i, cx))).or(nearest).or(only)
    }

    fn pins(&self, cx: &App) -> Vec<usize> {
        let kept = self.panes.iter().map(|(p, _)| p.read(cx)).filter(|p| p.mentions.is_some() || p.room.as_ref().is_some_and(|r| self.room_ix(r).is_some()));
        kept.enumerate().filter(|(_, p)| p.pinned).map(|(i, _)| i).collect()
    }

    fn set_pins(&self, pins: &[usize], cx: &mut App) {
        for (i, (pane, _)) in self.panes.iter().enumerate() {
            pane.update(cx, |p, _| p.pinned = pins.contains(&i) && p.room.is_some());
        }
    }

    /// Show a room in the focused pane, or focus the pane already showing it. Pinned panes keep their chat.
    fn show_room(&mut self, room_ix: usize, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        if self.focus_popout(&room, cx) {
            return;
        }
        // Picking a chat leaves the Mentions page.
        self.mentions_page = None;
        if let Some(i) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            self.focused = i;
        } else if let Some(ix) = self.open_split(cx) {
            self.focused = ix;
            self.panes[ix].0.update(cx, |p, cx| p.set_room(Some(room), cx));
        } else {
            // Every split is pinned: it gets one of its own.
            let (window, this) = (self.window, cx.entity());
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| {
                        if let Some(ix) = this.room_ix(&room) {
                            this.show_room_in_split(ix, DropSide::Right, window, cx);
                        }
                    })
                });
            });
            return;
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Open a room in a new pane beside or below the focused one.
    fn show_room_in_split(&mut self, room_ix: usize, side: DropSide, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        // Picking a chat leaves the Mentions page.
        self.mentions_page = None;
        if let Some(i) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            self.focused = i;
        } else {
            self.focused = self.add_pane(Some(room), self.focused, side, window, cx);
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// A chat was dragged onto pane `target`: open it beside, above, below, or in that pane.
    /// A chat already open elsewhere moves, so splits can be rearranged.
    fn drop_room(&mut self, room_ix: usize, mut target: usize, side: DropSide, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        let mut pinned = false;
        if let Some(existing) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            pinned = self.panes[existing].0.read(cx).pinned;
            match self.lift_pane(existing, target, side, cx) {
                Some(t) => target = t,
                None => return,
            }
        }
        if side == DropSide::Center {
            if let Some((pane, _)) = self.panes.get(target) {
                pane.update(cx, |p, cx| p.set_room(Some(room), cx));
            }
            self.focused = target;
        } else {
            self.focused = self.add_pane(Some(room), target, side, window, cx);
        }
        if pinned {
            self.panes[self.focused].0.update(cx, |p, _| p.pinned = true);
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Take out the split being moved, and return where `target` is now. None if the move changes nothing.
    fn lift_pane(&mut self, existing: usize, target: usize, side: DropSide, cx: &mut Context<Self>) -> Option<usize> {
        let column = splits::column_of(&self.slots(cx), existing);
        // Dropped on itself, only leaving a stack means something.
        if self.panes.len() == 1 || (existing == target && (column.len() == 1 || !matches!(side, DropSide::Left | DropSide::Right))) {
            return None;
        }
        self.take_pane(existing, cx);
        Some(if existing == target {
            column.start
        } else if existing < target {
            target - 1
        } else {
            target
        })
    }

    /// Mentions was dragged onto pane `target`: it gets a split like a chat would, or moves there.
    fn drop_mentions(&mut self, mut target: usize, side: DropSide, window: &mut Window, cx: &mut Context<Self>) {
        let chat = self.panes.get(self.focused).map(|(p, _)| p.clone());
        let mut page = None;
        if let Some(existing) = self.mentions_split(cx) {
            let pane = self.panes[existing].0.clone();
            match self.lift_pane(existing, target, side, cx) {
                Some(t) => target = t,
                None => return,
            }
            page = pane.update(cx, |p, _| p.mentions.take());
        }
        let page = match page {
            Some(page) => page,
            None => self.new_mentions_split(cx),
        };
        let at = if side == DropSide::Center { target } else { self.add_pane(None, target, side, window, cx) };
        if let Some((pane, _)) = self.panes.get(at) {
            pane.update(cx, |p, cx| p.set_mentions(page, cx));
        }
        // The chat you were in keeps the focus.
        self.focused = self.panes.iter().position(|(p, _)| Some(p) == chat.as_ref()).unwrap_or(at);
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Rooms visible in any pane count as read.
    fn sync_active(&mut self, cx: &mut Context<Self>) {
        // Mentions only has the focus when there's nothing else.
        if self.mentions_split(cx) == Some(self.focused) {
            self.focused = (0..self.panes.len()).filter(|i| *i != self.focused).min_by_key(|i| i.abs_diff(self.focused)).unwrap_or(self.focused);
        }
        self.remember_open(cx);
        let mut visible: Vec<Entity<Room>> = self.panes.iter().filter_map(|(p, _)| p.read(cx).room.clone()).collect();
        visible.extend(self.popouts.iter().filter_map(|(r, _, _)| r.upgrade()));
        for room in &self.rooms {
            let on = visible.contains(room);
            room.update(cx, |r, cx| {
                if on && !std::mem::replace(&mut r.is_active, on) {
                    r.translate_recent(cx);
                }
                r.is_active = on;
                if on {
                    r.mark_read();
                }
            });
        }
    }

    fn room_ix(&self, room: &Entity<Room>) -> Option<usize> {
        self.rooms.iter().position(|r| r == room)
    }

    // -----------------------------------------------------------------------
    // Rooms
    // -----------------------------------------------------------------------

    pub fn persist(&self, cx: &App) {
        let rooms: Vec<SavedRoom> = self.rooms.iter().map(|r| r.read(cx).to_saved()).collect();
        let (shown, slots) = self.arrangement(cx);
        let mentions = shown.iter().position(|s| matches!(s, Shown::Mentions));
        let pins = self.pins(cx);
        let panes = shown.iter().filter_map(|s| s.room().and_then(|r| self.room_ix(r))).collect();
        {
            let mut cfg = config::config().write();
            cfg.rooms = rooms;
            cfg.settings.panes = panes;
            cfg.settings.pane_mentions = mentions;
            cfg.settings.pane_pinned = pins;
            (cfg.settings.pane_weights, cfg.settings.pane_heights, cfg.settings.pane_below) = slots_apart(&slots);
        }
        config::save();
    }

    /// Move the divider right of column `i` to `x` (px from the left of the columns).
    fn resize(&mut self, i: usize, x: f32, width: f32, cx: &mut Context<Self>) {
        let mut slots = self.slots(cx);
        let columns = splits::columns(&slots);
        let shares: Vec<f32> = columns.iter().map(|c| slots[c.start].width).collect();
        let Some((a, b)) = splits::resize(&shares, i, x, width, MIN_PANE) else { return };
        slots[columns[i].start].width = a;
        slots[columns[i + 1].start].width = b;
        self.set_slots(&slots, cx);
        cx.notify();
    }

    /// Move the line below split `i` to `y` (px from the top of its column).
    fn resize_stacked(&mut self, i: usize, y: f32, height: f32, cx: &mut Context<Self>) {
        let mut slots = self.slots(cx);
        let column = splits::column_of(&slots, i);
        let shares: Vec<f32> = slots[column.clone()].iter().map(|s| s.height).collect();
        let Some((a, b)) = splits::resize(&shares, i - column.start, y, height, MIN_STACKED) else { return };
        slots[i].height = a;
        slots[i + 1].height = b;
        self.set_slots(&slots, cx);
        cx.notify();
    }

    fn reset_sizes(&mut self, cx: &mut Context<Self>) {
        let mut slots = self.slots(cx);
        for s in &mut slots {
            (s.width, s.height) = (1., 1.);
        }
        self.set_slots(&slots, cx);
        self.persist(cx);
        cx.notify();
    }

    /// What's in the splits and how they're laid out, without empty splits.
    fn arrangement(&self, cx: &App) -> (Vec<Shown>, Vec<Slot>) {
        let mut slots = self.slots(cx);
        let mut shown = Vec::new();
        for (i, (pane, _)) in self.panes.iter().enumerate().rev() {
            let pane = pane.read(cx);
            match &pane.room {
                _ if pane.mentions.is_some() => shown.insert(0, Shown::Mentions),
                Some(room) if self.room_ix(room).is_some() => shown.insert(0, Shown::Chat(room.clone())),
                _ => splits::remove(&mut slots, i),
            }
        }
        (shown, slots)
    }

    // -----------------------------------------------------------------------
    // Saved layouts
    // -----------------------------------------------------------------------

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let (shown, slots) = self.arrangement(cx);
        let rooms: Vec<String> = shown.iter().map(|s| s.key(cx)).collect();
        let (weights, heights, below) = slots_apart(&slots);
        let pinned = self.pins(cx);
        if rooms.is_empty() {
            return;
        }
        let names: Vec<String> = shown.iter().map(|s| s.room().map_or("Mentions".into(), |r| r.read(cx).name.clone())).collect();
        let base = names.join(" + ");
        {
            let mut cfg = config::config().write();
            let taken = |n: &str| cfg.layouts.iter().any(|l| l.name == n);
            let name = if !taken(&base) { base.clone() } else { (2..).map(|i| format!("{base} ({i})")).find(|n| !taken(n)).unwrap() };
            cfg.layouts.push(config::SavedLayout { name, rooms, weights, heights, below, pinned });
        }
        config::save();
        cx.notify();
    }

    fn start_rename(&mut self, target: Rename, window: &mut Window, cx: &mut Context<Self>) {
        let name = {
            let cfg = config::config().read();
            match target {
                Rename::Layout(i) => cfg.layouts.get(i).map(|l| l.name.clone()),
                Rename::Folder(i) => cfg.folders.get(i).map(|f| f.title().to_string()),
            }
        };
        let Some(name) = name else { return };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Name").default_value(name));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                this.finish_rename(true, cx);
            }
        });
        input.update(cx, |i, cx| i.focus_handle(cx).focus(window, cx));
        // Select the old name once the input is on screen, so typing replaces it.
        window.on_next_frame(|window, _| {
            window.on_next_frame(|window, cx| window.dispatch_action(Box::new(gpui_kit::component::input::SelectAll), cx));
        });
        self.renaming = Some((target, input, sub));
        cx.notify();
    }

    fn finish_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        self.menu = None;
        let Some((target, input, _)) = self.renaming.take() else { return };
        let name = input.read(cx).value().trim().to_string();
        // A folder can go without a name.
        if keep && (!name.is_empty() || matches!(target, Rename::Folder(_))) {
            {
                let mut cfg = config::config().write();
                match target {
                    Rename::Layout(i) => {
                        if let Some(l) = cfg.layouts.get_mut(i) {
                            l.name = name;
                        }
                    }
                    Rename::Folder(i) => {
                        if let Some(f) = cfg.folders.get_mut(i) {
                            f.name = name;
                        }
                    }
                }
            }
            config::save();
        }
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Sidebar order and folders
    // -----------------------------------------------------------------------

    /// A chat was dropped on a sidebar chat or folder: reorder, or group into a folder.
    fn move_room(&mut self, from: usize, target: DropTarget, pos: DropPos, cx: &mut Context<Self>) {
        if from >= self.rooms.len() {
            return;
        }
        let folder_members = |this: &Self, id: &str, cx: &App| -> Vec<usize> {
            (0..this.rooms.len()).filter(|i| this.rooms[*i].read(cx).folder.as_deref() == Some(id)).collect()
        };
        let (anchor, before, folder) = match &target {
            DropTarget::Room(t) => {
                let t = *t;
                if t == from || t >= self.rooms.len() {
                    return;
                }
                let folder = match pos {
                    DropPos::Into => {
                        // Dropping onto a chat groups the two, like Discord.
                        let existing = self.rooms[t].read(cx).folder.clone();
                        Some(existing.unwrap_or_else(|| {
                            let id = format!("f{}", crate::rt::SystemTime::now().duration_since(crate::rt::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
                            config::config().write().folders.push(config::Folder { id: id.clone(), name: String::new(), expanded: true });
                            self.rooms[t].update(cx, |r, _| r.folder = Some(id.clone()));
                            id
                        }))
                    }
                    _ => self.rooms[t].read(cx).folder.clone(),
                };
                (t, pos == DropPos::Before, folder)
            }
            DropTarget::Folder(id) => {
                let members = folder_members(self, id, cx);
                let (Some(first), Some(last)) = (members.first().copied(), members.last().copied()) else { return };
                match pos {
                    DropPos::Before => (first, true, None),
                    _ => (last, false, Some(id.clone())),
                }
            }
        };
        let room = self.rooms.remove(from);
        let anchor = if anchor > from { anchor - 1 } else { anchor };
        let at = if before { anchor } else { anchor + 1 };
        let was = room.update(cx, |r, _| std::mem::replace(&mut r.folder, folder));
        self.rooms.insert(at.min(self.rooms.len()), room.clone());
        self.left_folder(was, &room, cx);
        {
            let mut cfg = config::config().write();
            cfg.settings.sort = RoomSort::Custom;
        }
        self.menu = None;
        self.cleanup_folders(cx);
        self.persist(cx);
        cx.notify();
    }

    /// A folder was dropped before or after a chat or folder: move all its chats there, in order.
    fn move_folder(&mut self, id: &str, target: DropTarget, pos: DropPos, cx: &mut Context<Self>) {
        let folder_of = |this: &Self, ix: usize, cx: &App| this.rooms[ix].read(cx).folder.clone();
        let members: Vec<usize> = (0..self.rooms.len()).filter(|i| folder_of(self, *i, cx).as_deref() == Some(id)).collect();
        if members.is_empty() {
            return;
        }
        // The block dropped on: a whole folder, whether the folder tile or one of its chats was the target.
        let block_folder = match &target {
            DropTarget::Folder(f) => Some(f.clone()),
            DropTarget::Room(t) if *t < self.rooms.len() => folder_of(self, *t, cx),
            _ => return,
        };
        if block_folder.as_deref() == Some(id) {
            return;
        }
        let block: Vec<usize> = match (&block_folder, &target) {
            (Some(f), _) => (0..self.rooms.len()).filter(|i| folder_of(self, *i, cx).as_deref() == Some(f.as_str())).collect(),
            (None, DropTarget::Room(t)) => vec![*t],
            _ => return,
        };
        let (Some(&first), Some(&last)) = (block.first(), block.last()) else { return };
        // Middle drops count as "before", like the top edge.
        let before = pos != DropPos::After;
        let anchor = self.rooms[if before { first } else { last }].clone();
        let moving: Vec<Entity<Room>> = members.iter().map(|i| self.rooms[*i].clone()).collect();
        self.rooms.retain(|r| !moving.iter().any(|m| m == r));
        let Some(at) = self.rooms.iter().position(|r| *r == anchor) else { return };
        let at = if before { at } else { at + 1 };
        for (k, r) in moving.into_iter().enumerate() {
            self.rooms.insert(at + k, r);
        }
        config::config().write().settings.sort = RoomSort::Custom;
        self.menu = None;
        self.persist(cx);
        cx.notify();
    }

    /// `room` went out of the folder `was`: a single chat left behind doesn't need the folder any more.
    fn left_folder(&mut self, was: Option<String>, room: &Entity<Room>, cx: &mut Context<Self>) {
        let Some(was) = was.filter(|w| room.read(cx).folder.as_ref() != Some(w)) else { return };
        let left: Vec<Entity<Room>> = self.rooms.iter().filter(|r| r.read(cx).folder.as_ref() == Some(&was)).cloned().collect();
        if let [last] = left.as_slice() {
            last.update(cx, |r, _| r.folder = None);
        }
    }

    /// Drop folders that no longer hold any chat.
    fn cleanup_folders(&mut self, cx: &App) {
        let used: Vec<String> = self.rooms.iter().filter_map(|r| r.read(cx).folder.clone()).collect();
        config::config().write().folders.retain(|f| used.contains(&f.id));
    }

    fn toggle_folder(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(f) = config::config().write().folders.iter_mut().find(|f| f.id == id) {
            f.expanded = !f.expanded;
        }
        config::save();
        cx.notify();
    }

    fn set_room_folder(&mut self, ix: usize, folder: Option<String>, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(ix).cloned() else { return };
        // Put it next to the folder's other chats.
        if let Some(id) = &folder {
            if let Some(last) = (0..self.rooms.len()).filter(|i| *i != ix && self.rooms[*i].read(cx).folder.as_deref() == Some(id)).last() {
                let room = self.rooms.remove(ix);
                let at = if last > ix { last } else { last + 1 };
                self.rooms.insert(at.min(self.rooms.len()), room);
            }
        }
        let was = room.update(cx, |r, _| std::mem::replace(&mut r.folder, folder));
        self.left_folder(was, &room, cx);
        self.cleanup_folders(cx);
        self.persist(cx);
        cx.notify();
    }

    /// The names of the chats in a folder.
    fn folder_chats(&self, id: &str, cx: &App) -> String {
        self.rooms.iter().map(|r| r.read(cx)).filter(|r| r.folder.as_deref() == Some(id)).map(|r| r.name.clone()).collect::<Vec<_>>().join(", ")
    }

    fn new_folder_with(&mut self, ix: usize, cx: &mut Context<Self>) {
        let id = format!("f{}", crate::rt::SystemTime::now().duration_since(crate::rt::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
        config::config().write().folders.push(config::Folder { id: id.clone(), name: String::new(), expanded: true });
        self.set_room_folder(ix, Some(id), cx);
    }

    fn ungroup_folder(&mut self, fi: usize, cx: &mut Context<Self>) {
        let Some(id) = config::config().read().folders.get(fi).map(|f| f.id.clone()) else { return };
        for room in &self.rooms {
            if room.read(cx).folder.as_deref() == Some(id.as_str()) {
                room.update(cx, |r, _| r.folder = None);
            }
        }
        self.cleanup_folders(cx);
        self.persist(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Channel search
    // -----------------------------------------------------------------------

    fn open_search(&mut self, at: gpui_kit::Point<gpui_kit::Pixels>, anchor: gpui_kit::Anchor, window: &mut Window, cx: &mut Context<Self>) {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Find a channel…"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => {
                if let Some(ix) = this.search_results(cx).first().copied() {
                    this.close_search();
                    this.show_room(ix, cx);
                } else {
                    this.search_add(window, cx);
                }
            }
            InputEvent::Change => cx.notify(),
            _ => {}
        });
        input.update(cx, |i, cx| i.focus_handle(cx).focus(window, cx));
        self.search = Some((input, sub));
        self.menu = Some((SideMenu::Search, at, anchor));
        cx.notify();
    }

    fn close_search(&mut self) {
        self.search = None;
        if matches!(self.menu, Some((SideMenu::Search, ..))) {
            self.menu = None;
        }
    }

    fn search_query(&self, cx: &App) -> String {
        self.search.as_ref().map(|(i, _)| i.read(cx).value().trim().to_lowercase()).unwrap_or_default()
    }

    /// Chats whose name or any channel matches the search, best matches first.
    fn search_results(&self, cx: &App) -> Vec<usize> {
        let q = self.search_query(cx);
        let mut hits: Vec<(u8, usize)> = (0..self.rooms.len())
            .filter_map(|ix| {
                let r = self.rooms[ix].read(cx);
                let mut names = vec![r.name.to_lowercase()];
                for ch in &r.channels {
                    let i = ch.info.read();
                    names.push(i.display_name.to_lowercase());
                    names.push(i.login.trim_start_matches('@').to_lowercase());
                }
                if q.is_empty() {
                    return Some((2, ix));
                }
                if names.iter().any(|n| n.starts_with(&q)) {
                    Some((0, ix))
                } else if names.iter().any(|n| n.contains(&q)) {
                    Some((1, ix))
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by_key(|(rank, _)| *rank);
        hits.into_iter().map(|(_, ix)| ix).take(12).collect()
    }

    /// Search found nothing: offer to add the query as a new channel.
    fn search_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let q = self.search.as_ref().map(|(i, _)| i.read(cx).value().trim().to_string()).unwrap_or_default();
        self.close_search();
        self.open_add_dialog(None, window, cx);
        if !q.is_empty() {
            if let Some((dialog, _)) = &self.add_dialog {
                dialog.update(cx, |d, cx| d.prefill_and_search(&q, window, cx));
            }
        }
    }

    fn delete_layout(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.renaming = None;
        {
            let mut cfg = config::config().write();
            if ix < cfg.layouts.len() {
                cfg.layouts.remove(ix);
            }
        }
        config::save();
        cx.notify();
    }

    fn restore_layout(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(layout) = config::config().read().layouts.get(ix).cloned() else { return };
        let mut slots = slots_from(&layout.weights, &layout.heights, &layout.below);
        slots.resize(layout.rooms.len(), Slot::default());
        let mut found: Vec<Shown> = Vec::new();
        for (i, key) in layout.rooms.iter().enumerate().rev() {
            match self.rooms.iter().find(|r| &r.read(cx).key() == key) {
                _ if key == MENTIONS_KEY => found.insert(0, Shown::Mentions),
                Some(r) => found.insert(0, Shown::Chat(r.clone())),
                // Its chat is gone.
                None => splits::remove(&mut slots, i),
            }
        }
        if found.is_empty() {
            return;
        }
        self.panes.clear();
        // If one of its chats is gone, the places no longer match.
        let pins = if found.len() == layout.rooms.len() { layout.pinned.clone() } else { Vec::new() };
        for what in found {
            self.append_pane(what, window, cx);
        }
        self.set_slots(&slots, cx);
        self.set_pins(&pins, cx);
        self.focused = 0;
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    fn remove_room(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix >= self.rooms.len() {
            return;
        }
        let room = self.rooms.remove(ix);
        let was = room.update(cx, |r, _| r.folder.take());
        self.left_folder(was, &room, cx);
        self.cleanup_folders(cx);
        for ch in room.read(cx).channels.clone() {
            crate::emotes::seventv::events::unsubscribe_channel(&ch.key);
        }
        for (pane, _) in &self.panes {
            if pane.read(cx).room.as_ref() == Some(&room) {
                pane.update(cx, |p, cx| p.set_room(None, cx));
            }
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    fn toggle_pin(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(room) = self.rooms.get(ix) {
            room.update(cx, |r, cx| {
                r.pinned = !r.pinned;
                cx.notify();
            });
            self.persist(cx);
        }
    }

    fn toggle_live_alert(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(room) = self.rooms.get(ix) {
            room.update(cx, |r, cx| {
                r.live_alert = !r.live_alert;
                cx.notify();
            });
            self.persist(cx);
        }
    }

    fn open_add_dialog(&mut self, merge_into: Option<WeakEntity<Room>>, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| AddChannel::new(merge_into, window, cx));
        let sub = cx.subscribe_in(&dialog, window, |this, _, ev: &AddChannelEvent, _window, cx| {
            match ev {
                AddChannelEvent::Cancel => {}
                AddChannelEvent::Open { channels, others, merge_into, live_alert } => this.add_channels(channels.clone(), others.clone(), merge_into.clone(), *live_alert, cx),
            }
            this.add_dialog = None;
            cx.notify();
        });
        self.add_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn add_channels(
        &mut self,
        channels: Vec<ChannelInfo>,
        others: Option<Vec<crate::sister::SisterCandidate>>,
        merge_into: Option<WeakEntity<Room>>,
        live_alert: bool,
        cx: &mut Context<Self>,
    ) {
        if channels.is_empty() {
            return;
        }
        if let Some(room) = merge_into.and_then(|w| w.upgrade()) {
            room.update(cx, |room, cx| {
                for info in channels {
                    room.add_channel(info, cx);
                }
            });
        } else {
            let name = channels[0].display_name.clone();
            let room = cx.new(|cx| {
                let mut r = Room::new(SavedRoom { name, channels, pinned: false, folder: None, live_alert, translation: Default::default() }, cx);
                // Offer the channels left unticked, or keep searching if the dialog closed early.
                match others {
                    Some(found) => r.set_suggestions(found),
                    None => r.detect_sisters(Duration::ZERO, cx),
                }
                r
            });
            self.observe_room(&room, cx);
            self.rooms.push(room);
            self.show_room(self.rooms.len() - 1, cx);
        }
        self.persist(cx);
        cx.notify();
    }

    fn toggle_mentions(&mut self, cx: &mut Context<Self>) {
        if self.mentions_page.take().is_none() {
            let page = cx.new(mentions::MentionsPage::new);
            let sub = cx.subscribe(&page, |this, _, ev: &mentions::MentionsEvent, cx| match ev {
                mentions::MentionsEvent::Close => {
                    this.mentions_page = None;
                    cx.notify();
                }
                mentions::MentionsEvent::Jump(m) => this.jump_to_mention(m, cx),
            });
            self.mentions_page = Some((page, sub));
        }
        self.mention_version = crate::mentions::version();
        cx.notify();
    }

    /// Leave the Mentions page for the chat a mention happened in, scrolled to it.
    fn jump_to_mention(&mut self, m: &crate::mentions::Mention, cx: &mut Context<Self>) {
        let Some(ix) = self.rooms.iter().position(|r| r.read(cx).channels.iter().any(|c| c.key == m.channel)) else { return };
        self.mentions_page = None;
        self.show_room(ix, cx);
        let room = self.rooms[ix].clone();
        let m = m.clone();
        room.update(cx, |r, cx| {
            r.reveal(&m.id, m.at, cx);
        });
        cx.notify();
    }

    /// Show what a clicked notification was about.
    fn open_target(&mut self, target: crate::notify::Target, cx: &mut Context<Self>) {
        match target {
            crate::notify::Target::Mention(m) => self.jump_to_mention(&m, cx),
            crate::notify::Target::Chat(key) => {
                if let Some(ix) = self.rooms.iter().position(|r| r.read(cx).channels.iter().any(|c| c.key == key)) {
                    self.show_room(ix, cx);
                }
            }
        }
    }

    /// Open the settings window on `page` (or bring it forward), starting a
    /// sign-in on `login` if given.
    #[cfg(target_family = "wasm")]
    fn open_settings(&mut self, page: SettingsPage, login: Option<Platform>, cx: &mut Context<Self>) {
        if let Some((panel, _)) = &self.settings_overlay {
            panel.update(cx, |s, cx| match login {
                Some(p) => s.login(p, cx),
                None => s.set_page(page, cx),
            });
            return;
        }
        self.settings_request = Some((page, login));
        cx.notify();
    }

    #[cfg(not(target_family = "wasm"))]
    fn open_settings(&mut self, page: SettingsPage, login: Option<Platform>, cx: &mut Context<Self>) {
        if let Some((weak, handle, _)) = &self.settings {
            if let Some(panel) = weak.upgrade() {
                panel.update(cx, |s, cx| match login {
                    Some(p) => s.login(p, cx),
                    None => s.set_page(page, cx),
                });
                let _ = handle.update(cx, |_, window, _| window.activate_window());
                return;
            }
        }
        let task = settings::open_window(page, login, cx);
        cx.spawn(async move |this, cx| {
            let Ok((handle, panel)) = task.await else { return };
            let _ = this.update(cx, |this, cx| {
                let sub = cx.subscribe(&panel, |this, _, ev: &SettingsEvent, cx| this.on_settings_event(ev, cx));
                this.settings = Some((panel.downgrade(), handle, sub));
            });
        })
        .detach();
    }

    fn on_settings_event(&mut self, ev: &SettingsEvent, cx: &mut Context<Self>) {
        match ev {
            SettingsEvent::AccountsChanged => {
                crate::platforms::eventsub::restart();
                for room in self.rooms.clone() {
                    room.update(cx, |r, cx| r.reconnect(cx));
                }
                cx.notify();
            }
        }
    }

    /// Settings drawn over the whole page, with a button to close it.
    #[cfg(target_family = "wasm")]
    fn render_settings_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((page, login)) = self.settings_request.take() {
            let panel = cx.new(|cx| SettingsPanel::new(page, login, window, cx));
            let sub = cx.subscribe(&panel, |this, _, ev: &SettingsEvent, cx| this.on_settings_event(ev, cx));
            self.settings_overlay = Some((panel, sub));
        }
        let (panel, _) = self.settings_overlay.as_ref()?;
        Some(
            div()
                .id("settings-overlay")
                .absolute()
                .inset_0()
                .occlude()
                .child(panel.clone())
                .child(
                    div().absolute().top(px(4.)).right(px(8.)).child(
                        icon_button("settings-close", "x", 16.)
                            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Close settings".into()), cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.settings_overlay = None;
                                cx.notify();
                            })),
                    ),
                )
                .into_any_element(),
        )
    }

    /// The user card floating over the page near where it was asked for. A
    /// click outside closes it unless it's pinned.
    #[cfg(target_family = "wasm")]
    fn render_card_overlay(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((room, author, at)) = usercard::take_request() {
            let size = usercard::card_size(&room, &author, cx);
            let card = cx.new(|cx| usercard::UserCard::new(room, author, window, cx));
            let sub = cx.subscribe(&card, |this, _, _: &usercard::CardEvent, cx| {
                this.card_overlay = None;
                cx.notify();
            });
            self.card_overlay = Some((card, at, size, sub));
        }
        let (card, at, size, _) = self.card_overlay.as_ref()?;
        let view = window.viewport_size();
        let w = size.width.min(view.width - px(16.));
        let h = size.height.min(view.height - px(16.));
        // Around the click like the desktop's window, kept inside the page.
        let x = (at.x - w / 3.).min(view.width - w - px(8.)).max(px(8.));
        let y = (at.y - h / 5.).min(view.height - h - px(8.)).max(px(8.));
        let p = pal();
        Some(
            gpui_kit::deferred(
                div()
                    .id("user-card-overlay")
                    .absolute()
                    .left(x)
                    .top(y)
                    .w(w)
                    .h(h)
                    .occlude()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(c(p.border))
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                        let Some((card, ..)) = &this.card_overlay else { return };
                        if !card.read(cx).pinned() {
                            card.update(cx, |card, cx| card.close(window, cx));
                        }
                    }))
                    .child(card.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn sign_in(&mut self, platform: Platform, _window: &mut Window, cx: &mut Context<Self>) {
        self.open_settings(SettingsPage::Accounts, Some(platform), cx);
    }

    fn sign_out(&mut self, platform: Platform, user_id: &str, cx: &mut Context<Self>) {
        config::config().write().accounts.remove(platform, user_id);
        config::save();
        self.reconnect_all(cx);
    }

    /// Chat as another signed-in account on `platform`.
    fn switch_account(&mut self, platform: Platform, user_id: &str, cx: &mut Context<Self>) {
        let changed = {
            let mut cfg = config::config().write();
            let before = cfg.accounts.get(platform).map(|a| a.user_id.clone());
            cfg.accounts.set_active(platform, user_id);
            before.as_deref() != Some(user_id)
        };
        if changed {
            config::save();
            self.reconnect_all(cx);
        }
    }

    fn reconnect_all(&mut self, cx: &mut Context<Self>) {
        crate::platforms::eventsub::restart();
        for room in self.rooms.clone() {
            room.update(cx, |r, cx| r.reconnect(cx));
        }
        cx.notify();
    }

    fn open_menu(&mut self, menu: SideMenu, at: gpui_kit::Point<gpui_kit::Pixels>, anchor: gpui_kit::Anchor, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_ref().is_some_and(|(m, ..)| *m == menu) { None } else { Some((menu, at, anchor)) };
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    fn render_titlebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let stop = |_: &gpui_kit::MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            cx.stop_propagation();
        };
        TitleBar::new()
            .h(px(l.titlebar_height))
            // macOS keeps the bar's own left padding, which leaves room for the traffic lights.
            .when(!cfg!(target_os = "macos"), |t| t.pl(px(12.)))
            .bg(c(p.panel))
            .border_color(c(p.border_soft))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(gpui_kit::img("logo.png").size(px(18.)).flex_none())
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.muted)).child("PeepoChat"))
                    .when(crate::streamer::active(), |d| {
                        d.child(
                            div()
                                .id("streamer-mode")
                                .flex()
                                .items_center()
                                .gap_1()
                                .ml_2()
                                .px_1p5()
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(c(p.accent_soft))
                                .text_size(px(11.))
                                .text_color(c(p.text_dim))
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Streamer mode is on".into()), cx))
                                .child(icon("eye-off", 11., p.accent))
                                .child("Streamer mode"),
                        )
                    }),
            )
            .child(
                div().flex().items_center().gap_1().pr_1().children(self.render_web_links()).children(self.render_update_button(cx)).when(self.can_save_layout(cx), |d| {
                    d.child(
                        icon_button("save-layout", "bookmark-plus", 15.)
                            .on_mouse_down(MouseButton::Left, stop)
                            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Save these splits as a layout".into()), cx))
                            .on_click(cx.listener(|this, _, _, cx| this.save_layout(cx))),
                    )
                }).child(
                    icon_button("tb-stack", "rows-2", 15.)
                        .on_mouse_down(MouseButton::Left, stop)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Add a split below".into()), cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focused = this.add_pane(None, this.focused, DropSide::Bottom, window, cx);
                            cx.notify();
                        })),
                )
                .child(
                    icon_button("tb-split", "columns-2", 15.)
                        .on_mouse_down(MouseButton::Left, stop)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Add a split".into()), cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focused = this.add_pane(None, this.focused, DropSide::Right, window, cx);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// The browser build's title bar also links to the desktop app and the code.
    #[cfg(not(target_family = "wasm"))]
    fn render_web_links(&self) -> Vec<AnyElement> {
        Vec::new()
    }

    #[cfg(target_family = "wasm")]
    fn render_web_links(&self) -> Vec<AnyElement> {
        let p = pal();
        let stop = |_: &gpui_kit::MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            cx.stop_propagation();
        };
        vec![
            div()
                .id("tb-download")
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .rounded(px(5.))
                .text_size(px(11.5))
                .text_color(c(p.text_dim))
                .cursor_pointer()
                .hover(|s| s.bg(c(p.hover)).text_color(c(p.text)))
                .on_mouse_down(MouseButton::Left, stop)
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text(crate::download::tooltip().into()), cx))
                .on_click(|_, _, _| crate::rt::open_url(&crate::download::url()))
                .child(icon("download", 12., p.muted))
                .child("Download for desktop")
                .into_any_element(),
            icon_button("tb-github", "github", 15.)
                .on_mouse_down(MouseButton::Left, stop)
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("PeepoChat on GitHub".into()), cx))
                .on_click(|_, _, _| crate::rt::open_url(crate::download::REPO_URL))
                .into_any_element(),
        ]
    }

    /// Shown in the title bar when a newer release is out: install it, then restart into it.
    fn render_update_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::update::State;
        let p = pal();
        let state = crate::update::current_state();
        if state == State::UpToDate && crate::changelog::unseen() {
            return Some(
                icon_button("tb-whats-new", "gift", 15.)
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text(format!("What's new in {}", crate::update::current()).into()), cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.open_settings(SettingsPage::About, None, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let (label, tip, icon_name): (String, String, &str) = match &state {
            State::UpToDate => return None,
            State::Available(r) => (
                format!("Update to {}", r.version),
                if r.asset.is_some() { "Download and install".into() } else { "Open the release page".into() },
                "download",
            ),
            State::Installing(r) => (format!("Installing {}…", r.version), "Downloading the update".into(), "loader"),
            State::Ready(r) => (format!("Restart for {}", r.version), "Restart to finish updating".into(), "refresh-cw"),
            State::Failed(r, e) => (format!("Update to {} failed", r.version), format!("{e}\nClick to try again")
                .into(), "triangle-alert"),
        };
        let ready = matches!(state, State::Ready(_));
        let busy = matches!(state, State::Installing(_));
        Some(
            div()
                .id("tb-update")
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py(px(2.))
                .rounded(px(5.))
                .bg(c(p.accent_soft))
                .text_size(px(11.5))
                .text_color(c(p.text))
                .when(!busy, |d| d.cursor_pointer().hover(|s| s.bg(c(p.accent)).text_color(c(p.on_accent))))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                .on_click(cx.listener(move |_, _, _, cx| {
                    if ready {
                        crate::update::restart(cx);
                    } else if !busy {
                        crate::update::install();
                        cx.notify();
                    }
                }))
                .child(icon(icon_name, 12., p.accent))
                .child(label)
                .into_any_element(),
        )
    }

    /// Moves the sidebar's shown width toward `target`, easing over a short slide.
    /// Make the sidebar as wide as the longest name in it, within reason.
    /// Every name is measured as if live and unread, so the width only changes with the names themselves.
    fn fit_names(&self, window: &Window, cx: &App) {
        let size = px(lay().ui_font_size - 0.5);
        let mut font = gpui_kit::font(SharedString::from(th().fonts.ui.clone()));
        font.weight = FontWeight::SEMIBOLD;
        let measure = |text: &str| {
            let run = gpui_kit::TextRun { len: text.len(), font: font.clone(), color: gpui_kit::black(), background_color: None, underline: None, strikethrough: None };
            f32::from(window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None).width)
        };
        // Beside the name: a room's live dot and pin, a folder's icon.
        let rooms = self.rooms.iter().map(|r| r.read(cx)).map(|r| measure(&r.name) + 12. + if r.pinned { 15. } else { 0. });
        let folders = config::config().read().folders.iter().map(|f| measure(f.title()) + 19.).collect::<Vec<_>>();
        let widest = rooms.chain(folders).fold(0., f32::max);
        // 26: the space around each row and the sidebar's edge.
        let most = (f32::from(window.viewport_size().width) * 0.4).clamp(NAMES_MIN, 220.);
        let width = (widest.ceil() + 26.).clamp(NAMES_MIN, most);
        NAMES_WIDTH.store(width.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    fn animate_sidebar(&mut self, target: f32, window: &mut Window) -> f32 {
        if (self.sidebar_shown - target).abs() > 0.5 && self.sidebar_anim.is_none_or(|(_, _, to)| to != target) {
            self.sidebar_anim = Some((crate::rt::Instant::now(), self.sidebar_shown, target));
        }
        if let Some((start, from, to)) = self.sidebar_anim {
            let t = (start.elapsed().as_secs_f32() / 0.18).min(1.);
            let eased = 1. - (1. - t).powi(3);
            self.sidebar_shown = from + (to - from) * eased;
            if t >= 1. {
                self.sidebar_anim = None;
                self.sidebar_shown = to;
            } else {
                window.request_animation_frame();
            }
        }
        self.sidebar_shown
    }

    /// The button that slides the sidebar in and out. It sits beside the message box nearest the sidebar, or before the first chat's name when the sidebar is on top, and stays there when the sidebar is hidden.
    fn render_sidebar_handle(&self, shown: f32, full: f32, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let open = config::config().read().settings.sidebar_expanded;
        let progress = if full > 0. { (shown / full).clamp(0., 1.) } else { 0. };
        let edge = side();
        // The Mentions page has no message box for it to sit beside, so there it's in the header.
        let in_header = edge == config::SidebarSide::Top || self.mentions_page.is_some();
        // The arrow points the way the sidebar goes: toward its edge to hide it, away to show it.
        let pi = std::f32::consts::PI;
        let turn = match edge {
            config::SidebarSide::Left => pi * (1. - progress),
            config::SidebarSide::Right => pi * progress,
            config::SidebarSide::Top => pi * (1.5 - progress),
            config::SidebarSide::Bottom => pi * (0.5 - progress),
        };
        let header = if self.mentions_page.is_some() { mentions::HEADER } else { lay().header_height };
        let height = if in_header { SIDEBAR_BUTTON.min(header - 4.) } else { SIDEBAR_BUTTON };
        let handle = div().id("sidebar-handle").absolute();
        let handle = match edge {
            config::SidebarSide::Left | config::SidebarSide::Right | config::SidebarSide::Bottom if in_header => {
                let handle = handle.top(px((header - height) / 2.));
                if edge == config::SidebarSide::Right { handle.right(px(shown + 6.)) } else { handle.left(px(if edge == config::SidebarSide::Left { shown } else { 0. } + 6.)) }
            }
            config::SidebarSide::Left => handle.left(px(shown + 6.)).bottom(px(5.)),
            config::SidebarSide::Right => handle.right(px(shown + 6.)).bottom(px(5.)),
            config::SidebarSide::Top => handle.left(px(6.)).top(px(shown + (header - height) / 2.)),
            config::SidebarSide::Bottom => handle.left(px(6.)).bottom(px(shown + 5.)),
        };
        handle
            .w(px(SIDEBAR_BUTTON_W))
            .h(px(height))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(lay().radius))
            .cursor_pointer()
            .opacity(0.75)
            .hover(|s| s.opacity(1.).bg(c(p.elevated_2)))
            .occlude()
            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if open { "Hide sidebar".into() } else { "Show sidebar".into() }), cx))
            .on_click(cx.listener(|_, _, _, cx| toggle_sidebar(cx)))
            .child(
                gpui_kit::svg()
                    .path("icons/chevrons-left.svg")
                    .size(px(14.))
                    .text_color(c(p.text_dim))
                    .with_transformation(gpui_kit::Transformation::rotate(gpui_kit::radians(turn))),
            )
            .into_any_element()
    }

    /// Chats in the order the sidebar lists them (for Ctrl+Tab and Ctrl+1-9).
    fn room_order(&self, cx: &App) -> Vec<usize> {
        self.sidebar_entries(cx)
            .into_iter()
            .flat_map(|e| match e {
                Entry::Room(ix) => vec![ix],
                Entry::Folder(_, rooms) => rooms,
                Entry::Hidden(_) => Vec::new(),
            })
            .collect()
    }

    /// Change the chat zoom by `step` (0 resets it).
    fn zoom_by(&mut self, step: f32, cx: &mut Context<Self>) {
        let z = if step == 0. { 1.0 } else { ((theme::zoom() + step) * 10.).round() / 10. };
        theme::set_zoom(z);
        config::config().write().settings.zoom = theme::zoom();
        config::save();
        cx.refresh_windows();
    }

    /// Sidebar entries in display order: chats, and folders holding chats.
    fn sidebar_entries(&self, cx: &App) -> Vec<Entry> {
        let (live_only, sort) = {
            let cfg = config::config().read();
            (cfg.settings.live_only, cfg.settings.sort)
        };
        let visible: Vec<&Entity<Room>> = self.panes.iter().filter_map(|(pn, _)| pn.read(cx).room.as_ref()).collect();
        let key = |ix: usize| {
            let r = self.rooms[ix].read(cx);
            let viewers: u64 = r.channels.iter().filter_map(|c| c.info.read().live.as_ref().and_then(|lv| lv.viewers)).sum();
            (r.is_live(), viewers, r.name.to_lowercase())
        };
        let cmp = |a: usize, b: usize| {
            let (ka, kb) = (key(a), key(b));
            match sort {
                RoomSort::Custom => std::cmp::Ordering::Equal,
                RoomSort::LiveFirst => kb.0.cmp(&ka.0),
                RoomSort::Viewers => kb.0.cmp(&ka.0).then(kb.1.cmp(&ka.1)),
                RoomSort::Name => ka.2.cmp(&kb.2),
            }
        };
        let shown = |ix: usize| {
            let r = self.rooms[ix].read(cx);
            !live_only || r.is_live() || r.pinned || visible.contains(&&self.rooms[ix])
        };

        let folders = config::config().read().folders.clone();
        let mut entries: Vec<Entry> = Vec::new();
        for ix in 0..self.rooms.len() {
            let folder = self.rooms[ix].read(cx).folder.clone().filter(|id| folders.iter().any(|f| &f.id == id));
            match folder {
                Some(id) => match entries.iter_mut().find(|e| matches!(e, Entry::Folder(fid, _) if *fid == id)) {
                    Some(Entry::Folder(_, members)) => members.push(ix),
                    _ => entries.push(Entry::Folder(id, vec![ix])),
                },
                None => entries.push(Entry::Room(ix)),
            }
        }
        // Filter, then sort inside folders and at the top level (stable, so ties keep your order).
        let mut hidden = 0;
        entries.retain_mut(|e| match e {
            Entry::Room(ix) => {
                let keep = shown(*ix);
                hidden += usize::from(!keep);
                keep
            }
            Entry::Folder(_, members) => {
                let before = members.len();
                members.retain(|ix| shown(*ix));
                hidden += before - members.len();
                members.sort_by(|a, b| cmp(*a, *b));
                !members.is_empty()
            }
            Entry::Hidden(_) => true,
        });
        let pinned = |e: &Entry| matches!(e, Entry::Room(ix) if self.rooms[*ix].read(cx).pinned);
        let lead = |e: &Entry| match e {
            Entry::Room(ix) => *ix,
            Entry::Folder(_, m) => m[0],
            Entry::Hidden(_) => 0,
        };
        entries.sort_by(|a, b| pinned(b).cmp(&pinned(a)).then_with(|| cmp(lead(a), lead(b))));
        if hidden > 0 {
            entries.push(Entry::Hidden(hidden));
        }
        entries
    }

    fn render_room_item(&self, ix: usize, focused_room: Option<&Entity<Room>>, visible: &[Entity<Room>], cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let width = bar_size();
        let avatar = l.avatar_size;
        let room_entity = &self.rooms[ix];
        let room = room_entity.read(cx);
        let live = room.is_live();
        let shown_in_pane = visible.contains(room_entity);
        let active = focused_room == Some(room_entity);
        let menu_open = matches!(self.menu, Some((SideMenu::Room(i), ..)) if i == ix);
        let avatar_url = room.primary().and_then(|c| c.info().avatar_url).unwrap_or_default();
        let platforms = room.platforms();
        let (unread, mention, name) = (room.unread, room.unread_mention, room.name.clone());
        let viewers: u64 = room.channels.iter().filter_map(|c| c.info.read().live.as_ref().and_then(|lv| lv.viewers)).sum();

        let names = by_name();
        let paint = room.paint();
        let label = names.then(|| {
            // A mention's colour goes before the paint; with nothing new, the paint is dimmed.
            let paint = paint.clone().filter(|_| !mention);
            let dim = paint.is_some() && unread == 0 && !active;
            // Like a Chatterino tab: brighter with new messages, coloured with a mention.
            let color = if mention { p.mention_bar } else if unread > 0 || active { p.text } else { p.muted };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .when(live, |d| d.child(div().flex_none().size(px(6.)).rounded_full().bg(c(p.live))))
                .child(div().min_w_0().truncate().text_size(px(l.ui_font_size - 0.5)).text_color(c(color)).when(mention || unread > 0, |d| d.font_weight(FontWeight::SEMIBOLD)).when(dim, |d| d.opacity(0.65)).child(message::streamer_name(name.clone(), color, paint)))
                .when(room.pinned, |d| d.child(icon("pin", 9., p.faint)))
        });
        let avatar_el = div()
            .relative()
            .flex_none()
            .size(px(avatar))
            .child(
                div()
                    .size_full()
                    .rounded_full()
                    .border_2()
                    .border_color(if live { c(p.live) } else { gpui_kit::transparent_black() })
                    .p(px(1.5))
                    .when(!live, |d| d.opacity(0.75))
                    .child(room_avatar(&avatar_url, &name, avatar - 7.)),
            )
            .child(
                div()
                    .absolute()
                    .bottom(px(-3.))
                    .right(px(-5.))
                    .flex()
                    .gap(px(1.))
                    .children(platforms.iter().map(|pl| platform_glyph(*pl, 13.).p(px(1.5)).rounded(px(4.)).bg(c(p.panel)))),
            )
            .when(room.pinned, |d| d.child(div().absolute().top(px(-3.)).left(px(-3.)).p(px(2.)).rounded_full().bg(c(p.panel)).child(icon("pin", 9., p.muted))))
            .when(mention || unread > 0, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(-1.))
                        .right(px(-2.))
                        .size(px(9.))
                        .rounded_full()
                        .bg(if mention { c(p.mention_bar) } else { c(p.text_dim) })
                        .border_2()
                        .border_color(c(p.panel)),
                )
            });

        // Like Chatterino: a live room shows its stream preview, then each channel.
        let tooltip = {
            let infos: Vec<crate::model::ChannelInfo> = room.channels.iter().map(|c| c.info.read().clone()).collect();
            // Offline, the card is just one line per channel: the name already says who it is.
            let mut tip = if live {
                widgets::RichTip::titled(None, name.clone()).paint(paint.clone()).total(viewers).image(infos.iter().find_map(|i| i.thumbnail_url()))
            } else {
                widgets::RichTip::default()
            };
            if let Some(title) = infos.iter().find_map(|i| i.live.as_ref().map(|l| l.title.clone())).filter(|t| !t.is_empty()) {
                tip = tip.row(widgets::TipRow::new(None, title));
            }
            for i in &infos {
                let row = widgets::TipRow::new(Some(widgets::TipIcon::Platform(i.platform)), i.display_name.clone()).paint(crate::emotes::owner_paint(&i.key()));
                tip = tip.row(match &i.live {
                    Some(l) if l.viewers.is_none() && l.uptime().is_none() => row.value("Live"),
                    Some(l) => row.stats(l.viewers, l.uptime()),
                    None => row.value("Offline").muted(),
                });
            }
            tip
        };

        let dragging_room = cx.has_active_drag() && !RESIZING.load(std::sync::atomic::Ordering::Relaxed);
        let edge = side();
        div()
            .id(("room", ix))
            .relative()
            .flex()
            .flex_none()
            .when(!names || edge.horizontal(), |d| d.justify_center())
            .items_center()
            .when(!edge.horizontal(), |d| d.w(px(width - 8.)).py(px(4.)))
            .when(edge.horizontal(), |d| d.h(px(if names { TAB_HEIGHT } else { width - 8. })).px(px(4.)))
            .when(names, |d| d.px(px(8.)))
            .when(names && edge.horizontal(), |d| d.max_w(px(170.)))
            .rounded(px(l.radius))
            .cursor_pointer()
            .when(active, |d| d.bg(c(p.elevated_2)))
            .when(!active && (shown_in_pane || menu_open), |d| d.bg(c(p.elevated)))
            .when(!active, |d| d.hover(|s| s.bg(c(p.hover))))
            // A bar on the sidebar's outer edge marks the chat in the focused split.
            .when(active, |d| {
                let bar = div().absolute().bg(c(p.accent));
                let inset = if names { 6. } else { 10. };
                // Names can be on several rows, so there it's on the name rather than the window's edge.
                let out = if names { 0. } else { -4. };
                d.child(match edge {
                    config::SidebarSide::Left => bar.left(px(-4.)).top(px(inset)).bottom(px(inset)).w(px(3.)).rounded_r(px(2.)),
                    config::SidebarSide::Right => bar.right(px(-4.)).top(px(inset)).bottom(px(inset)).w(px(3.)).rounded_l(px(2.)),
                    config::SidebarSide::Top => bar.top(px(out)).left(px(10.)).right(px(10.)).h(px(3.)).rounded_b(px(2.)),
                    config::SidebarSide::Bottom => bar.bottom(px(out)).left(px(10.)).right(px(10.)).h(px(3.)).rounded_t(px(2.)),
                })
            })
            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Rich(tooltip.clone()), cx))
            .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                if ev.modifiers().control {
                    this.show_room_in_split(ix, DropSide::Right, window, cx);
                } else {
                    this.show_room(ix, cx);
                }
            }))
            .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.show_room_in_split(ix, DropSide::Right, window, cx)
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                    let (at, anchor) = menu_spot(ev.position, false, window);
                    this.open_menu(SideMenu::Room(ix), at, anchor, cx)
                }),
            )
            .on_drag(
                DraggedRoom { ix, name: name.clone(), avatar: Some(avatar_url.clone()).filter(|u| !u.is_empty()) },
                |d, _, _, cx| cx.new(|_| d.clone()),
            )
            .map(|d| match label {
                Some(label) => d.child(label),
                None => d.child(avatar_el),
            })
            .when(dragging_room, |d| d.child(drop_zones(DropTarget::Room(ix), cx)))
            .into_any_element()
    }

    fn render_folder(&self, id: &str, members: &[usize], focused_room: Option<&Entity<Room>>, visible: &[Entity<Room>], cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let width = bar_size();
        let avatar = l.avatar_size;
        let Some(folder) = config::config().read().folders.iter().find(|f| f.id == id).cloned() else { return div().into_any_element() };
        let any_live = members.iter().any(|ix| self.rooms[*ix].read(cx).is_live());
        let unread = members.iter().any(|ix| self.rooms[*ix].read(cx).unread > 0);
        let mention = members.iter().any(|ix| self.rooms[*ix].read(cx).unread_mention);
        let names: Vec<String> = members.iter().map(|ix| self.rooms[*ix].read(cx).name.clone()).collect();
        let names = names.join(", ");
        let tip: SharedString = if folder.title().is_empty() { names.clone() } else { format!("{}\n{names}", folder.title()) }.into();
        // A closed one without a name says who's in it, or there'd be nothing to tell it by.
        let shown: String = if folder.title().is_empty() && !folder.expanded { names } else { folder.title().to_string() };
        let fid = folder.id.clone();
        let fid2 = folder.id.clone();
        let dragging_room = cx.has_active_drag() && !RESIZING.load(std::sync::atomic::Ordering::Relaxed);

        // The folder's own tile: a folder icon when open, the members' avatars when closed (one big, two side by side, three as two over one, four as a 2x2), centred inside the tile's border.
        let inner = avatar - 4.;
        let gap = 2.;
        let count = members.len().min(4);
        let mini = if count <= 1 { inner - 6. } else { (inner - 6. - gap) / 2. };
        let tile_inner = if folder.expanded {
            div().size_full().flex().items_center().justify_center().child(icon("folder", 18., p.accent)).into_any_element()
        } else {
            let avatars: Vec<AnyElement> = members
                .iter()
                .take(4)
                .map(|ix| {
                    let r = self.rooms[*ix].read(cx);
                    let url = r.primary().and_then(|c| c.info().avatar_url).unwrap_or_default();
                    div().flex_none().size(px(mini)).child(room_avatar(&url, &r.name, mini)).into_any_element()
                })
                .collect();
            let mut rows: Vec<Vec<AnyElement>> = Vec::new();
            for (i, a) in avatars.into_iter().enumerate() {
                if i % 2 == 0 {
                    rows.push(Vec::new());
                }
                rows.last_mut().unwrap().push(a);
            }
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(gap))
                .children(rows.into_iter().map(|row| div().flex().justify_center().gap(px(gap)).children(row)))
                .into_any_element()
        };
        let across = side().horizontal();
        let names_only = by_name();
        let tile_body = if names_only {
            let color = if folder.expanded { p.text } else if mention { p.mention_bar } else if unread { p.text } else { p.muted };
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(icon(if folder.expanded { "folder-open" } else { "folder" }, 13., if any_live && !folder.expanded { p.live } else { p.muted }))
                .child(div().min_w_0().truncate().text_size(px(l.ui_font_size - 0.5)).text_color(c(color)).child(shown))
                .into_any_element()
        } else {
            div()
                .relative()
                .size(px(avatar))
                .rounded(px(l.radius + 2.))
                .bg(c(p.elevated_2))
                .border_2()
                .border_color(if any_live && !folder.expanded { c(p.live) } else { gpui_kit::transparent_black() })
                .child(tile_inner)
                .when(!folder.expanded && (unread || mention), |d| {
                    d.child(
                        div()
                            .absolute()
                            .top(px(-3.))
                            .right(px(-3.))
                            .size(px(9.))
                            .rounded_full()
                            .bg(if mention { c(p.mention_bar) } else { c(p.text_dim) })
                            .border_2()
                            .border_color(c(p.panel)),
                    )
                })
                .into_any_element()
        };
        let tile = div()
            .id(SharedString::from(format!("folder-{}", folder.id)))
            .relative()
            .flex()
            .flex_none()
            .when(!names_only || across, |d| d.justify_center())
            .items_center()
            .when(!across, |d| d.w(px(width - 8.)).py(px(4.)))
            .when(across, |d| d.h(px(if names_only { TAB_HEIGHT } else { width - 8. })).px(px(4.)))
            .when(names_only, |d| d.px(px(8.)))
            .when(names_only && across, |d| d.max_w(px(170.)))
            .rounded(px(l.radius))
            .cursor_pointer()
            .hover(|s| s.bg(c(p.hover)))
            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_folder(&fid, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                    let ix = config::config().read().folders.iter().position(|f| f.id == fid2).unwrap_or(0);
                    let (at, anchor) = menu_spot(ev.position, false, window);
                    this.open_menu(SideMenu::Folder(ix), at, anchor, cx)
                }),
            )
            .child(tile_body)
            .on_drag(DraggedFolder { id: folder.id.clone(), name: folder.title().to_string(), count: members.len() }, |d, _, _, cx| cx.new(|_| d.clone()))
            .when(dragging_room, |d| d.child(drop_zones(DropTarget::Folder(folder.id.clone()), cx)));

        // An open folder lists its chats after its tile, down a side bar or across a top or bottom one.
        let mut col = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .rounded(px(l.radius + 2.))
            .when(!across, |d| d.flex_col().w(px(width - 6.)).when(folder.expanded, |d| d.pb(px(2.))))
            .when(across && !names_only, |d| d.h(px(width - 6.)))
            .when(across && names_only, |d| d.flex_wrap().max_w_full())
            .when(across && folder.expanded, |d| d.pr(px(2.)))
            .when(folder.expanded, |d| d.bg(c(p.elevated)))
            .child(tile);
        if folder.expanded {
            for ix in members {
                col = col.child(self.render_room_item(*ix, focused_room, visible, cx));
            }
        }
        col.into_any_element()
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let (live_only, sort) = {
            let cfg = config::config().read();
            (cfg.settings.live_only, cfg.settings.sort)
        };
        let width = bar_size();
        let avatar = l.avatar_size;
        let visible: Vec<Entity<Room>> = self.panes.iter().filter_map(|(pn, _)| pn.read(cx).room.clone()).collect();
        let focused_room = self.panes.get(self.focused).and_then(|(pn, _)| pn.read(cx).room.clone());

        let edge = side();
        let across = edge.horizontal();
        let mut items = div().id("rooms").flex().items_center().gap(px(4.)).flex_1();
        // Names along the top or bottom go on as many rows as they need, like Chatterino's tabs.
        let rows = across && by_name();
        items = if rows { items.relative().flex_wrap().p_1().child(measure_tabs()) } else if across { items.min_w_0().px_1().overflow_x_scroll() } else { items.flex_col().min_h_0().py_1().overflow_y_scroll() };
        for entry in self.sidebar_entries(cx) {
            items = items.child(match entry {
                Entry::Room(ix) => self.render_room_item(ix, focused_room.as_ref(), &visible, cx),
                Entry::Folder(id, members) => self.render_folder(&id, &members, focused_room.as_ref(), &visible, cx),
                Entry::Hidden(hidden) => div()
                    .id("hidden-count")
                    .text_size(px(10.5))
                    .text_color(c(p.faint))
                    .tooltip(move |_, cx| {
                        TooltipView::build(TooltipContent::Text(format!("{hidden} offline channel{} hidden", if hidden == 1 { "" } else { "s" }).into()), cx)
                    })
                    .child(format!("+{hidden}"))
                    .into_any_element(),
            });
        }
        // Discord-style "add a server" button at the end of the list.
        items = items.child(
            div()
                .id("add-room")
                .group("add-room")
                .flex_none()
                .size(px(if by_name() { 26. } else { avatar }))
                .when(!across, |d| d.mt(px(2.)))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(c(p.elevated))
                .cursor_pointer()
                .hover(|s| s.bg(c(p.accent)).rounded(px(l.radius + 4.)))
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Add a channel".into()), cx))
                .on_click(cx.listener(|this, _, window, cx| this.open_add_dialog(None, window, cx)))
                .child(gpui_kit::svg().path("icons/plus.svg").size(px(18.)).text_color(c(p.accent)).group_hover("add-room", |s| s.text_color(c(p.on_accent)))),
        );

        let filtered = live_only || sort != RoomSort::Custom;
        let filter_btn = icon_button("chat-filter", "list-filter", 15.)
            .when(filtered, |d| d.bg(c(p.accent_soft)))
            .tooltip(move |_, cx| {
                TooltipView::build(
                    TooltipContent::Text(format!("Filter & sort channels\n{} · {}", if live_only { "Live only" } else { "All channels" }, sort.label()).into()),
                    cx,
                )
            })
            .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                let (at, anchor) = menu_spot(ev.position(), false, window);
                this.open_menu(SideMenu::Filter, at, anchor, cx)
            }));
        let search_btn = icon_button("chat-search", "search", 15.)
            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Find a channel (Ctrl+K)".into()), cx))
            .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                let (at, anchor) = menu_spot(ev.position(), false, window);
                this.open_search(at, anchor, window, cx)
            }));

        let tools = div().flex().justify_center().items_center().gap(px(2.));
        let tools = if across { tools.flex_col().px_1() } else { tools.pt_1() };
        let bar = div().flex().flex_none().bg(c(p.panel)).border_color(c(p.border_soft));
        let bar = match edge {
            config::SidebarSide::Left => bar.flex_col().w(px(width)).h_full().border_r_1(),
            config::SidebarSide::Right => bar.flex_col().w(px(width)).h_full().border_l_1(),
            config::SidebarSide::Top => bar.h(px(width)).w_full().items_center().border_b_1(),
            config::SidebarSide::Bottom => bar.h(px(width)).w_full().items_center().border_t_1(),
        };
        bar.children(self.render_layouts(cx))
            .child(tools.child(search_btn).child(filter_btn))
            .child(if rows { div().id("rows").flex_1().min_w_0().max_h_full().overflow_y_scroll().child(items).into_any_element() } else { items.into_any_element() })
            .child(self.render_sidebar_end(cx))
            .into_any_element()
    }

    /// Mentions and the account at the sidebar's end, arranged to take the least room from the chats.
    fn render_sidebar_end(&self, cx: &mut Context<Self>) -> AnyElement {
        let across = side().horizontal();
        // Side by side where the sidebar is wide enough, above each other where a top or bottom one is tall enough.
        let button = end_avatar() + 6.;
        let row = if across { bar_size() < button * 2. + 8. } else { bar_size() >= button * 2. + 16. };
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .when(row, |d| d.gap(px(6.)))
            .when(!row, |d| d.flex_col().gap(px(2.)))
            .when(across, |d| d.pl(px(2.)).pr(px(8.)))
            .when(!across, |d| d.py(px(4.)))
            .child(self.render_mentions_button(cx))
            .child(self.render_account(cx))
            .into_any_element()
    }

    /// Opens the Mentions page; shows how many arrived since it was last opened.
    fn render_mentions_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let unread = crate::mentions::unread();
        let open = self.mentions_page.is_some();
        div()
            .flex_none()
            .child(
                div()
                    .id("mentions-btn")
                    .relative()
                    .size(px(end_avatar() + 6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(l.radius))
                    .cursor_pointer()
                    .when(open, |d| d.bg(c(p.accent_soft)))
                    .hover(|s| s.bg(c(p.hover)))
                    .tooltip(move |_, cx| {
                        let text = match unread {
                            0 => "Mentions".to_string(),
                            1 => "Mentions · 1 new".to_string(),
                            n => format!("Mentions · {n} new"),
                        };
                        TooltipView::build(TooltipContent::Text(text.into()), cx)
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mentions(cx)))
                    // Dragged onto a chat, it gets a split of its own.
                    .on_drag(DraggedMentions, {
                        let ws = cx.entity().downgrade();
                        move |d, _, _, cx| {
                            // The page would cover the chats it can be dropped on.
                            let _ = ws.update(cx, |this, cx| {
                                this.mentions_page = None;
                                cx.notify();
                            });
                            cx.new(|_| d.clone())
                        }
                    })
                    .child(icon("at-sign", 18., if open || unread > 0 { p.accent } else { p.muted }))
                    .when(unread > 0, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(px(1.))
                                .right(px(0.))
                                .min_w(px(16.))
                                .h(px(16.))
                                .px(px(4.))
                                .rounded_full()
                                .bg(c(p.live))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(10.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(c(0xFFFFFFFF))
                                .child(if unread > 99 { "99+".to_string() } else { unread.to_string() }),
                        )
                    }),
            )
            .into_any_element()
    }

    /// The signed-in profile at the bottom of the sidebar; opens the account menu.
    fn render_account(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let accounts = config::config().read().accounts.all();
        let active: Vec<&config::Account> = Platform::ALL.iter().filter_map(|pl| accounts.iter().find(|a| a.platform == *pl && config::is_active(a))).collect();
        let size = end_avatar();
        let first = active.first().copied();
        let inner = match first {
            Some(a) => match a.avatar_url.clone() {
                Some(u) => crate::images::remote_image(u, size, size, size / 2.).into_any_element(),
                None => div()
                    .size(px(size))
                    .rounded_full()
                    .bg(c(p.elevated_2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .font_weight(FontWeight::BOLD)
                    .child(a.display_name.chars().next().unwrap_or('?').to_uppercase().to_string())
                    .into_any_element(),
            },
            None => div()
                .size(px(size))
                .rounded_full()
                .bg(c(p.elevated_2))
                .flex()
                .items_center()
                .justify_center()
                .child(icon("user-round", 16., p.muted))
                .into_any_element(),
        };
        let tip: SharedString = match active.as_slice() {
            [] => "Not signed in".into(),
            list => {
                let lines: Vec<String> = list.iter().map(|a| format!("{} · {}", a.platform.label(), a.display_name)).collect();
                lines.join("\n").into()
            }
        };
        let open = matches!(self.menu, Some((SideMenu::Account, ..)));
        div()
            .flex_none()
            .child(
                div()
                    .id("account")
                    .relative()
                    .p(px(3.))
                    .rounded(px(l.radius))
                    .cursor_pointer()
                    .when(open, |d| d.bg(c(p.elevated_2)))
                    .hover(|s| s.bg(c(p.hover)))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
                    .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                        let (at, anchor) = menu_spot(ev.position(), true, window);
                        this.open_menu(SideMenu::Account, at, anchor, cx)
                    }))
                    .child(inner)
                    // One small logo per platform signed in to.
                    .child(
                        div()
                            .absolute()
                            .bottom(px(-1.))
                            .right(px(-4.))
                            .flex()
                            .gap(px(1.))
                            .children(active.iter().map(|a| platform_glyph(a.platform, 11.).p(px(1.5)).rounded(px(4.)).bg(c(p.panel)))),
                    ),
            )
            .into_any_element()
    }

    /// Open, swap or close the pop-up to match the add-channel dialog and the sidebar menu.
    fn sync_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = match (&self.add_dialog, self.menu) {
            (Some((dialog, _)), _) => Some(WsPopup::Dialog(dialog.entity_id())),
            (None, Some((menu, at, _))) => Some(WsPopup::Menu(menu, at)),
            (None, None) => None,
        };
        if want == self.shown_popup {
            return;
        }
        self.shown_popup = want;
        let Some(want) = want else {
            popup::close_all(cx);
            return;
        };
        let (at, focus) = match want {
            WsPopup::Dialog(_) => (gpui_kit::Point::default(), self.add_dialog.as_ref().map(|(d, _)| d.read(cx).input_focus(cx))),
            WsPopup::Menu(SideMenu::Search, at) => (at, self.search.as_ref().map(|(i, _)| i.focus_handle(cx))),
            WsPopup::Menu(_, at) => (at, None),
        };
        let ws = cx.entity().downgrade();
        let closed = ws.clone();
        let on_close: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
            let _ = closed.update(cx, |this, cx| {
                if this.shown_popup != Some(want) {
                    return;
                }
                this.shown_popup = None;
                match want {
                    WsPopup::Dialog(_) => this.add_dialog = None,
                    WsPopup::Menu(..) => {
                        if this.renaming.is_some() {
                            this.finish_rename(true, cx);
                        }
                        this.search = None;
                        this.menu = None;
                    }
                }
                cx.notify();
            });
        });
        let options = popup::Options { focus, on_close: Some(on_close) };
        popup::open_with(window, at, options, cx, move |place, _, cx| {
            ws.update(cx, |this, cx| match want {
                WsPopup::Dialog(_) => {
                    let (dialog, _) = this.add_dialog.as_ref()?;
                    let size = gpui_kit::size(px(516.), px(560.));
                    Some(div().size_full().child(popup::dim(place)).child(popup::centered(place, size, dialog.clone())).into_any_element())
                }
                WsPopup::Menu(..) => this.render_menu(place.anchor, cx),
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| div().into_any_element())
        });
    }

    fn render_menu(&self, at: gpui_kit::Point<gpui_kit::Pixels>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (menu, _, anchor) = self.menu.clone()?;
        let p = pal();
        let l = lay();
        let row = |id: SharedString| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_2()
                .h(px(28.))
                .px(px(8.))
                .rounded(px(l.radius - 3.))
                .cursor_pointer()
                .text_size(px(l.ui_font_size - 0.5))
                .hover(|s| s.bg(c(p.hover)))
        };
        let check = |on: bool| div().size(px(14.)).flex_none().when(on, |d| d.child(icon("check", 14., p.accent)));
        let heading = |t: String| div().px(px(8.)).pt(px(6.)).pb(px(2.)).text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(c(p.faint)).child(t);
        let sep = || div().my_1().h(px(1.)).bg(c(p.border_soft));

        let mut body = div().flex().flex_col().p(px(4.)).min_w(px(220.)).max_w(px(300.));
        match menu {
            SideMenu::Filter => {
                let (live_only, sort) = {
                    let cfg = config::config().read();
                    (cfg.settings.live_only, cfg.settings.sort)
                };
                body = body.child(heading("SHOW".into()));
                for (label, value) in [("All channels", false), ("Live only", true)] {
                    body = body.child(
                        row(format!("show-{value}").into())
                            .child(check(live_only == value))
                            .child(label)
                            .when(value, |d| d.child(div().flex_1()).child(div().text_size(px(10.5)).text_color(c(p.faint)).child("pinned still show")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if config::config().read().settings.live_only != value {
                                    toggle_live_only(cx);
                                }
                                close(this);
                                cx.notify();
                            })),
                    );
                }
                body = body.child(sep()).child(heading("SORT BY".into()));
                for option in RoomSort::ALL {
                    body = body.child(row(format!("sort-{option:?}").into()).child(check(sort == option)).child(option.label()).on_click(cx.listener(
                        move |this, _, _, cx| {
                            config::config().write().settings.sort = option;
                            config::save();
                            close(this);
                            cx.notify();
                        },
                    )));
                }
            }
            SideMenu::Account => {
                let accounts = config::config().read().accounts.all();
                // No YouTube sign-in in the browser yet (see auth::login).
                let offered = |p: &Platform| !p.read_only() && !(cfg!(target_family = "wasm") && *p == Platform::YouTube);
                for platform in Platform::ALL.into_iter().filter(offered) {
                    body = body.child(heading(platform.label().to_uppercase()));
                    let mine: Vec<&config::Account> = accounts.iter().filter(|a| a.platform == platform).collect();
                    let several = mine.len() > 1;
                    for a in mine {
                        let active = config::is_active(a);
                        let (user_id, name) = (a.user_id.clone(), a.display_name.clone());
                        let uid2 = user_id.clone();
                        let avatar = match a.avatar_url.clone() {
                            Some(u) => crate::images::remote_image(u, 18., 18., 9.).into_any_element(),
                            None => platform_glyph(platform, 16.).into_any_element(),
                        };
                        body = body.child(
                            row(format!("acct-{platform:?}-{user_id}").into())
                                .group("acct-row")
                                .child(check(active && several))
                                .child(avatar)
                                .child(div().flex_1().min_w_0().truncate().text_color(c(if active { p.text } else { p.text_dim })).child(name))
                                .child(
                                    div()
                                        .id(SharedString::from(format!("signout-{platform:?}-{user_id}")))
                                        .px_1()
                                        .rounded(px(3.))
                                        .text_size(px(11.))
                                        .text_color(c(p.faint))
                                        .hover(|s| s.text_color(c(p.danger)))
                                        .child("Sign out")
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            close(this);
                                            this.sign_out(platform, &uid2, cx);
                                        })),
                                )
                                .when(several && !active, |d| d.tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Chat as this account".into()), cx)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    close(this);
                                    this.switch_account(platform, &user_id, cx);
                                })),
                        );
                    }
                    body = body.child(
                        row(format!("signin-{platform:?}").into())
                            .child(div().size(px(14.)).flex_none())
                            .child(platform_glyph(platform, 14.))
                            .child(div().flex_1().text_color(c(p.muted)).child(if accounts.iter().any(|a| a.platform == platform) {
                                "Add another account".to_string()
                            } else {
                                format!("Sign in to {}", platform.label())
                            }))
                            .child(icon("log-in", 13., p.faint))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                close(this);
                                this.sign_in(platform, window, cx);
                            })),
                    );
                }
                body = body.child(sep()).child(
                    row("menu-settings".into()).child(icon("settings", 14., p.muted)).child("Settings").on_click(cx.listener(|this, _, window, cx| {
                        let _ = window;
                        close(this);
                        this.open_settings(SettingsPage::Accounts, None, cx);
                    })),
                );
            }
            SideMenu::Room(ix) => {
                let room_entity = self.rooms.get(ix)?.clone();
                let room = room_entity.read(cx);
                let shown = self.panes.iter().any(|(pn, _)| pn.read(cx).room.as_ref() == Some(&room_entity));
                let others_open = self.panes.iter().any(|(pn, _)| pn.read(cx).room.as_ref().is_some_and(|r| r != &room_entity));
                let pinned = room.pinned;
                let weak = room_entity.downgrade();
                body = body.child(div().px(px(8.)).py(px(6.)).font_weight(FontWeight::BOLD).text_size(px(l.ui_font_size)).truncate().child(room.name.clone()));
                if !shown {
                    body = body.child(row("rm-open".into()).child(icon("message-square", 14., p.muted)).child("Open").on_click(cx.listener(move |this, _, _, cx| {
                        close(this);
                        this.show_room(ix, cx);
                    })));
                }
                body = body.child(row("rm-popout".into()).child(icon("external-link", 14., p.muted)).child("Pop out").on_click(cx.listener(move |this, _, _, cx| {
                    close(this);
                    this.pop_out(ix, cx);
                })));
                if !shown && others_open {
                    for (id, icon_name, label, side) in [("rm-split", "columns-2", "Open beside", DropSide::Right), ("rm-stack", "rows-2", "Open below", DropSide::Bottom)] {
                        body = body.child(row(id.into()).child(icon(icon_name, 14., p.muted)).child(label).on_click(cx.listener(move |this, _, window, cx| {
                            close(this);
                            this.show_room_in_split(ix, side, window, cx);
                        })));
                    }
                }
                body = body.child(
                    row("rm-pin".into())
                        .child(icon(if pinned { "pin-off" } else { "pin" }, 14., p.muted))
                        .child(if pinned { "Unpin" } else { "Pin to top" })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            close(this);
                            this.toggle_pin(ix, cx);
                        })),
                );
                if config::config().read().settings.live_notifications {
                    let on = room.live_alert;
                    body = body.child(
                        row("rm-live".into())
                            .child(icon(if on { "bell-off" } else { "bell" }, 14., p.muted))
                            .child(if on { "Don't notify when live" } else { "Notify when live" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                close(this);
                                this.toggle_live_alert(ix, cx);
                            })),
                    );
                }

                // The room's channels: open the stream, or take one out of the merge.
                body = body.child(sep()).child(heading("CHANNELS".into()));
                let removable = room.channels.len() > 1;
                for ch in &room.channels {
                    let info = ch.info();
                    let url = info.url();
                    let key = ch.key.clone();
                    let weak = weak.clone();
                    body = body.child(
                        row(format!("rm-ch-{}-{}", info.platform.label(), info.id).into())
                            .child(platform_glyph(info.platform, 14.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().min_w_0().truncate().child(info.display_name.clone()))
                                    .when(info.live.is_some(), |d| d.child(div().flex_none().size(px(6.)).rounded_full().bg(c(p.live)))),
                            )
                            .child(icon("external-link", 12., p.faint))
                            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("Open on {}", info.platform.label()).into()), cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                close(this);
                                crate::rt::open_url(&url);
                                cx.notify();
                            }))
                            .when(removable, |d| {
                                d.child(
                                    div()
                                        .id(SharedString::from(format!("rm-unmerge-{:?}-{}", key.platform, key.id)))
                                        .rounded(px(3.))
                                        .hover(|s| s.bg(c(p.hover)))
                                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Remove from this chat".into()), cx))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.stop_propagation();
                                            let key = key.clone();
                                            let _ = weak.update(cx, |r, cx| r.remove_channel(&key, cx));
                                            this.persist(cx);
                                        }))
                                        .child(icon("x", 12., p.muted)),
                                )
                            }),
                    );
                }

                // Same section: channels found on other platforms, offered for merging, then a manual merge.
                for (si, cand) in room.suggestions.iter().enumerate() {
                    let info = cand.info.clone();
                    let linked = cand.source == crate::sister::SisterSource::SevenTvLinked;
                    let weak = weak.clone();
                    body = body.child(
                        row(format!("rm-sug-{si}").into())
                            .child(platform_glyph(info.platform, 14.))
                            // Dimmer than the room's own channels (the row already has its hover style).
                            .child(div().flex_1().min_w_0().truncate().text_color(c(p.text_dim)).child(info.display_name.clone()))
                            .child(div().text_size(px(10.5)).text_color(c(if linked { p.success } else { p.warning })).child(if linked { "7TV linked" } else { "same name" }))
                            .child(icon("plus", 13., p.accent))
                            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if linked { "Linked on 7TV · merge into this chat".into() } else { "Same name · merge into this chat".into() }), cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                close(this);
                                let info = info.clone();
                                let _ = weak.update(cx, |r, cx| r.add_channel(info, cx));
                                this.persist(cx);
                            })),
                    );
                }
                if room.detecting {
                    body = body.child(
                        div().flex().items_center().gap_2().px(px(8.)).h(px(26.)).text_size(px(11.5)).text_color(c(p.faint)).child(icon("loader-circle", 12., p.faint)).child("Searching other platforms…"),
                    );
                }
                let weak2 = weak.clone();
                body = body.child(row("rm-merge".into()).child(icon("combine", 14., p.muted)).child("Merge another channel…").on_click(cx.listener(move |this, _, window, cx| {
                    close(this);
                    this.open_add_dialog(Some(weak2.clone()), window, cx);
                })));
                // Folder: move to one, start one, or take it out.
                let folders = config::config().read().folders.clone();
                let current = room.folder.clone();
                body = body.child(sep()).child(heading("FOLDER".into()));
                for f in folders.iter().filter(|f| Some(&f.id) != current.as_ref()) {
                    let id = f.id.clone();
                    body = body.child(row(format!("rm-fd-{}", f.id).into()).child(icon("folder", 14., p.muted)).child(div().flex_1().truncate().child(format!("Move to {}", if f.title().is_empty() { self.folder_chats(&f.id, cx) } else { f.title().to_string() }))).on_click(
                        cx.listener(move |this, _, _, cx| {
                            close(this);
                            this.set_room_folder(ix, Some(id.clone()), cx);
                        }),
                    ));
                }
                body = body.child(row("rm-fd-new".into()).child(icon("folder-plus", 14., p.muted)).child("New folder").on_click(cx.listener(move |this, _, _, cx| {
                    close(this);
                    this.new_folder_with(ix, cx);
                })));
                if current.is_some() {
                    body = body.child(row("rm-fd-out".into()).child(icon("folder-minus", 14., p.muted)).child("Remove from folder").on_click(cx.listener(
                        move |this, _, _, cx| {
                            close(this);
                            this.set_room_folder(ix, None, cx);
                        },
                    )));
                }
                body = body
                    .child(sep())
                    .child(
                        row("rm-remove".into())
                            .text_color(c(p.danger))
                            .child(icon("trash", 14., p.danger))
                            .child("Remove channel")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                close(this);
                                this.remove_room(ix, cx);
                            })),
                    );
            }
            SideMenu::Folder(fi) => {
                let folder = config::config().read().folders.get(fi).cloned()?;
                match &self.renaming {
                    Some((Rename::Folder(ri), input, _)) if *ri == fi => {
                        body = body.child(heading("FOLDER NAME".into())).child(
                            div()
                                .p(px(4.))
                                .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                                    if ev.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.finish_rename(false, cx);
                                    }
                                }))
                                .child(Input::new(input)),
                        );
                    }
                    _ => {
                        let id = folder.id.clone();
                        body = body
                            .child(div().px(px(8.)).py(px(6.)).font_weight(FontWeight::BOLD).text_size(px(l.ui_font_size)).truncate().child(if folder.title().is_empty() { self.folder_chats(&folder.id, cx) } else { folder.title().to_string() }))
                            .child(
                                row("fd-toggle".into())
                                    .child(icon(if folder.expanded { "folder" } else { "folder-open" }, 14., p.muted))
                                    .child(if folder.expanded { "Collapse" } else { "Expand" })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        close(this);
                                        this.toggle_folder(&id, cx);
                                    })),
                            )
                            .child(row("fd-rename".into()).child(icon("pencil", 14., p.muted)).child(if folder.title().is_empty() { "Name it" } else { "Rename" }).on_click(cx.listener(
                                move |this, _, window, cx| this.start_rename(Rename::Folder(fi), window, cx),
                            )))
                            .child(sep())
                            .child(row("fd-ungroup".into()).child(icon("folder-minus", 14., p.muted)).child("Ungroup").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    close(this);
                                    this.ungroup_folder(fi, cx);
                                },
                            )));
                    }
                }
            }
            SideMenu::Search => {
                let (input, _) = self.search.as_ref()?;
                let results = self.search_results(cx);
                let query = input.read(cx).value().trim().to_string();
                body = body.min_w(px(280.)).child(
                    div()
                        .p(px(4.))
                        .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                            if ev.keystroke.key == "escape" {
                                cx.stop_propagation();
                                this.close_search();
                                cx.notify();
                            }
                        }))
                        .child(Input::new(input)),
                );
                for (n, ix) in results.iter().copied().enumerate() {
                    let r = self.rooms[ix].read(cx);
                    let url = r.primary().and_then(|c| c.info().avatar_url).unwrap_or_default();
                    body = body.child(
                        row(format!("search-{ix}").into())
                            .when(n == 0 && !query.is_empty(), |d| d.bg(c(p.hover)))
                            .child(room_avatar(&url, &r.name, 20.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().min_w_0().truncate().child(r.name.clone()))
                                    .when(r.is_live(), |d| d.child(div().flex_none().size(px(6.)).rounded_full().bg(c(p.live)))),
                            )
                            .children(r.platforms().into_iter().map(|pl| platform_glyph(pl, 12.)))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.close_search();
                                this.show_room(ix, cx);
                            })),
                    );
                }
                if !query.is_empty() {
                    body = body.child(sep()).child(
                        row("search-add".into())
                            .child(icon("plus", 14., p.accent))
                            .child(div().flex_1().truncate().text_color(c(p.text_dim)).child(format!("Add “{query}” as a new channel")))
                            .on_click(cx.listener(|this, _, window, cx| this.search_add(window, cx))),
                    );
                }
            }
            SideMenu::Layout(i) => {
                let layout = config::config().read().layouts.get(i).cloned()?;
                match &self.renaming {
                    Some((Rename::Layout(ri), input, _)) if *ri == i => {
                        body = body.child(heading("RENAME LAYOUT".into())).child(
                            div()
                                .p(px(4.))
                                .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                                    if ev.keystroke.key == "escape" {
                                        cx.stop_propagation();
                                        this.finish_rename(false, cx);
                                    }
                                }))
                                .child(Input::new(input)),
                        );
                    }
                    _ => {
                        body = body
                            .child(div().px(px(8.)).py(px(6.)).font_weight(FontWeight::BOLD).text_size(px(l.ui_font_size)).truncate().child(layout.name.clone()))
                            .child(row("ly-open".into()).child(icon("columns-3", 14., p.muted)).child("Open layout").on_click(cx.listener(
                                move |this, _, window, cx| {
                                    close(this);
                                    this.restore_layout(i, window, cx);
                                },
                            )))
                            .child(row("ly-rename".into()).child(icon("pencil", 14., p.muted)).child("Rename").on_click(cx.listener(
                                move |this, _, window, cx| this.start_rename(Rename::Layout(i), window, cx),
                            )))
                            .child(sep())
                            .child(row("ly-delete".into()).text_color(c(p.danger)).child(icon("trash", 14., p.danger)).child("Delete layout").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    close(this);
                                    this.delete_layout(i, cx);
                                }),
                            ));
                    }
                }
            }
        }

        let panel = div()
            .id("side-menu")
            .occlude()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(l.radius))
            .shadow_lg()
            .text_color(c(p.text))
            .child(body);
        Some(gpui_kit::anchored().position(at).anchor(anchor).snap_to_window_with_margin(px(8.)).child(panel).into_any_element())
    }

    /// Whether there are splits that aren't a saved layout yet.
    fn can_save_layout(&self, cx: &App) -> bool {
        let (shown, _) = self.arrangement(cx);
        let current: Vec<String> = shown.iter().map(|s| s.key(cx)).collect();
        current.len() > 1 && !config::config().read().layouts.iter().any(|ly| ly.rooms == current)
    }

    fn render_layouts(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let l = lay();
        let width = bar_size();
        let layouts = config::config().read().layouts.clone();
        let (shown, slots) = self.arrangement(cx);
        if layouts.is_empty() {
            return None;
        }
        let current: Vec<String> = shown.iter().map(|s| s.key(cx)).collect();
        let below = slots_apart(&slots).2;
        let across = side().horizontal();
        let mut col = div().flex().flex_none().items_center().gap(px(2.)).border_color(c(p.border_soft));
        col = if across { col.h_full().px_1().border_r_1() } else { col.flex_col().py_1().border_b_1() };
        for (i, layout) in layouts.iter().enumerate() {
            let stacked = slots_from(&layout.weights, &layout.heights, &layout.below);
            let active = layout.rooms == current && slots_apart(&stacked).2 == below;
            let tip: SharedString = match layout.rooms.iter().filter(|k| *k != MENTIONS_KEY).count() {
                1 => format!("{} · 1 chat", layout.name).into(),
                n => format!("{} · {n} chats", layout.name).into(),
            };
            col = col.child(
                div()
                    .id(("layout", i))
                    .flex()
                    .justify_center()
                    .items_center()
                    .when(!across, |d| d.w(px(width - 12.)).py(px(5.)))
                    .when(across, |d| d.h(px(width - 12.)).px(px(5.)))
                    .rounded(px(l.radius))
                    .cursor_pointer()
                    .when(active, |d| d.bg(c(p.elevated_2)))
                    .when(!active, |d| d.hover(|s| s.bg(c(p.hover))))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
                    .on_click(cx.listener(move |this, _, window, cx| this.restore_layout(i, window, cx)))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                            let (at, anchor) = menu_spot(ev.position, false, window);
                            this.open_menu(SideMenu::Layout(i), at, anchor, cx)
                        }),
                    )
                    .child(icon("columns-3", 16., if active { p.accent } else { p.muted })),
            );
        }
        Some(col.into_any_element())
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .p_4()
            .bg(c(p.bg))
            .child(gpui_kit::img("logo.png").size(px(72.)))
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(c(p.text)).child("PeepoChat"))
            .child(
                div()
                    .max_w(px(440.))
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(c(p.muted))
                    .child("Twitch, Kick and YouTube chat in one place."),
            )
            .child(widgets::button("welcome-add", "Add a channel", true).on_click(cx.listener(|this, _, window, cx| this.open_add_dialog(None, window, cx))))
            .into_any_element()
    }
}

fn toggle_live_only(cx: &mut Context<Workspace>) {
    {
        let mut cfg = config::config().write();
        cfg.settings.live_only = !cfg.settings.live_only;
    }
    config::save();
    cx.notify();
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::images::set_animations_enabled(config::config().read().settings.animate_emotes);
        let p = pal();
        let l = lay();
        let t = th();

        let width = f32::from(window.viewport_size().width);
        if by_name() && !side().horizontal() {
            self.fit_names(window, cx);
        }
        let full_sidebar = bar_size();
        let target = if config::config().read().settings.sidebar_expanded { full_sidebar } else { 0. };
        let sidebar_w = self.animate_sidebar(target, window);
        let n = self.panes.len().max(1);
        let slots = self.slots(cx);
        let columns = splits::columns(&slots);
        let total_width: f32 = columns.iter().map(|c| slots[c.start].width).sum::<f32>().max(0.01);
        let edge = side();
        let row_w = width - if edge.horizontal() { 0. } else { sidebar_w } - 5.0 * (columns.len().max(1) as f32 - 1.0);

        // Hand each pane its layout props before it renders.
        let choices: Vec<(usize, String, bool, Vec<crate::model::Platform>)> = self
            .rooms
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let r = r.read(cx);
                (i, r.name.clone(), r.is_live(), r.platforms())
            })
            .collect();
        let focused = self.focused;
        for (i, (pane, _)) in self.panes.iter().enumerate() {
            let choices = choices.clone();
            let room_ix = pane.read(cx).room.as_ref().and_then(|r| self.rooms.iter().position(|x| x == r));
            let column_width = columns.iter().find(|c| c.contains(&i)).map_or(1., |c| slots[c.start].width);
            // Panes are cached views: only redraw one when what it shows changed.
            pane.update(cx, |pn, cx| {
                let compact = row_w * column_width / total_width < NARROW_PANE;
                let changed = pn.room_ix != room_ix || pn.compact != compact || pn.focused != (i == focused) || pn.closable != (n > 1) || pn.choices != choices;
                pn.room_ix = room_ix;
                pn.compact = compact;
                pn.focused = i == focused;
                pn.closable = n > 1;
                pn.multi = n > 1;
                pn.choices = choices;
                // What's beside the sidebar button leaves room for it: the last split's message box when the sidebar is on the right, the first split's header when it's on top, else the message box at the bottom of the first column.
                let button = SIDEBAR_BUTTON_W + 6.;
                let right = edge == config::SidebarSide::Right;
                let top = edge == config::SidebarSide::Top;
                let gutter = if columns.first().is_some_and(|c| i + 1 == c.end) && !right && !top { button } else { 0. };
                let gutter_top = if i == 0 && top { button } else { 0. };
                let gutter_right = if i + 1 == n && right { button } else { 0. };
                let changed = changed || pn.gutter != gutter || pn.gutter_right != gutter_right || pn.gutter_top != gutter_top;
                pn.gutter = gutter;
                pn.gutter_right = gutter_right;
                pn.gutter_top = gutter_top;
                if changed {
                    cx.notify();
                }
            });
        }

        let titlebar = self.render_titlebar(cx);
        let sidebar = (sidebar_w > 0.5).then(|| {
            let slot = div().flex_none().overflow_hidden();
            let (slot, style) = if edge.horizontal() {
                (slot.w_full().h(px(sidebar_w)), gpui_kit::StyleRefinement::default().w_full().h(px(full_sidebar)))
            } else {
                (slot.h_full().w(px(sidebar_w)), gpui_kit::StyleRefinement::default().h_full().w(px(full_sidebar)))
            };
            slot.child(gpui_kit::AnyView::from(self.sidebar.clone()).cached(style)).into_any_element()
        });
        let handle = self.render_sidebar_handle(sidebar_w, full_sidebar, cx);
        self.sync_popup(window, cx);
        let pages = self.mention_pages(cx);
        if !pages.is_empty() {
            let rooms: std::collections::HashMap<crate::model::ChannelKey, WeakEntity<Room>> =
                self.rooms.iter().flat_map(|r| r.read(cx).channels.iter().map(|c| (c.key.clone(), r.downgrade())).collect::<Vec<_>>()).collect();
            for page in pages {
                page.update(cx, |pg, _| pg.rooms = rooms.clone());
            }
        }
        let main: AnyElement = if let Some((page, _)) = &self.mentions_page {
            div().flex().flex_1().min_w_0().h_full().child(page.clone()).into_any_element()
        } else if self.rooms.is_empty() && n == 1 {
            self.render_welcome(cx)
        } else {
            let mut row = div()
                .id("pane-row")
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .on_drag_move(cx.listener(|this, e: &gpui_kit::DragMoveEvent<DividerDrag>, _, cx| {
                    let i = e.drag(cx).0;
                    let x = f32::from(e.event.position.x - e.bounds.left());
                    this.resize(i, x, f32::from(e.bounds.size.width), cx);
                }));
            // Each divider is a thin line in a wider strip to grab.
            let even_out = |d: gpui_kit::Stateful<gpui_kit::Div>, cx: &mut Context<Self>| {
                d.group("divider").flex().flex_none().items_center().justify_center().bg(c(p.bg)).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Double-click to even out".into()), cx)).on_click(cx.listener(
                    |this, ev: &gpui_kit::ClickEvent, _, cx| {
                        if ev.click_count() >= 2 {
                            this.reset_sizes(cx);
                        }
                    },
                ))
            };
            for (ci, column) in columns.iter().enumerate() {
                if ci > 0 {
                    row = row.child(
                        even_out(div().id(("divider", ci)), cx)
                            .w(px(5.))
                            .h_full()
                            .cursor_col_resize()
                            .child(div().w(px(1.)).h_full().bg(c(p.border)).group_hover("divider", |s| s.w(px(3.)).bg(c(p.accent))))
                            .on_drag(DividerDrag(ci - 1), |_, _, _, cx| {
                                RESIZING.store(true, std::sync::atomic::Ordering::Relaxed);
                                cx.new(|_| NoPreview)
                            }),
                    );
                }
                let here = column.clone();
                // Out of 100, because shares that add up to less than 1 wouldn't fill it.
                let total_height: f32 = slots[column.clone()].iter().map(|s| s.height).sum::<f32>().max(0.01);
                let mut stack = div()
                    .id(("pane-column", ci))
                    .flex()
                    .flex_col()
                    .h_full()
                    .min_w_0()
                    .flex_grow(slots[column.start].width / total_width * 100.)
                    .flex_shrink(1.)
                    .flex_basis(px(0.))
                    .on_drag_move(cx.listener(move |this, e: &gpui_kit::DragMoveEvent<StackDrag>, _, cx| {
                        let i = e.drag(cx).0;
                        if here.contains(&i) {
                            let y = f32::from(e.event.position.y - e.bounds.top());
                            this.resize_stacked(i, y, f32::from(e.bounds.size.height), cx);
                        }
                    }));
                for i in column.clone() {
                    if i > column.start {
                        stack = stack.child(
                            even_out(div().id(("stack-divider", i)), cx)
                                .h(px(5.))
                                .w_full()
                                .cursor_row_resize()
                                .child(div().h(px(1.)).w_full().bg(c(p.border)).group_hover("divider", |s| s.h(px(3.)).bg(c(p.accent))))
                                .on_drag(StackDrag(i - 1), |_, _, _, cx| {
                                    RESIZING.store(true, std::sync::atomic::Ordering::Relaxed);
                                    cx.new(|_| NoPreview)
                                }),
                        );
                    }
                    // A cached view: redrawn only when the pane itself changes.
                    let style = gpui_kit::StyleRefinement::default().flex().w_full().min_h_0().flex_grow(slots[i].height / total_height * 100.).flex_shrink(1.).flex_basis(px(0.));
                    stack = stack.child(gpui_kit::AnyView::from(self.panes[i].0.clone()).cached(style));
                }
                row = row.child(stack);
            }
            row.into_any_element()
        };

        let root = div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.bg))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .capture_any_mouse_down(blur_on_click)
            .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                let m = &ev.keystroke.modifiers;
                // Enter with nothing else taking keys: type in the focused split.
                if ev.keystroke.key == "enter" && !m.modified() && this.mentions_page.is_none() && this.add_dialog.is_none() && this.search.is_none() {
                    if let Some((pane, _)) = this.panes.get(this.focused) {
                        cx.stop_propagation();
                        pane.update(cx, |p, cx| p.focus_composer(window, cx));
                    }
                    return;
                }
                let ctrl = m.control || m.platform;
                if ctrl && !m.alt {
                    let key = ev.keystroke.key.as_str();
                    let handled = match key {
                        "=" | "+" => {
                            this.zoom_by(0.1, cx);
                            true
                        }
                        "-" => {
                            this.zoom_by(-0.1, cx);
                            true
                        }
                        "0" => {
                            this.zoom_by(0., cx);
                            true
                        }
                        "t" if !m.shift => {
                            this.open_add_dialog(None, window, cx);
                            true
                        }
                        "w" if !m.shift => {
                            let ix = this.focused;
                            this.close_pane(ix, cx);
                            true
                        }
                        "," => {
                            this.open_settings(SettingsPage::Accounts, None, cx);
                            true
                        }
                        "tab" => {
                            let order = this.room_order(cx);
                            let current = this.panes.get(this.focused).and_then(|(p, _)| p.read(cx).room.clone()).and_then(|r| this.rooms.iter().position(|x| *x == r));
                            let pos = current.and_then(|c| order.iter().position(|&o| o == c));
                            let n = order.len();
                            if n > 0 {
                                let next = match pos {
                                    Some(p) if m.shift => order[(p + n - 1) % n],
                                    Some(p) => order[(p + 1) % n],
                                    None => order[0],
                                };
                                this.show_room(next, cx);
                            }
                            true
                        }
                        d if d.len() == 1 && ('1'..='9').contains(&d.chars().next().unwrap_or('0')) => {
                            let n = d.parse::<usize>().unwrap_or(1);
                            let order = this.room_order(cx);
                            // Ctrl+9 is always the last chat, like browser tabs.
                            let pick = if n == 9 { order.last().copied() } else { order.get(n - 1).copied() };
                            if let Some(ix) = pick {
                                this.show_room(ix, cx);
                            }
                            true
                        }
                        _ => false,
                    };
                    if handled {
                        cx.stop_propagation();
                        cx.notify();
                        return;
                    }
                }
                if ev.keystroke.key == "f" && (m.control || m.platform) && !m.shift {
                    cx.stop_propagation();
                    if let Some((pane, _)) = this.panes.get(this.focused) {
                        pane.update(cx, |p, cx| p.open_search(window, cx));
                    }
                }
                if ev.keystroke.key == "k" && (m.control || m.platform) {
                    cx.stop_propagation();
                    // Beside the start of the sidebar, or the top left corner while it's hidden.
                    let corner = gpui_kit::point(px(12.), px(lay().titlebar_height + 8.));
                    let (at, anchor) = if config::config().read().settings.sidebar_expanded { menu_spot(corner + gpui_kit::point(px(8.), px(8.)), false, window) } else { (corner, gpui_kit::Anchor::TopLeft) };
                    this.open_search(at, anchor, window, cx);
                }
            }))
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| {
                if RESIZING.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    this.persist(cx);
                    cx.notify();
                }
            }))
            .child(autoscroll::watch(window))
            .child(titlebar)
            .child({
                // The sidebar goes first on the left and top, last on the right and bottom.
                let body = div().relative().flex().flex_1().min_h_0().when(edge.horizontal(), |d| d.flex_col());
                let body = match edge {
                    config::SidebarSide::Left | config::SidebarSide::Top => body.children(sidebar).child(main),
                    config::SidebarSide::Right | config::SidebarSide::Bottom => body.child(main).children(sidebar),
                };
                body.child(handle)
            });

        #[cfg(target_family = "wasm")]
        let root = root.children(self.render_card_overlay(window, cx)).children(self.render_settings_overlay(window, cx));
        let root = root.child(select::watch());
        #[cfg(windows)]
        let root = root.child(pointer::watch());
        root.children(popup::layer(window))
    }
}

fn close(this: &mut Workspace) {
    this.menu = None;
}

/// What the workspace shows in a pop-up.
#[derive(Clone, Copy, PartialEq, Debug)]
enum WsPopup {
    Dialog(gpui_kit::EntityId),
    Menu(SideMenu, gpui_kit::Point<gpui_kit::Pixels>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SideMenu {
    Filter,
    Account,
    /// Right-click menu of a channel in the sidebar (index into rooms).
    Room(usize),
    /// Right-click menu of a saved layout.
    Layout(usize),
    /// Right-click menu of a sidebar folder (index into folders).
    Folder(usize),
    /// Channel search (Ctrl+K).
    Search,
}

/// What a layout or folder rename applies to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rename {
    Layout(usize),
    Folder(usize),
}

/// One row of the sidebar.
enum Entry {
    Room(usize),
    Folder(String, Vec<usize>),
    /// Count of chats hidden by the Live-only filter.
    Hidden(usize),
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum DropTarget {
    Room(usize),
    Folder(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DropPos {
    Before,
    Into,
    After,
}

/// Saved shares as places. What's missing (older settings had only widths) is filled in.
/// What a split shows.
enum Shown {
    Chat(Entity<Room>),
    Mentions,
}

/// Mentions among a saved layout's room keys.
const MENTIONS_KEY: &str = "mentions";

impl Shown {
    fn room(&self) -> Option<&Entity<Room>> {
        match self {
            Shown::Chat(room) => Some(room),
            Shown::Mentions => None,
        }
    }

    fn key(&self, cx: &App) -> String {
        self.room().map_or(MENTIONS_KEY.into(), |r| r.read(cx).key())
    }
}

fn slots_from(widths: &[f32], heights: &[f32], below: &[bool]) -> Vec<Slot> {
    let at = |i: usize| Slot { width: widths[i].max(0.05), height: heights.get(i).copied().unwrap_or(1.).max(0.05), below: i > 0 && below.get(i).copied().unwrap_or(false) };
    (0..widths.len()).map(at).collect()
}

fn slots_apart(slots: &[Slot]) -> (Vec<f32>, Vec<f32>, Vec<bool>) {
    (slots.iter().map(|s| s.width).collect(), slots.iter().map(|s| s.height).collect(), slots.iter().map(|s| s.below).collect())
}

/// A sidebar folder being dragged to a new place.
#[derive(Clone)]
struct DraggedFolder {
    id: String,
    name: String,
    count: usize,
}

impl Render for DraggedFolder {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        div()
            // Drawn outside the window's tree, so it needs its own font.
            .font_family(SharedString::from(th().fonts.ui.clone()))
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(px(lay().radius))
            .bg(c(p.elevated_2))
            .border_1()
            .border_color(c(p.accent))
            .shadow_lg()
            .opacity(0.92)
            .child(icon("folder", 16., p.accent))
            .child(div().text_size(px(13.)).text_color(c(p.text)).child(if self.name.is_empty() { self.count.to_string() } else { format!("{} ({})", self.name, self.count) }))
    }
}

/// Invisible drop areas over a sidebar chat or folder while a chat is dragged:
/// the top and bottom edges reorder, the middle groups into a folder.
/// Show or hide the sidebar.
fn toggle_sidebar(cx: &mut Context<Workspace>) {
    {
        let mut cfg = config::config().write();
        cfg.settings.sidebar_expanded = !cfg.settings.sidebar_expanded;
    }
    config::save();
    cx.notify();
}

/// Whether the sidebar lists chats by name instead of picture.
fn by_name() -> bool {
    config::config().read().settings.sidebar_names
}

/// Narrowest a list of names gets, so the buttons around it still fit.
const NAMES_MIN: f32 = 84.;

/// How wide the sidebar is when it lists names: see `Workspace::fit_names`.
static NAMES_WIDTH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(132f32.to_bits());

/// How big the account's picture is at the end of the sidebar.
fn end_avatar() -> f32 {
    if by_name() { 22. } else { 28. }
}

/// How tall a name is when the sidebar lists them along the top or bottom.
const TAB_HEIGHT: f32 = 28.;

/// How much room the rows of names take along the top or bottom, measured as they're drawn.
static TABS_HEIGHT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Measures the element it's in, which holds the rows of names.
fn measure_tabs() -> impl IntoElement {
    use std::sync::atomic::Ordering;
    gpui_kit::canvas(
        |bounds, window, _| {
            // However many there are, chat keeps most of the window.
            let most = f32::from(window.viewport_size().height) * 0.4;
            let height = f32::from(bounds.size.height).min(most).to_bits();
            if TABS_HEIGHT.swap(height, Ordering::Relaxed) != height {
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// The sidebar's width, or its height along the top or bottom.
fn bar_size() -> f32 {
    let compact = lay().sidebar_compact_width;
    match (by_name(), side().horizontal()) {
        (false, _) => compact,
        (true, true) => compact.min(44.).max(f32::from_bits(TABS_HEIGHT.load(std::sync::atomic::Ordering::Relaxed))),
        (true, false) => f32::from_bits(NAMES_WIDTH.load(std::sync::atomic::Ordering::Relaxed)),
    }
}

/// Which edge the sidebar is on.
pub fn side() -> config::SidebarSide {
    config::config().read().settings.sidebar_side
}

/// Where a sidebar menu opens: just past the sidebar, beside what was clicked at `pos`. `end` is for the account button at the far end, whose menu opens back toward the chats.
fn menu_spot(pos: gpui_kit::Point<gpui_kit::Pixels>, end: bool, window: &Window) -> (gpui_kit::Point<gpui_kit::Pixels>, gpui_kit::Anchor) {
    use gpui_kit::Anchor;
    let l = lay();
    let past = px(bar_size() + 6.);
    let view = window.viewport_size();
    // With names on several rows, next to the one clicked instead.
    let rows = side().horizontal() && by_name() && !end;
    let along = |v: gpui_kit::Pixels| if end { v + px(14.) } else { v - px(8.) };
    match side() {
        config::SidebarSide::Left => (gpui_kit::point(past, along(pos.y)), if end { Anchor::BottomLeft } else { Anchor::TopLeft }),
        config::SidebarSide::Right => (gpui_kit::point(view.width - past, along(pos.y)), if end { Anchor::BottomRight } else { Anchor::TopRight }),
        config::SidebarSide::Top => (gpui_kit::point(along(pos.x), if rows { pos.y + px(14.) } else { px(l.titlebar_height) + past }), if end { Anchor::TopRight } else { Anchor::TopLeft }),
        config::SidebarSide::Bottom => (gpui_kit::point(along(pos.x), if rows { pos.y - px(14.) } else { view.height - past }), if end { Anchor::BottomRight } else { Anchor::BottomLeft }),
    }
}

fn drop_zones(target: DropTarget, cx: &mut Context<Workspace>) -> impl IntoElement {
    let p = pal();
    let across = side().horizontal();
    let zone = |pos: DropPos, cx: &mut Context<Workspace>| {
        let target = target.clone();
        div()
            .id(SharedString::from(format!("drop-{target:?}-{pos:?}")))
            .when(!across, |d| d.w_full())
            .when(across, |d| d.h_full())
            .when(pos == DropPos::Into, |d| d.flex_1())
            .when(pos != DropPos::Into && !across, |d| d.h(gpui_kit::relative(0.28)))
            .when(pos != DropPos::Into && across, |d| d.w(gpui_kit::relative(0.28)))
            // Before and after are above and below in a column, left and right in a row.
            .drag_over::<DraggedRoom>(move |s, _, _, _| match (pos, across) {
                (DropPos::Before, false) => s.border_t_2().border_color(c(p.accent)),
                (DropPos::After, false) => s.border_b_2().border_color(c(p.accent)),
                (DropPos::Before, true) => s.border_l_2().border_color(c(p.accent)),
                (DropPos::After, true) => s.border_r_2().border_color(c(p.accent)),
                (DropPos::Into, _) => s.bg(c(p.accent_soft)).rounded(px(8.)),
            })
            .on_drop({
                let target = target.clone();
                cx.listener(move |this, d: &DraggedRoom, _, cx| this.move_room(d.ix, target.clone(), pos, cx))
            })
            // A dragged folder only goes before or after: the middle shows as "before".
            .drag_over::<DraggedFolder>(move |s, _, _, _| match (pos, across) {
                (DropPos::After, false) => s.border_b_2().border_color(c(p.accent)),
                (_, false) => s.border_t_2().border_color(c(p.accent)),
                (DropPos::After, true) => s.border_r_2().border_color(c(p.accent)),
                (_, true) => s.border_l_2().border_color(c(p.accent)),
            })
            .on_drop({
                let target = target.clone();
                cx.listener(move |this, d: &DraggedFolder, _, cx| this.move_folder(&d.id, target.clone(), pos, cx))
            })
    };
    div().absolute().inset_0().flex().when(!across, |d| d.flex_col()).child(zone(DropPos::Before, cx)).child(zone(DropPos::Into, cx)).child(zone(DropPos::After, cx))
}

/// A chat's avatar, or its first letter when there is none.
fn room_avatar(url: &str, name: &str, size: f32) -> AnyElement {
    if url.is_empty() {
        let p = pal();
        div()
            .size(px(size))
            .rounded_full()
            .bg(c(p.elevated_2))
            .flex()
            .items_center()
            .justify_center()
            .text_size(px((size * 0.45).max(8.)))
            .text_color(c(p.text))
            .font_weight(FontWeight::BOLD)
            .child(name.chars().next().unwrap_or('?').to_uppercase().to_string())
            .into_any_element()
    } else {
        crate::images::remote_image(url.to_string(), size, size, size / 2.).into_any_element()
    }
}

pub fn compact_number(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}K", n as f64 / 1_000.0).replace(".0K", "K"),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0).replace(".0M", "M"),
    }
}

/// A chat in a window of its own.
struct Popout {
    pane: Entity<Pane>,
    title: SharedString,
}

impl Render for Popout {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let l = lay();
        let t = th();
        let titlebar = TitleBar::new()
            .h(px(32.))
            .when(!cfg!(target_os = "macos"), |t| t.pl(px(12.)))
            .bg(c(p.panel))
            .border_color(c(p.border_soft))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(gpui_kit::img("logo.png").size(px(16.)).flex_none())
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.muted)).child(self.title.clone())),
            );
        let root = div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.bg))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .capture_any_mouse_down(blur_on_click)
            .child(autoscroll::watch(window))
            .child(titlebar)
            .child(div().flex().flex_1().min_h_0().child(self.pane.clone()));
        let root = root.child(select::watch());
        #[cfg(windows)]
        let root = root.child(pointer::watch());
        root.children(popup::layer(window))
    }
}

/// A left click first lets go of the focused text box; a click on a text box focuses it again right after, so clicking the chat or empty space leaves nothing focused (Enter goes back to the message box).
fn blur_on_click(ev: &gpui_kit::MouseDownEvent, window: &mut Window, cx: &mut App) {
    // A click in the app closes any open menu, like outside a native one.
    popup::close_all(cx);
    if ev.button == MouseButton::Left {
        window.blur(cx);
    }
}

/// Whether the main window has focus (whisper notifications only show when it doesn't).
/// Whether the user is in one of the app's windows.
pub fn in_front(cx: &mut App) -> bool {
    // A window that can't be asked is busy handling input, so it is in front.
    !crate::background::hidden() && cx.active_window().is_some_and(|w| w.update(cx, |_, window, _| window.is_window_active()).unwrap_or(true))
}
