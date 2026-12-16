//! The user card: a chatter's profile, moderation and messages in a window of
//! its own that can be dragged anywhere, like Chatterino. It closes when it
//! loses focus unless pinned, so opening another card replaces it.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::TitleBar;
use gpui_kit::{
    AnyElement, App, Context, FontWeight, InteractiveElement, IntoElement, ListAlignment,
    ListState, ParentElement, Pixels, Point, Render, SharedString, StatefulInteractiveElement,
    Styled, Subscription, Task, WeakEntity, Window, div,
    list, prelude::*, px,
};

#[cfg(not(target_family = "wasm"))]
use gpui_kit::{Bounds, WindowBounds, WindowOptions};

use crate::config;
use crate::model::{Author, ChatMessage, Platform};
use crate::platforms::users::{ModAction, UserProfile, short_duration};
use crate::ui::compact_number;
use crate::ui::message::{RowCtx, render_message};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{self, TooltipContent, TooltipView, icon, icon_button, platform_glyph};

#[cfg(target_family = "wasm")]
thread_local! {
    /// A card asked for in the browser, where it opens inside the page: the
    /// workspace picks it up at its next render (see `ui::Workspace`).
    static REQUEST: std::cell::RefCell<Option<(WeakEntity<Room>, Author, Point<Pixels>)>> = const { std::cell::RefCell::new(None) };
}

/// The card asked for since the last call, with where it was asked for.
#[cfg(target_family = "wasm")]
pub fn take_request() -> Option<(WeakEntity<Room>, Author, Point<Pixels>)> {
    REQUEST.with(|r| r.borrow_mut().take())
}

/// Open a user card near `screen_at` (screen coordinates). The browser has a
/// single window, so there the card opens inside the page.
#[cfg(target_family = "wasm")]
pub fn open_user_card(room: WeakEntity<Room>, author: Author, screen_at: Point<Pixels>, cx: &mut App) {
    REQUEST.with(|r| *r.borrow_mut() = Some((room, author, screen_at)));
    cx.refresh_windows();
}

/// Open a user card window near `screen_at` (screen coordinates).
#[cfg(not(target_family = "wasm"))]
pub fn open_user_card(room: WeakEntity<Room>, author: Author, screen_at: Point<Pixels>, cx: &mut App) {
    let size = gpui_kit::size(px(400.), px(640.));
    let origin = fit_on_screen(screen_at + gpui_kit::point(px(16.), px(-60.)), size, cx);
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        window_min_size: Some(gpui_kit::size(px(300.), px(320.))),
        focus: true,
        titlebar: Some(gpui_kit::TitlebarOptions { title: Some(format!("{} - PeepoChat", author.display_name).into()), ..TitleBar::title_bar_options() }),
        ..TitleBar::window_options()
    };
    gpui_kit::open_window(options, cx, move |window, cx| cx.new(|cx| UserCard::new(room, author, window, cx))).detach_and_log_err(cx);
}

