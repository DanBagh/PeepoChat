//! The Mentions page: every message that mentioned you in any chat, newest
//! at the bottom like a chat. Each has a button that jumps to it in its chat, and
//! its text can be selected and copied; the message's own reply button goes to
//! the chat with the reply box set.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::{
    AnyElement, Context, EventEmitter, FocusHandle, FontWeight, InteractiveElement, IntoElement, ListAlignment, ListState, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, list, prelude::*, px,
};

use crate::config;
use crate::mentions::{self, Mention, MentionSource};
use crate::model::ChannelKey;
use crate::ui::message::{RowCtx, render_message};
use crate::ui::room::Room;
use crate::ui::select::{self, SelectRow};
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, icon, icon_button, platform_glyph};

pub enum MentionsEvent {
    /// Show the chat it happened in, scrolled to it.
    Jump(Mention),
    Close,
}

fn key(m: &Mention) -> String {
    format!("{}|{}", m.id, m.at.timestamp_millis())
}

/// How the page looks in a split.
#[derive(Clone, Copy, PartialEq)]
pub struct Split {
    pub compact: bool,
    pub closable: bool,
    /// Leave room at the bottom for the sidebar button.
    pub footer: bool,
    /// Room for it before the title, when the sidebar is on top.
    pub gutter_top: f32,
}

pub struct MentionsPage {
    /// Set while it's in a split instead of over all of them.
    pub split: Option<Split>,
    /// Everything in the store, oldest first.
    all: Vec<Mention>,
    /// What the list shows: `all` filtered by account.
    items: Rc<Vec<Mention>>,
    /// Show only mentions of this account (platform user id).
    filter: Option<String>,
    version: u64,
    /// Mentions that were unread when they were loaded (highlighted).
    fresh: std::collections::HashSet<String>,
    /// Mentions that arrived while scrolled down, waiting for "show new".
    waiting: usize,
    list: ListState,
    /// Open chats by channel, so messages render with their room (emotes, user cards).
    pub rooms: HashMap<ChannelKey, WeakEntity<Room>>,
    /// Takes the keyboard for Ctrl+C once text is selected.
    focus: FocusHandle,
}

impl EventEmitter<MentionsEvent> for MentionsPage {}

