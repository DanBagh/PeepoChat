//! The user card: a chatter's profile, moderation and messages in a window of
//! its own that can be dragged anywhere, like Chatterino. It closes when it
//! loses focus unless pinned, so opening another card replaces it.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyElement, App, Context, Entity, Focusable, FontWeight, InteractiveElement, IntoElement, ListAlignment,
    ListState, ParentElement, Pixels, Point, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Task, WeakEntity, Window, div,
    list, prelude::*, px,
};

#[cfg(not(target_family = "wasm"))]
use gpui_kit::WindowOptions;

use crate::config;
use crate::model::{Author, ChannelKey, ChatMessage, Platform};
use crate::platforms::moderation::UnbanRequest;
use crate::platforms::users::{ModAccess, ModAction, Role, UserProfile, short_duration};
use crate::ui::compact_number;
use crate::ui::message::{RowCtx, render_dated};
use crate::ui::room::Room;
use crate::ui::select::{self, SelectList};
use crate::ui::theme::*;
use crate::ui::widgets::{self, TooltipContent, TooltipView, icon, icon_button, platform_glyph};

#[cfg(target_family = "wasm")]
thread_local! {
    /// A card asked for in the browser, where it opens inside the page: the
    /// workspace picks it up at its next render (see `ui::Workspace`).
    static REQUEST: std::cell::RefCell<Option<(WeakEntity<Room>, Author, Point<Pixels>)>> = const { std::cell::RefCell::new(None) };
    /// The unban requests that card is for.
    static ASKING: std::cell::RefCell<Option<Requests>> = const { std::cell::RefCell::new(None) };
}

/// The card asked for since the last call, with where it was asked for.
#[cfg(target_family = "wasm")]
pub fn take_request() -> Option<(WeakEntity<Room>, Author, Point<Pixels>)> {
    REQUEST.with(|r| r.borrow_mut().take())
}

/// Open a user card around `at` (page coordinates). The browser has a
/// single window, so there the card opens inside the page.
#[cfg(target_family = "wasm")]
pub fn open_user_card(room: WeakEntity<Room>, author: Author, _from: &Window, at: Point<Pixels>, cx: &mut App) {
    open(room, author, None, _from, at, cx);
}

#[cfg(target_family = "wasm")]
fn open(room: WeakEntity<Room>, author: Author, requests: Option<Requests>, _from: &Window, at: Point<Pixels>, cx: &mut App) {
    ASKING.with(|r| *r.borrow_mut() = requests);
    REQUEST.with(|r| *r.borrow_mut() = Some((room, author, at)));
    cx.refresh_windows();
}

/// How big a new card is: about what Chatterino's takes, with room for the moderation row when there is one.
pub fn card_size(room: &WeakEntity<Room>, author: &Author, cx: &App) -> gpui_kit::Size<Pixels> {
    // A name without a recent message has no id yet; the row still comes once the profile loads.
    let mut author = author.clone();
    if author.id.is_empty() {
        author.id = "?".into();
    }
    let moderate = room.upgrade().is_some_and(|r| r.read(cx).mod_access(&author, Role::of(&author)) != ModAccess::Hidden);
    #[cfg(target_family = "wasm")]
    let more = if ASKING.with(|r| r.borrow().is_some()) { 90. } else { 0. };
    #[cfg(not(target_family = "wasm"))]
    let more = 0.;
    gpui_kit::size(px(380.), px(more + if moderate { 500. } else { 440. }))
}

/// Open a user card window around `at` (in `from`'s coordinates).
#[cfg(not(target_family = "wasm"))]
pub fn open_user_card(room: WeakEntity<Room>, author: Author, from: &Window, at: Point<Pixels>, cx: &mut App) {
    open(room, author, None, from, at, cx);
}

/// Open the card of someone asking to be unbanned, to decide with their messages in view. The card then goes on to the others who asked.
pub fn open_unban_requests(room: WeakEntity<Room>, channel: ChannelKey, list: Vec<UnbanRequest>, at_ix: usize, from: &Window, at: Point<Pixels>, cx: &mut App) {
    let Some(author) = list.get(at_ix).map(|r| requester(&channel, r)) else { return };
    open(room, author, Some(Requests { channel, list, at: at_ix, busy: false }), from, at, cx);
}

/// People waiting for an answer, and which of them the card is showing.
struct Requests {
    channel: ChannelKey,
    list: Vec<UnbanRequest>,
    at: usize,
    busy: bool,
}

fn requester(channel: &ChannelKey, r: &UnbanRequest) -> Author {
    Author { platform: channel.platform, id: r.user_id.clone(), login: r.login.clone(), display_name: r.name.clone().into(), color: None, badges: Vec::new(), paint: None }
}