/// Keep a new window of `size` at `origin` inside the display that holds it.
pub fn fit_on_screen(origin: Point<Pixels>, size: gpui_kit::Size<Pixels>, cx: &App) -> Point<Pixels> {
    let displays = cx.displays();
    let Some(d) = displays.iter().find(|d| d.bounds().contains(&origin)).or_else(|| displays.first()) else { return origin };
    let b = d.bounds();
    let x = origin.x.max(b.origin.x).min(b.origin.x + b.size.width - size.width);
    let y = origin.y.max(b.origin.y).min(b.origin.y + b.size.height - size.height);
    gpui_kit::point(x, y)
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
    /// Right-clicked message.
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
        if let Some(r) = room.upgrade() {
            let r_ref = r.read(cx);
            messages = r_ref.messages_by(&author);
            channel = r_ref.channel_on(author.platform);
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
                            this.profile = Some(p);
                        }
                        Err(err) => log::debug!("user card profile failed: {err:#}"),
                    }
                    cx.notify();
                });
            }));
        }
        let mut this = Self {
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
            self.end_note = Some("Older messages are only kept while PeepoChat is open".into());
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
                        } else if added == 0 {
                            // A month with nothing new (all already shown): keep going.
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
        let task = room.update(cx, |r, cx| r.moderate(&author, action, cx));
        self._tasks.push(cx.spawn(async move |this, cx| {
            let res = task.await;
            let _ = this.update(cx, |this, cx| {
                this.note = Some(match res {
                    Ok(t) => (true, t),
                    Err(e) => (false, e),
                });
                cx.notify();
            });
        }));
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
        let mut facts = div().flex().flex_col().gap(px(3.)).min_w_0();
        facts = facts.child(
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1p5()
                .child(div().font_weight(FontWeight::BOLD).text_size(px(16.)).text_color(gpui_kit::Hsla::from(name_col)).child(author.display_name.clone()))
                .children(author.badges.iter().map(|b| widgets::builtin_badge(&b.url, 16.).unwrap_or_else(|| crate::images::remote_image(b.url.clone(), 16., 16., 2.).into_any_element()))),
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
            .child(self.render_actions(cx))
            .into_any_element()
    }

    fn render_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let author = self.author.clone();
        let channel_url = match author.platform {
            Platform::Twitch => format!("https://twitch.tv/{}", author.login),
            Platform::Kick => format!("https://kick.com/{}", author.login),
            Platform::YouTube => format!("https://youtube.com/channel/{}", author.id),
            Platform::TikTok => format!("https://www.tiktok.com/@{}", author.login),
        };
        let room = self.room.clone();
        let mention = format!("@{} ", author.display_name);
        let can_mod = author.platform != Platform::YouTube && config::account(author.platform).is_some() && !author.id.is_empty();
        let mut col = div().flex().flex_col().gap_2().pb_2().border_b_1().border_color(c(p.border_soft));
        col = col.child(
            div()
                .flex()
                .gap_2()
                .child(widgets::button("uc-mention", "Mention", true).on_click(cx.listener(move |this, _, window, cx| {
                    let text = mention.clone();
                    let _ = room.update(cx, |r, cx| {
                        r.pending_insert = Some(text);
                        cx.notify();
                    });
                    this.close(window, cx);
                })))
                .child(widgets::button("uc-open", format!("Open on {}", author.platform.label()), false).on_click(move |_, _, _| {
                    crate::rt::open_url(&channel_url);
                }))
                .child({
                    let login = author.login.clone();
                    let ignored = crate::highlights::is_user_ignored(&login);
                    widgets::button("uc-ignore", if ignored { "Unignore" } else { "Ignore" }, false)
                        .tooltip(move |_, cx| widgets::TooltipView::build(widgets::TooltipContent::Text(if ignored { "Show this chatter's new messages again".into() } else { "Hide this chatter's messages from now on, in every chat".into() }), cx))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            crate::highlights::set_user_ignored(&login, !ignored);
                            cx.notify();
                        }))
                }),
        );
        if can_mod {
            let tile = |id: SharedString, label: String, tip: String, action: ModAction, danger: bool, cx: &mut Context<Self>| {
                div()
                    .id(id)
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_w(px(34.))
                    .h(px(28.))
                    .px(px(6.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(c(p.border))
                    .bg(c(p.elevated))
                    .text_size(px(12.))
                    .when(danger, |d| d.text_color(c(p.danger)))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.accent_soft)))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.moderate(action.clone(), cx)))
                    .child(label)
            };
            let mut timeouts = div().flex().flex_wrap().gap_1();
            for secs in [1u64, 30, 60, 300, 1800, 3600, 86_400, 604_800] {
                timeouts = timeouts.child(tile(format!("uc-to-{secs}").into(), short_duration(secs), format!("Time out for {}", short_duration(secs)), ModAction::Timeout(secs), false, cx));
            }
            col = col.child(
                div()
                    .flex()
                    .items_end()
                    .gap_2()
                    .child(div().flex().flex_col().gap_1().items_center().child(div().text_size(px(10.5)).text_color(c(p.faint)).child("Unban")).child(tile("uc-unban".into(), "✓".into(), "Unban".into(), ModAction::Unban, false, cx)))
                    .child(div().flex_1().flex().flex_col().gap_1().items_center().child(div().text_size(px(10.5)).text_color(c(p.faint)).child("Timeouts")).child(timeouts))
                    .child(div().flex().flex_col().gap_1().items_center().child(div().text_size(px(10.5)).text_color(c(p.faint)).child("Ban")).child(tile("uc-ban".into(), "⊘".into(), "Ban".into(), ModAction::Ban, true, cx))),
            );
        }
        if let Some((ok, text)) = self.note.clone() {
            col = col.child(div().text_size(px(12.)).text_color(if ok { c(p.success) } else { c(p.danger) }).child(text));
        }
        col.into_any_element()
    }

    fn render_messages(&self, _cx: &mut Context<Self>) -> AnyElement {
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
        let on_menu: Rc<dyn Fn(Arc<ChatMessage>, Point<Pixels>, &mut Window, &mut App)> = Rc::new(move |m, at, window, cx| crate::ui::msg_menu::open(m, at, menu_room.clone(), window, cx));
        let chat_font: SharedString = th().fonts.chat.clone().into();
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
            };
            match messages.get(ix - 1) {
                Some(m) => render_message(m, ix, &ctx),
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

impl Render for UserCard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
            .child(titlebar)
            .child(self.render_header(cx))
            .child(self.render_messages(cx))
    }
}