impl MentionsPage {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self { split: None, all: Vec::new(), items: Rc::new(Vec::new()), filter: None, version: u64::MAX, fresh: Default::default(), waiting: 0, list: ListState::new(0, ListAlignment::Bottom, px(600.)), rooms: HashMap::new(), focus: cx.focus_handle() };
        select::clear();
        this.list.set_follow_mode(gpui_kit::FollowMode::Tail);
        this.refresh(true);
        this
    }

    /// Reload from the store if it changed; marks everything read.
    /// New mentions only slide in while the list is at the bottom, so nothing
    /// moves under the pointer while you read or select text; otherwise they wait behind a
    /// "show new" button. `force` loads them anyway.
    pub fn refresh(&mut self, force: bool) {
        let v = mentions::version();
        if v == self.version {
            return;
        }
        let first = self.version == u64::MAX;
        let at_bottom = self.list.is_following_tail() || self.list.is_scrolled_to_end().unwrap_or(true);
        if !first && !force && (!at_bottom || select::text().is_some()) {
            self.waiting = mentions::unread();
            return;
        }
        self.all = mentions::all();
        self.all.reverse();
        // New arrivals while the page is open add to the highlighted ones.
        self.fresh.extend(self.all.iter().filter(|m| !m.read).map(key));
        self.apply_filter();
        self.waiting = 0;
        mentions::mark_all_read();
        self.version = mentions::version();
    }

    fn apply_filter(&mut self) {
        let items: Vec<Mention> = self.all.iter().filter(|m| self.filter.is_none() || m.account_id == self.filter).cloned().collect();
        self.items = Rc::new(items);
        self.list.reset(self.items.len());
        self.list.scroll_to_end();
    }

    /// One chip per account that has mentions, when there is more than one.
    fn render_filters(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let mut accounts: Vec<(String, String, crate::model::Platform, usize)> = Vec::new();
        for m in &self.all {
            let (Some(id), Some(name)) = (&m.account_id, &m.account_name) else { continue };
            match accounts.iter_mut().find(|a| &a.0 == id && a.2 == m.platform()) {
                Some(a) => a.3 += 1,
                None => accounts.push((id.clone(), name.clone(), m.platform(), 1)),
            }
        }
        if accounts.len() < 2 {
            return None;
        }
        let p = pal();
        let chip = |id: SharedString, on: bool| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1p5()
                .h(px(24.))
                .px_2p5()
                .rounded_full()
                .text_size(px(12.))
                .border_1()
                .border_color(c(if on { p.accent } else { p.border_soft }))
                .when(on, |d| d.bg(c(p.accent_soft)))
                .cursor_pointer()
                .hover(|s| s.bg(c(p.hover)))
        };
        let total = self.all.len();
        let mut row = div().flex().flex_wrap().gap_1p5().px_3().py_2().border_b_1().border_color(c(p.border_soft)).child(
            chip("mf-all".into(), self.filter.is_none())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.filter = None;
                    this.apply_filter();
                    cx.notify();
                }))
                .child("All")
                .child(div().text_color(c(p.faint)).child(total.to_string())),
        );
        for (id, name, platform, n) in accounts {
            let on = self.filter.as_deref() == Some(id.as_str());
            row = row.child(
                chip(SharedString::from(format!("mf-{id}")), on)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.filter = Some(id.clone());
                        this.apply_filter();
                        cx.notify();
                    }))
                    .child(platform_glyph(platform, 12.))
                    .child(name)
                    .child(div().text_color(c(p.faint)).child(n.to_string())),
            );
        }
        Some(row.into_any_element())
    }

    fn render_row(m: &Mention, ix: usize, fresh: bool, compact: bool, mut ctx: RowCtx, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let today = chrono::Local::now().date_naive() == m.at.date_naive();
        let when = if today { crate::clock::time(&m.at) } else { crate::clock::day_and_time(&m.at) };
        // Whispers aren't in a chat, and a chat that was closed has nowhere to go.
        let can_jump = ctx.room.upgrade().is_some() && !m.whisper && !m.id.is_empty();
        let weak = cx.entity().downgrade();
        let sel = SelectRow::new(key(m));
        ctx.select = Some(sel.clone());
        let (page, to) = (weak.clone(), m.clone());
        let after_reply: Rc<dyn Fn(&mut gpui_kit::App)> = Rc::new(move |cx| {
            let _ = page.update(cx, |_, cx| cx.emit(MentionsEvent::Jump(to.clone())));
        });
        let (room, after) = (ctx.room.clone(), after_reply.clone());
        ctx.on_menu = Some(Rc::new(move |msg, at, window, cx| crate::ui::msg_menu::open(msg, at, room.clone(), Some(after.clone()), window, cx)));
        ctx.on_reply = Some(after_reply);
        let jump = m.clone();
        let mut msg = m.to_message();
        // Older ones were saved as text; their emotes are known once the chat is open.
        if m.message.is_none() {
            let channel = ctx.room.upgrade().and_then(|r| r.read(cx).channels.iter().find(|ch| ch.key == m.channel).cloned());
            let filled = channel.and_then(|ch| crate::tokenize::fill_emotes(&msg.segments, |w| crate::emotes::lookup(&ch, m.platform(), "", w)));
            if let (Some(segments), Some(msg)) = (filled, std::sync::Arc::get_mut(&mut msg)) {
                msg.segments = segments;
            }
        }
        let body = render_message(&msg, ix, &ctx);
        div()
            .id(("mention-row", ix))
            .group("mention-row")
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(2.))
            .py(px(6.))
            .border_b_1()
            .border_color(c(p.border_soft))
            // New since the page was last opened: a bar on the left.
            .when(fresh, |d| d.child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(c(p.mention_bar))))
            .hover(|s| s.bg(c(p.hover)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px(px(lay().row_padding_x))
                    .text_size(px(11.5))
                    .text_color(c(p.muted))
                    .child(platform_glyph(m.platform(), 12.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(p.text_dim)).min_w_0().truncate().child(if m.whisper { "Whisper".to_string() } else { m.channel_name.clone() }))
                    .child(div().flex_none().text_color(c(p.faint)).child(when))
                    .when(m.source == MentionSource::Server, |d| d.child(div().text_color(c(p.faint)).child("· while closed")))
                    .child(div().flex_1())
                    .when(can_jump, |d| {
                        d.child(
                            div()
                                .id(("mention-jump", ix))
                                .flex()
                                .flex_none()
                                .items_center()
                                .gap_1()
                                .px_2()
                                .py(px(1.))
                                .rounded(px(4.))
                                .border_1()
                                .border_color(c(p.border))
                                .bg(c(p.elevated))
                                .text_color(c(p.text_dim))
                                .cursor_pointer()
                                .hover(|s| s.bg(c(p.accent_soft)).text_color(c(p.text)))
                                .on_click(cx.listener(move |_, _, _, cx| cx.emit(MentionsEvent::Jump(jump.clone()))))
                                .when(compact, |d| d.tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Go to message".into()), cx)))
                                .when(!compact, |d| d.child("Go to message"))
                                .child(icon("arrow-right", 11., p.muted)),
                        )
                    }),
            )
            .child(sel.wrap(body, move |cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            }))
            .into_any_element()
    }
}