#[cfg(not(target_family = "wasm"))]
fn open(room: WeakEntity<Room>, author: Author, requests: Option<Requests>, from: &Window, at: Point<Pixels>, cx: &mut App) {
    let mut size = card_size(&room, &author, cx);
    if requests.is_some() {
        size.height += px(90.);
    }
    let (bounds, display_id) = crate::ui::place::around(from, at, size, cx);
    let options = WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(gpui_kit::size(px(300.), px(320.))),
        focus: true,
        titlebar: Some(gpui_kit::TitlebarOptions { title: Some(format!("{} - PeepoChat", author.display_name).into()), ..TitleBar::title_bar_options() }),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| {
        let mut card = UserCard::new(room, author, window, cx);
        card.requests = requests;
        card
    })).detach_and_log_err(cx);
}

pub struct UserCard {
    room: WeakEntity<Room>,
    author: Author,
    profile: Option<UserProfile>,
    /// Result of the last moderation action.
    note: Option<(bool, String)>,
    pinned: bool,
    /// Set once the window has had focus; only then does losing it close the card.
    was_active: bool,
    /// The chatter's messages, oldest first.
    messages: Vec<Arc<ChatMessage>>,
    seen: HashSet<String>,
    /// Row 0 is the "older messages" status row, then one row per message.
    list: ListState,
    /// Months of logs still to load, newest first (None until asked).
    months: Option<Vec<(u32, u32)>>,
    loading: bool,
    /// Why there is nothing older to load.
    end_note: Option<String>,
    /// The chatter's role in the channel.
    role: Role,
    /// Your note on them, while you're writing it.
    editing: Option<(Entity<InputState>, Subscription)>,
    /// Block was pressed once; it asks first.
    confirm_block: bool,
    requests: Option<Requests>,
    _tasks: Vec<Task<()>>,
    _subs: Vec<Subscription>,
}

/// Sent by a card shown inside the page (the browser build) when it closes.
pub enum CardEvent {
    Close,
}

impl gpui_kit::EventEmitter<CardEvent> for UserCard {}

fn key_of(m: &Arc<ChatMessage>) -> String {
    if m.id.is_empty() { format!("{:p}", Arc::as_ptr(m)) } else { m.id.clone() }
}

impl UserCard {
    /// Whether the card stays open when something else is clicked.
    pub fn pinned(&self) -> bool {
        self.pinned
    }