pub const HEADER: f32 = 40.;

impl Render for MentionsPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(false);
        let p = pal();
        let items = self.items.clone();
        let fresh: Rc<std::collections::HashSet<String>> = Rc::new(self.fresh.clone());
        let count = self.all.len();
        let rooms = self.rooms.clone();
        let chat_font: SharedString = th().fonts.chat.clone().into();
        let split = self.split;
        let compact = split.is_some_and(|s| s.compact);
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(if split.is_some() { lay().header_height } else { HEADER }))
            .px_3()
            .map(|d| match split {
                Some(s) => d.pl(px(12. + s.gutter_top)),
                // The sidebar button sits here, on the sidebar's side.
                None if crate::ui::side() == crate::config::SidebarSide::Right => d.pr(px(32.)),
                None => d.pl(px(32.)),
            })
            .border_b_1()
            .border_color(c(p.border_soft))
            .child(icon("at-sign", 16., p.accent))
            .child(
                div()
                    .id("mentions-title")
                    .flex_none()
                    .font_weight(FontWeight::SEMIBOLD)
                    .when(split.is_some(), |d| d.cursor_grab().on_drag(crate::ui::pane::DraggedMentions, |d, _, _, cx| cx.new(|_| d.clone())))
                    .child("Mentions"),
            )
            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(c(p.faint)).child(if count == 1 { "1 message".to_string() } else { format!("{count} messages") }))
            .child(div().flex_1())
            .when(count > 0, |d| {
                d.child(
                    icon_button("mentions-clear", "trash", 14.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Clear all".into()), cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            mentions::clear();
                            this.fresh.clear();
                            cx.notify();
                        })),
                )
            })
            .when(split.is_none_or(|s| s.closable), |d| {
                d.child(
                    icon_button("mentions-close", "x", 15.)
                        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if split.is_some() { "Close this split".into() } else { "Close".into() }), cx))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(MentionsEvent::Close))),
                )
            });
        let body = if count == 0 {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_6()
                .text_color(c(p.muted))
                .child(icon("at-sign", 28., p.faint))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("No mentions yet"))
                .child(
                    div()
                        .max_w(px(380.))
                        .text_center()
                        .text_size(px(12.5))
                        .text_color(c(p.faint))
                        .child("Messages that mention you show up here."),
                )
                .into_any_element()
        } else {
            let weak = cx.entity().downgrade();
            let rows = list(self.list.clone(), move |ix, _, cx| {
                let Some(m) = items.get(ix) else { return div().into_any_element() };
                let ctx = RowCtx {
                    // A chat that was closed leaves nothing to act on, but the message still shows whole.
                    room: rooms.get(&m.channel).cloned().unwrap_or_else(WeakEntity::new_invalid),
                    // The time is in the line above.
                    settings: config::Settings { show_timestamps: false, ..config::config().read().settings.clone() },
                    multi_platform: false,
                    layout: lay(),
                    chat_font: chat_font.clone(),
                    on_menu: None,
                    flash: None,
                    tint_mentions: false,
                    select: None,
                    on_reply: None,
                };
                weak.update(cx, |_, cx| MentionsPage::render_row(m, ix, fresh.contains(&key(m)), compact, ctx, cx)).unwrap_or_else(|_| div().into_any_element())
            })
            .size_full();
            let waiting = self.waiting;
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(rows)
                .child(crate::ui::scrollbar::list_scrollbar("mentions-scroll", &self.list))
                .when(waiting > 0, |d| {
                    d.child(
                        div().absolute().bottom(px(8.)).left_0().right_0().flex().justify_center().child(
                            div()
                                .id("mentions-new")
                                .flex()
                                .items_center()
                                .gap_1()
                                .px_3()
                                .h(px(26.))
                                .rounded_full()
                                .bg(c(p.accent))
                                .text_color(c(p.on_accent))
                                .text_size(px(12.))
                                .cursor_pointer()
                                .shadow_md()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.refresh(true);
                                    cx.notify();
                                }))
                                .child(icon("arrow-down", 12., p.on_accent))
                                .child(if waiting == 1 { "1 new mention".to_string() } else { format!("{waiting} new mentions") }),
                        ),
                    )
                })
                .into_any_element()
        };
        let filters = self.render_filters(cx);
        div()
            .track_focus(&self.focus)
            .capture_any_mouse_down(cx.listener(|this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                if ev.button == gpui_kit::MouseButton::Left {
                    this.focus.focus(window, cx);
                }
            }))
            .flex().flex_col().flex_1().min_w_0().h_full().bg(c(p.bg)).child(header).children(filters).child(body)
            .when(split.is_some_and(|s| s.footer), |d| d.child(div().flex_none().h(px(42.)).border_t_1().border_color(c(p.border_soft))))
    }
}