    /// Close the card: its window on the desktop, its panel in the page.
    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(target_family = "wasm")]
        {
            let _ = window;
            cx.emit(CardEvent::Close);
        }
        #[cfg(not(target_family = "wasm"))]
        {
            let _ = cx;
            window.remove_window();
        }
    }

    pub(crate) fn new(room: WeakEntity<Room>, author: Author, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subs = Vec::new();
        // Close when another window takes focus, unless pinned. In the page
        // (browser build) a click outside the card does that instead.
        #[cfg(not(target_family = "wasm"))]
        subs.push(cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if crate::ui::popup::is_open() {
                // A clicked message menu took activation (Windows); the card stays.
                crate::ui::popup::owner_deactivated(cx);
            } else if this.was_active && !this.pinned {
                window.remove_window();
            }
        }));
        #[cfg(target_family = "wasm")]
        let _ = window;
        let mut messages = Vec::new();
        let mut channel = None;
        let mut state = None;
        if let Some(r) = room.upgrade() {
            let r_ref = r.read(cx);
            messages = r_ref.messages_by(&author);
            channel = r_ref.channel_on(author.platform);
            state = r_ref.channels.iter().find(|c| c.key.platform == author.platform).cloned();
            // New messages from this chatter show up live.
            subs.push(cx.observe(&r, |this, room, cx| this.pull_new(&room, cx)));
        }
        let seen = messages.iter().map(key_of).collect();
        let list = ListState::new(messages.len() + 1, ListAlignment::Bottom, px(400.));
        list.set_follow_mode(gpui_kit::FollowMode::Tail);
        let weak = cx.entity().downgrade();
        list.set_scroll_handler(move |ev, _, cx| {
            if ev.visible_range.start == 0 {
                let _ = weak.update(cx, |this, cx| this.load_older(cx));
            }
        });

        let mut tasks = Vec::new();
        // Kick doesn't tell when you're made a moderator.
        if let Some(state) = state.filter(|c| c.key.platform == Platform::Kick) {
            tasks.push(cx.spawn(async move |this, cx| {
                let _ = crate::rt::run(async move { anyhow::Ok(crate::platforms::users::refresh_kick_role(&state).await) }).await;
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
        if let Some(channel) = channel {
            let login = author.login.clone();
            tasks.push(cx.spawn(async move |this, cx| {
                let res = crate::rt::run(async move { crate::platforms::users::profile(&channel, &login).await }).await;
                let _ = this.update(cx, |this, cx| {
                    match res {
                        Ok(p) => {
                            // A mention gives only a name; fill in the id for moderation.
                            if this.author.id.is_empty() {
                                if let Some(id) = p.user_id.clone() {
                                    this.author.id = id;
                                }
                            }
                            if this.role == Role::Viewer {
                                this.role = p.role;
                            }
                            this.profile = Some(p);
                        }
                        Err(err) => log::debug!("user card profile failed: {err:#}"),
                    }
                    cx.notify();
                });
            }));
        }
        let mut this = Self {
            role: Role::of(&author),
            editing: None,
            confirm_block: false,
            #[cfg(target_family = "wasm")]
            requests: ASKING.with(|r| r.borrow_mut().take()),
            #[cfg(not(target_family = "wasm"))]
            requests: None,
            room,
            author,
            profile: None,
            note: None,
            pinned: false,
            was_active: window.is_window_active(),
            messages,
            seen,
            list,
            months: None,
            loading: false,
            end_note: None,
            _tasks: tasks,
            _subs: subs,
        };
        // Few messages here: fetch older ones right away.
        if this.messages.len() < 30 {
            this.load_older(cx);
        }
        this
    }

    fn is_author(&self, m: &ChatMessage) -> bool {
        m.author.as_ref().is_some_and(|a| {
            a.platform == self.author.platform && if self.author.id.is_empty() || a.id.is_empty() { a.login.eq_ignore_ascii_case(&self.author.login) } else { a.id == self.author.id }
        })
    }

    /// Append the chatter's newest messages from the room.
    fn pull_new(&mut self, room: &gpui_kit::Entity<Room>, cx: &mut Context<Self>) {
        let fresh: Vec<Arc<ChatMessage>> = room
            .read(cx)
            .messages.iter().rev().take(64).filter(|m| self.is_author(m) && !self.seen.contains(&key_of(m))).cloned().collect();
        if fresh.is_empty() {
            return;
        }
        for m in fresh.into_iter().rev() {
            // Their badges tell when they gain a role.
            match m.author.as_ref().map(Role::of) {
                Some(role) if role != Role::Viewer => self.role = role,
                _ => {}
            }
            self.seen.insert(key_of(&m));
            let at = self.messages.len() + 1;
            self.messages.push(m);
            self.list.splice(at..at, 1);
        }
        cx.notify();
    }

    /// Load the next older month of the chatter's messages (Twitch, via logs.ivr.fi).
    fn load_older(&mut self, cx: &mut Context<Self>) {
        if self.loading || self.end_note.is_some() {
            return;
        }
        if self.author.platform != Platform::Twitch {
            self.end_note = Some("No older messages".into());
            cx.notify();
            return;
        }
        let Some(channel) = self.room.upgrade().and_then(|r| r.read(cx).channels.iter().find(|c| c.key.platform == Platform::Twitch).cloned()) else { return };
        log::debug!("user card: loading older");
        self.loading = true;
        cx.notify();
        let login = self.author.login.clone();
        let months = self.months.clone();
        self._tasks.push(cx.spawn(async move |this, cx| {
            let res = crate::rt::run(async move {
                let mut months = match months {
                    Some(m) => m,
                    None => crate::platforms::twitch::user_log_months(&channel, &login).await?,
                };
                if months.is_empty() {
                    return anyhow::Ok((months, Vec::new(), true));
                }
                let (y, m) = months.remove(0);
                let msgs = crate::platforms::twitch::user_log_month(&channel, &login, y, m).await?;
                anyhow::Ok((months, msgs, false))
            })
            .await;
            log::debug!("user card logs: {:?}", res.as_ref().map(|(m, v, d)| (m.len(), v.len(), *d)).map_err(|e| format!("{e:#}")));
            let _ = this.update(cx, |this, cx| {
                this.loading = false;
                match res {
                    Ok((months, msgs, done)) => {
                        let none_left = months.is_empty();
                        this.months = Some(months);
                        let older: Vec<Arc<ChatMessage>> = msgs.into_iter().filter(|m| this.seen.insert(key_of(m))).collect();
                        let added = older.len();
                        if added > 0 {
                            // Older months are wholly older than what we have.
                            let mut all = older;
                            all.append(&mut this.messages);
                            all.sort_by_key(|m| m.received_at);
                            this.messages = all;
                            this.list.splice(1..1, added);
                        }
                        if done || none_left {
                            this.end_note = Some("Start of this chatter's logs".into());
                        } else if added == 0 || this.messages.len() < 30 {
                            // Too little to go by yet: keep going.
                            this.load_older(cx);
                        }
                    }
                    Err(err) => this.end_note = Some(format!("{err:#}")),
                }
                cx.notify();
            });
        }));
    }

    fn moderate(&mut self, action: ModAction, cx: &mut Context<Self>) {
        let Some(room) = self.room.upgrade() else { return };
        let author = self.author.clone();
        self.note = Some((true, "Working…".into()));
        cx.notify();
        let new_role = action.new_role();
        let task = room.update(cx, |r, cx| r.moderate(&author, action, cx));
        self._tasks.push(cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                if let (Ok(_), Some(role)) = (&res, new_role) {
                    this.role = role;
                }
                this.note = Some(match res {
                    Ok(t) => (true, t),
                    Err(e) => (false, e),
                });
                cx.notify();
            });
        }));
    }

    /// Show the card of another person asking to be unbanned.
    fn show_request(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(mut requests) = self.requests.take_if(|r| !r.busy) else { return };
        let Some(r) = requests.list.get(at) else {
            self.requests = Some(requests);
            return;
        };
        let author = requester(&requests.channel, r);
        window.set_window_title(&format!("{} - PeepoChat", author.display_name));
        requests.at = at;
        let (pinned, was_active) = (self.pinned, self.was_active);
        *self = Self { pinned, was_active, requests: Some(requests), ..Self::new(self.room.clone(), author, window, cx) };
        cx.notify();
    }

    /// Answer the request on show, then go on to the next one.
    fn answer_request(&mut self, approve: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(requests) = self.requests.as_mut().filter(|r| !r.busy) else { return };
        let Some(req) = requests.list.get(requests.at).cloned() else { return };
        let channel = requests.channel.clone();
        let Ok(answer) = self.room.update(cx, |r, cx| r.answer_unban(&channel, &req, approve, cx)) else { return };
        requests.busy = true;
        self._tasks.push(cx.spawn_in(window, async move |this, cx| {
            let res = answer.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(requests) = this.requests.as_mut() else { return };
                requests.busy = false;
                if res.is_ok() {
                    requests.list.retain(|r| r.id != req.id);
                    let next = requests.at.min(requests.list.len().saturating_sub(1));
                    if requests.list.is_empty() {
                        this.requests = None;
                    } else {
                        this.show_request(next, window, cx);
                    }
                }
                this.note = Some(match res {
                    Ok(t) => (true, t),
                    Err(e) => (false, e),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn render_request(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let requests = self.requests.as_ref()?;
        let (at, n) = (requests.at, requests.list.len());
        let r = requests.list.get(at)?;
        let go = |id: &'static str, icon_name: &'static str, tip: &'static str, to: Option<usize>, cx: &mut Context<Self>| {
            icon_button(id, icon_name, 15.).tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.into()), cx)).map(|d| match to {
                Some(to) => d.on_click(cx.listener(move |this, _, window, cx| this.show_request(to, window, cx))),
                None => d.opacity(0.3),
            })
        };
        let busy = requests.busy;
        let date = r.at.map(|at| at.format("%-d %b %Y").to_string()).unwrap_or_default();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .p_2()
                .rounded(px(6.))
                .bg(c(p.bg))
                .when(busy, |d| d.opacity(0.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(c(p.faint)).child(format!("Unban request · {date}")))
                        .when(n > 1, |d| {
                            d.child(go("uc-req-prev", "chevron-left", "Previous request", at.checked_sub(1), cx))
                                .child(div().text_size(px(11.)).text_color(c(p.muted)).child(format!("{}/{n}", at + 1)))
                                .child(go("uc-req-next", "chevron-right", "Next request", Some(at + 1).filter(|i| *i < n), cx))
                        })
                        .child(
                            icon_button("uc-req-yes", "check", 15.)
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Unban".into()), cx))
                                .on_click(cx.listener(|this, _, window, cx| this.answer_request(true, window, cx))),
                        )
                        .child(
                            icon_button("uc-req-no", "x", 15.)
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Deny".into()), cx))
                                .on_click(cx.listener(|this, _, window, cx| this.answer_request(false, window, cx))),
                        ),
                )
                .child(div().id("uc-req-text").max_h(px(70.)).overflow_y_scroll().text_size(px(12.5)).text_color(c(p.text_dim)).child(r.text.clone()))
                .into_any_element(),
        )
    }

    /// Block or unblock the chatter on Twitch.
    fn set_blocked(&mut self, block: bool, cx: &mut Context<Self>) {
        self.confirm_block = false;
        self.note = Some((true, "Working…".into()));
        cx.notify();
        let (id, name) = (self.author.id.clone(), self.author.display_name.clone());
        self._tasks.push(cx.spawn(async move |this, cx| {
            let res = crate::rt::run(async move { crate::platforms::blocks::set(&id, block).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.note = Some(match res {
                    Ok(()) if block => (true, format!("Blocked {name}. Their new messages are hidden.")),
                    Ok(()) => (true, format!("Unblocked {name}")),
                    Err(e) => (false, format!("{e:#}")),
                });
                cx.notify();
            });
        }));
    }

    /// Write a note on the chatter, starting from the one there is.
    fn edit_note(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            self.save_note(cx);
            return;
        }
        let old = config::user_note(self.author.platform, &self.author.id).unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Only you see this").default_value(old));
        let sub = cx.subscribe(&input, |this, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::PressEnter { .. }) {
                this.save_note(cx);
            }
        });
        input.update(cx, |i, cx| i.focus_handle(cx).focus(window, cx));
        self.editing = Some((input, sub));
        cx.notify();
    }

    fn save_note(&mut self, cx: &mut Context<Self>) {
        if let Some((input, _)) = self.editing.take() {
            config::set_user_note(self.author.platform, &self.author.id, &input.read(cx).value());
        }
        cx.notify();
    }

    fn is_me(&self) -> bool {
        config::account(self.author.platform).is_some_and(|a| if self.author.id.is_empty() { a.login.eq_ignore_ascii_case(&self.author.login) } else { a.user_id == self.author.id })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let author = &self.author;
        let name_col = name_color(author.color.unwrap_or_else(|| crate::model::fallback_name_color(&author.login)));
        let date = |d: &chrono::DateTime<chrono::Local>| d.format("%b %-d, %Y").to_string();
        let avatar = match self.profile.as_ref().and_then(|p| p.avatar_url.clone()) {
            Some(url) => crate::images::remote_image(url, 72., 72., 6.).into_any_element(),
            None => div().size(px(72.)).rounded(px(6.)).bg(c(p.elevated_2)).flex().items_center().justify_center().child(platform_glyph(author.platform, 28.)).into_any_element(),
        };
        let fact = |icon_name: &'static str, text: String| div().flex().items_center().gap_1p5().text_size(px(12.)).text_color(c(p.text_dim)).child(icon(icon_name, 13., p.muted)).child(text);
        // Opens their channel, as in Chatterino; right-click for the picture itself.
        let profile_url = match author.platform {
            Platform::Twitch => format!("https://www.twitch.tv/{}", author.login),
            Platform::Kick => format!("https://kick.com/{}", author.login),
            Platform::YouTube => format!("https://www.youtube.com/channel/{}", author.id),
            Platform::TikTok => format!("https://www.tiktok.com/@{}", author.login),
        };
        let site = author.platform.label();
        let picture = self.profile.as_ref().and_then(|p| p.avatar_url.clone());
        let avatar = div()
            .id("uc-avatar")
            .flex_none()
            .cursor_pointer()
            .hover(|s| s.opacity(0.85))
            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("Open their {site} channel").into()), cx))
            .on_click(move |_, _, _| {
                crate::rt::open_url(&profile_url);
            })
            .when_some(picture, |d, url| d.on_mouse_down(gpui_kit::MouseButton::Right, move |ev, window, cx| avatar_menu(url.clone(), ev.position, window, cx)))
            .child(avatar);
        let mut facts = div().flex().flex_col().gap(px(3.)).min_w_0();
        let copy_name = author.login.clone();
        let live = self.profile.as_ref().and_then(|p| p.live.clone());
        facts = facts.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(
                    div()
                        .id("uc-name")
                        .font_weight(FontWeight::BOLD)
                        .text_size(px(16.))
                        .text_color(gpui_kit::Hsla::from(name_col))
                        .cursor_pointer()
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Copy name".into()), cx))
                        .on_click(move |_, _, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy_name.clone())))
                        .child(author.display_name.clone()),
                )
                .children(crate::emotes::badges::of(author).iter().enumerate().map(|(i, b)| crate::ui::message::badge_image(b, ("uc-badge", i), 16.)))
                .when_some(live, |d, lv| {
                    d.child(
                        div()
                            .px_1()
                            .rounded(px(3.))
                            .bg(c(p.danger))
                            .text_size(px(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c(0xFFFFFFFF))
                            .child(match lv.viewers {
                                Some(n) => format!("LIVE {}", compact_number(n)),
                                None => "LIVE".into(),
                            }),
                    )
                }),
        );
        if author.display_name.to_lowercase() != author.login.to_lowercase() {
            facts = facts.child(div().text_color(c(p.muted)).text_size(px(12.)).child(author.login.clone()));
        }
        // The ID gets its own line so a long one (YouTube) never runs into the name.
        if !author.id.is_empty() {
            let id = author.id.clone();
            let id_copy = author.id.clone();
            facts = facts.child(
                div()
                    .id("uc-id")
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .text_color(c(p.faint))
                    .cursor_pointer()
                    .hover(|s| s.text_color(c(p.text_dim)))
                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Copy user ID".into()), cx))
                    .on_click(move |_, _, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(id_copy.clone())))
                    .child(div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(format!("ID: {id}")))
                    .child(div().flex_none().child(icon("copy", 11., p.faint))),
            );
        }
        match &self.profile {
            None if author.platform != Platform::YouTube => facts = facts.child(div().text_size(px(12.)).text_color(c(p.faint)).child("Loading profile…")),
            None => {}
            Some(pr) => {
                if pr.banned {
                    facts = facts.child(fact("ban", "Banned from the platform".into()).text_color(c(p.danger)));
                }
                if let Some(n) = pr.followers {
                    facts = facts.child(fact("users", format!("{} followers", compact_number(n))));
                }
                if let Some(d) = &pr.created {
                    facts = facts.child(fact("calendar", format!("Created {}", date(d))));
                }
                if pr.broadcaster {
                    facts = facts.child(fact("video", "Broadcaster".into()));
                } else {
                    facts = facts.child(match &pr.following_since {
                        Some(d) => fact("heart", format!("Following since {}", date(d))),
                        None => fact("heart-off", "Not following".into()),
                    });
                    facts = facts.child(match (pr.sub_months, &pr.sub_tier) {
                        (Some(m), tier) => {
                            let tier = tier.as_deref().map(|t| format!("Tier {} · ", t.trim_end_matches("000"))).unwrap_or_default();
                            fact("star", format!("{tier}Subscribed for {m} month{}", if m == 1 { "" } else { "s" }))
                        }
                        (None, Some(t)) => fact("star-off", format!("Not subscribed ({t})")),
                        (None, None) if pr.sub_hidden => fact("star-off", "Subscription hidden".into()),
                        (None, None) => fact("star-off", "Not subscribed".into()),
                    });
                }
            }
        }
        if let Some(paint) = &crate::emotes::paint_for(author.platform, &author.id).or_else(|| author.paint.clone()) {
            facts = facts.child(div().text_size(px(11.)).text_color(c(p.muted)).child(format!("7TV paint: {}", paint.name)));
        }
        let bio = self.profile.as_ref().and_then(|p| p.bio.clone()).filter(|b| !b.trim().is_empty());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .px_3()
            .pt_2()
            .child(div().flex().gap_3().items_start().child(avatar).child(facts.flex_1()))
            .when_some(bio, |d, bio| d.child(div().text_size(px(12.)).text_color(c(p.muted)).line_clamp(3).child(bio)))
            .children(self.render_request(cx))
            .child(self.render_actions(cx))
            .into_any_element()
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let author = self.author.clone();
        // Twitch's own card for the chatter in this channel, like Chatterino's Usercard button. The others have no such page.
        let channel = self.room.upgrade().and_then(|r| r.read(cx).channel_on(author.platform));
        let (page_label, page_tip, page_url) = match (author.platform, &channel) {
            (Platform::Twitch, Some(ch)) => ("Usercard".to_string(), "Their messages in this chat".to_string(), format!("https://www.twitch.tv/popout/{}/viewercard/{}", ch.login, author.login)),
            (Platform::Twitch, None) => ("Open on Twitch".to_string(), "Open their channel".to_string(), format!("https://www.twitch.tv/{}", author.login)),
            (Platform::Kick, _) => ("Open on Kick".to_string(), "Open their channel".to_string(), format!("https://kick.com/{}", author.login)),
            (Platform::YouTube, _) => ("Open on YouTube".to_string(), "Open their channel".to_string(), format!("https://www.youtube.com/channel/{}", author.id)),
            (Platform::TikTok, _) => ("Open on TikTok".to_string(), "Open their profile".to_string(), format!("https://www.tiktok.com/@{}", author.login)),
        };
        let room = self.room.clone();
        let card = cx.entity().downgrade();
        let is_me = self.is_me();
        let on_twitch = author.platform == Platform::Twitch && config::account(Platform::Twitch).is_some() && !author.id.is_empty();
        let access = self.room.upgrade().map_or(ModAccess::Hidden, |r| r.read(cx).mod_access(&author, self.role));
        // Put text in the chat's message box and go there.
        let insert = move |text: String| {
            let (room, card) = (room.clone(), card.clone());
            move |_: &gpui_kit::ClickEvent, window: &mut Window, cx: &mut App| {
                let text = text.clone();
                let _ = room.update(cx, |r, cx| {
                    r.pending_insert = Some(text);
                    cx.notify();
                });
                let _ = card.update(cx, |this, cx| this.close(window, cx));
            }
        };
        let toggle = |id: &'static str, icon_name: &'static str, tip: String, on: bool| {
            div()
                .id(id)
                .flex_none()
                .size(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .border_1()
                .border_color(if on { c(p.accent) } else { c(p.border) })
                .bg(if on { c(p.accent_soft) } else { c(p.elevated) })
                .cursor_pointer()
                .hover(|s| s.bg(c(p.hover)))
                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                .child(icon(icon_name, 15., if on { p.accent } else { p.text_dim }))
        };
        let name = author.display_name.clone();
        let mut row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1p5()
            .child(widgets::button("uc-mention", "Mention", true).on_click(insert(format!("@{name} "))))
            .child(
                widgets::button("uc-open", page_label, false)
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(page_tip.clone().into()), cx))
                    .on_click(move |_, _, _| {
                        crate::rt::open_url(&page_url);
                    }),
            );
        if on_twitch && !is_me {
            row = row.child(toggle("uc-whisper", "message-circle", format!("Whisper {name}"), false).on_click(insert(format!("/w {} ", author.login))));
        }
        let saved_note = config::user_note(author.platform, &author.id).filter(|_| !author.id.is_empty());
        if !author.id.is_empty() {
            let tip = if saved_note.is_some() { "Edit your note" } else { "Add a note only you see" };
            row = row.child(toggle("uc-note", "notebook-pen", tip.into(), self.editing.is_some() || saved_note.is_some()).on_click(cx.listener(|this, _, window, cx| this.edit_note(window, cx))));
        }
        if !is_me {
            let login = author.login.clone();
            let quiet = crate::highlights::is_user_quiet(&login);
            let tip = if quiet { "Highlight again" } else { "Never highlight" };
            row = row.child(toggle("uc-quiet", "bell-off", tip.into(), quiet).on_click(cx.listener(move |_, _, _, cx| {
                crate::highlights::set_user_quiet(&login, !quiet);
                cx.refresh_windows();
            })));
            let login = author.login.clone();
            let ignored = crate::highlights::is_user_ignored(&login);
            let tip = if ignored { "Stop hiding" } else { "Hide their messages" };
            row = row.child(toggle("uc-ignore", "eye-off", tip.into(), ignored).on_click(cx.listener(move |_, _, _, cx| {
                crate::highlights::set_user_ignored(&login, !ignored);
                cx.notify();
            })));
            if on_twitch {
                let blocked = crate::platforms::blocks::is_blocked(&author.id);
                let tip = if blocked { "Unblock on Twitch" } else { "Block on Twitch" };
                row = row.child(toggle("uc-block", "user-x", tip.into(), blocked).on_click(cx.listener(move |this, _, _, cx| {
                    if blocked {
                        this.set_blocked(false, cx);
                    } else {
                        this.confirm_block = !this.confirm_block;
                        cx.notify();
                    }
                })));
            }
        }
        let mut col = div().flex().flex_col().gap_2().pb_2().border_b_1().border_color(c(p.border_soft)).child(row);
        if self.confirm_block {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(c(p.text_dim)).child(format!("Block {name} on Twitch? They will also stop following you.")))
                    .child(widgets::button("uc-block-yes", "Block", false).text_color(c(p.danger)).on_click(cx.listener(|this, _, _, cx| this.set_blocked(true, cx))))
                    .child(widgets::button("uc-block-no", "Cancel", false).on_click(cx.listener(|this, _, _, cx| {
                        this.confirm_block = false;
                        cx.notify();
                    }))),
            );
        }
        if let Some((input, _)) = &self.editing {
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(input)))
                    .child(widgets::button("uc-note-save", "Save", false).on_click(cx.listener(|this, _, _, cx| this.save_note(cx)))),
            );
        } else if let Some(note) = saved_note {
            let text = if crate::streamer::active() { "Note hidden in streamer mode".to_string() } else { note };
            col = col.child(div().flex().gap_1p5().text_size(px(12.)).text_color(c(p.text_dim)).child(div().pt(px(2.)).child(icon("notebook-pen", 12., p.muted))).child(div().flex_1().min_w_0().line_clamp(3).child(text)));
        }
        if access != ModAccess::Hidden {
            let refused = match access {
                ModAccess::Refused(why) => Some(why),
                _ => None,
            };
            // `role` buttons change what someone is rather than punish them, so they never grey out.
            let tile = |id: SharedString, label: String, tip: String, action: ModAction, danger: bool, cx: &mut Context<Self>| {
                let refused = refused.filter(|_| action.new_role().is_none());
                let tip = refused.map(str::to_string).unwrap_or(tip);
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(px(31.))
                    .h(px(28.))
                    .px(px(4.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(c(p.border))
                    .bg(c(p.elevated))
                    .text_size(px(12.))
                    .when(danger, |d| d.text_color(c(p.danger)))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                    .map(|d| match refused {
                        Some(_) => d.opacity(0.4).cursor_not_allowed(),
                        None => d.cursor_pointer().hover(|s| s.bg(c(p.accent_soft))).on_click(cx.listener(move |this, _, _, cx| this.moderate(action.clone(), cx))),
                    })
                    .child(label)
            };
            let mut timeouts = div().flex().flex_wrap().gap(px(3.));
            for secs in [1u64, 30, 60, 300, 1800, 3600, 86_400, 604_800] {
                timeouts = timeouts.child(tile(format!("uc-to-{secs}").into(), short_duration(secs), format!("Time out for {}", short_duration(secs)), ModAction::Timeout(secs), false, cx));
            }
            let titled = |title: &'static str| div().flex().flex_col().gap_1().items_center().child(div().text_size(px(10.5)).text_color(c(p.faint)).child(title));
            col = col.child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(titled("Unban").child(tile("uc-unban".into(), "✓".into(), "Unban".into(), ModAction::Unban, false, cx)))
                    .child(titled("Timeouts").flex_1().child(timeouts))
                    .child(titled("Ban").child(tile("uc-ban".into(), "⊘".into(), "Ban".into(), ModAction::Ban, true, cx))),
            );
            // Moderators and VIPs are the broadcaster's to pick.
            let my_channel = author.platform == Platform::Twitch && channel.as_ref().is_some_and(|ch| config::account(Platform::Twitch).is_some_and(|a| a.user_id == ch.id));
            if my_channel {
                let roles: &[(&str, &str, ModAction)] = match self.role {
                    Role::Moderator => &[("uc-unmod", "Remove moderator", ModAction::Unmod)],
                    Role::Vip => &[("uc-unvip", "Remove VIP", ModAction::Unvip)],
                    Role::Viewer => &[("uc-mod", "Make moderator", ModAction::Mod), ("uc-vip", "Make VIP", ModAction::Vip)],
                    _ => &[],
                };
                let mut line = div().flex().gap_1p5();
                for (id, label, action) in roles {
                    line = line.child(tile((*id).into(), label.to_string(), format!("{label} in your channel"), action.clone(), false, cx).px_2());
                }
                col = col.child(line);
            }
        }
        if let Some((ok, text)) = self.note.clone() {
            col = col.child(div().text_size(px(12.)).text_color(if ok { c(p.success) } else { c(p.danger) }).child(text));
        }
        col.into_any_element()
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let messages: Rc<Vec<Arc<ChatMessage>>> = Rc::new(self.messages.clone());
        let status: SharedString = if self.loading {
            "Loading older messages…".into()
        } else if let Some(n) = &self.end_note {
            n.clone().into()
        } else {
            "Scroll up for older messages".into()
        };
        let room = self.room.clone();
        let menu_room = self.room.clone();
        let on_menu: Rc<dyn Fn(Arc<ChatMessage>, Point<Pixels>, &mut Window, &mut App)> = Rc::new(move |m, at, window, cx| crate::ui::msg_menu::open(m, at, menu_room.clone(), None, window, cx));
        let chat_font: SharedString = th().fonts.chat.clone().into();
        let all = messages.clone();
        let select = SelectList::new(format!("card-{}", cx.entity_id()), messages.iter(), Rc::new(move |a, b, _| select::between(all.iter(), a, b)));
        let rows = list(self.list.clone(), move |ix, _, _| {
            if ix == 0 {
                return div().py_2().flex().justify_center().text_size(px(11.5)).text_color(c(pal().faint)).child(status.clone()).into_any_element();
            }
            let ctx = RowCtx {
                room: room.clone(),
                settings: config::config().read().settings.clone(),
                multi_platform: false,
                layout: lay(),
                chat_font: chat_font.clone(),
                on_menu: Some(on_menu.clone()),
                flash: None,
                tint_mentions: true,
                select: messages.get(ix - 1).map(|m| select.row(m, ix - 1)),
                on_reply: None,
            };
            match messages.get(ix - 1) {
                Some(m) => render_dated(m, messages[..ix - 1].iter().rev(), ix, &ctx, |cx| cx.refresh_windows()),
                None => div().into_any_element(),
            }
        })
        .size_full();
        div()
            .relative()
            .flex_1()
            .min_h_0()
            .bg(c(p.bg))
            .child(rows)
            .child(crate::ui::scrollbar::list_scrollbar("uc-scroll", &self.list))
            .into_any_element()
    }
}

/// What can be done with a chatter's picture.
fn avatar_menu(url: String, at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let close: Rc<dyn Fn(&mut App)> = Rc::new(crate::ui::popup::close_all);
    crate::ui::popup::open(window, at, cx, move |place, _, _| {
        let (open_url, copy_url, out) = (url.clone(), url.clone(), close.clone());
        let p = pal();
        let panel = div()
            .id("uc-avatar-menu")
            .occlude()
            .p_1()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius))
            .shadow_lg()
            .text_color(c(p.text))
            .on_mouse_down_out(move |_, _, cx| out(cx))
            .child(crate::ui::msg_menu::row("uc-av-open", "external-link", "Open picture in browser", false, close.clone(), move |_, _| {
                crate::rt::open_url(&open_url);
            }))
            .child(crate::ui::msg_menu::row("uc-av-copy", "link", "Copy picture link", false, close.clone(), move |_, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy_url.clone()))));
        gpui_kit::anchored().position(place.anchor).snap_to_window_with_margin(px(8.)).child(panel).into_any_element()
    });
}

impl Render for UserCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let l = lay();
        let t = th();
        let pinned = self.pinned;
        let titlebar = TitleBar::new()
            .window_controls(false)
            .h(px(32.))
            .when(!cfg!(target_os = "macos"), |t| t.pl(px(10.)))
            .bg(c(p.panel))
            .border_color(c(p.border_soft))
            .child(div().flex().items_center().gap_1p5().child(platform_glyph(self.author.platform, 13.)).child(div().text_size(px(12.)).text_color(c(p.muted)).child(format!("{} · {}", self.author.display_name, self.messages.len()))))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_1()
                    .child(
                        icon_button("uc-pin", if pinned { "pin-off" } else { "pin" }, 14.)
                            .when(pinned, |d| d.bg(c(p.accent_soft)))
                            .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if pinned { "Unpin: close when another window is clicked".into() } else { "Pin: keep this card open".into() }), cx))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pinned = !this.pinned;
                                cx.notify();
                            })),
                    )
                    .child(
                        icon_button("uc-close", "x", 14.)
                            .on_mouse_down(gpui_kit::MouseButton::Left, |_, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                            })
                            .on_click(cx.listener(|this, _, window, cx| this.close(window, cx))),
                    ),
            );
        div()
            .id("user-card-window")
            .size_full()
            .capture_any_mouse_down(|_, _, cx| crate::ui::popup::close_all(cx))
            .flex()
            .flex_col()
            .bg(c(p.panel))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .child(crate::ui::autoscroll::watch(window))
            .child(titlebar)
            .child(self.render_header(cx))
            .child(self.render_messages(cx))
            .child(select::watch())
    }
}
