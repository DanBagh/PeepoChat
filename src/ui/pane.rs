//! A pane is one chat column: header, message list and composer. The
//! workspace lays several panes side by side for multi-chat.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, anchored, deferred, div, list, prelude::*, px,
};

use crate::config;
use crate::model::{ConnStatus, Platform};
use crate::ui::compact_number;
use crate::ui::message::{RowCtx, render_message};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{self, TooltipContent, TooltipView, icon, icon_button, platform_glyph};

/// A chat being dragged from the sidebar (or a split header) onto a pane.
#[derive(Clone)]
pub struct DraggedRoom {
    pub ix: usize,
    pub name: String,
    pub avatar: Option<String>,
}

impl Render for DraggedRoom {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        div()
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
            .when_some(self.avatar.clone(), |d, url| d.child(crate::images::remote_image(url, 22., 22., 11.)))
            .child(div().text_size(px(13.)).text_color(c(p.text)).child(self.name.clone()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DropSide {
    Left,
    Center,
    Right,
}

pub enum PaneEvent {
    /// A chat was dropped on this pane.
    Drop { room: usize, side: DropSide },
    Focus,
    /// The disabled message box was clicked: show the sign-in menu here.
    SignIn(gpui_kit::Point<gpui_kit::Pixels>),
    Close,
    /// Show the given room (index into the workspace's rooms) here.
    Show(usize),
    AddChannel,
}

impl EventEmitter<PaneEvent> for Pane {}

pub struct Pane {
    pub room: Option<Entity<Room>>,
    composer: Entity<InputState>,
    /// Tab-completion state: (prefix, candidates, index).
    completion: Option<(String, Vec<String>, usize)>,
    /// Set by the workspace before each render.
    pub compact: bool,
    pub focused: bool,
    pub closable: bool,
    pub multi: bool,
    /// Rooms offered by the empty-pane picker: (index, name, live).
    pub choices: Vec<(usize, String, bool, Vec<Platform>)>,
    /// Relative width among the panes.
    pub weight: f32,
    /// Index of this pane's room in the workspace (for dragging).
    pub room_ix: Option<usize>,
    room_sub: Option<Subscription>,
    /// Placeholder currently shown in the message box.
    placeholder: SharedString,
    _subs: Vec<Subscription>,
}

impl Pane {
    pub fn new(room: Option<Entity<Room>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let composer = cx.new(|cx| InputState::new(window, cx).placeholder("Send a message…"));
        let sub = cx.subscribe_in(&composer, window, |this, _input, ev: &InputEvent, window, cx| match ev {
            InputEvent::PressEnter { .. } => this.submit(window, cx),
            InputEvent::Change => this.completion = None,
            _ => {}
        });
        let mut this = Self {
            room: None,
            composer,
            completion: None,
            compact: false,
            focused: false,
            closable: false,
            multi: false,
            choices: Vec::new(),
            room_ix: None,
            weight: 1.0,
            room_sub: None,
            placeholder: SharedString::default(),
            _subs: vec![sub],
        };
        this.set_room(room, cx);
        this
    }

    pub fn set_room(&mut self, room: Option<Entity<Room>>, cx: &mut Context<Self>) {
        self.room_sub = room.as_ref().map(|r| cx.observe(r, |_, _, cx| cx.notify()));
        if let Some(r) = &room {
            r.update(cx, |r, _| {
                r.mark_read();
                r.list.scroll_to_end();
            });
        }
        self.room = room;
        self.completion = None;
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(room) = self.room.clone() else { return };
        room.update(cx, |room, cx| room.send(text, cx));
        self.composer.update(cx, |input, cx| input.set_value("", window, cx));
        self.completion = None;
    }

    /// Tab-completion of emote names and recent chatters.
    fn complete(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        let value = self.composer.read(cx).value().to_string();
        let (head, word) = match value.rfind(' ') {
            Some(i) => (value[..=i].to_string(), value[i + 1..].to_string()),
            None => (String::new(), value.clone()),
        };
        let next = match &mut self.completion {
            Some((_, cands, ix)) if !cands.is_empty() && cands.contains(&word) => {
                *ix = (*ix + 1) % cands.len();
                cands[*ix].clone()
            }
            _ => {
                if word.is_empty() {
                    return;
                }
                let lower = word.to_lowercase().trim_start_matches('@').to_string();
                let r = room.read(cx);
                let mut cands: Vec<String> = Vec::new();
                for ch in &r.channels {
                    cands.extend(crate::emotes::completion_names(ch).into_iter().filter(|n| n.to_lowercase().starts_with(&lower)));
                }
                for m in r.messages.iter().rev().take(500) {
                    if let Some(a) = &m.author {
                        if a.login.starts_with(&lower) || a.display_name.to_lowercase().starts_with(&lower) {
                            let name = if word.starts_with('@') { format!("@{}", a.display_name) } else { a.display_name.to_string() };
                            cands.push(name);
                        }
                    }
                }
                let mut seen = std::collections::HashSet::new();
                cands.retain(|c| seen.insert(c.clone()));
                if cands.is_empty() {
                    return;
                }
                let first = cands[0].clone();
                self.completion = Some((word.clone(), cands, 0));
                first
            }
        };
        self.composer.update(cx, |input, cx| input.set_value(format!("{head}{next} "), window, cx));
    }

    // -----------------------------------------------------------------------

    fn render_header(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> AnyElement {
        let l = lay();
        let p = pal();
        let compact = self.compact;
        let room = room_entity.read(cx);

        // One glyph per platform, with a connection dot; click opens the stream.
        let mut glyphs = div().flex().flex_none().items_center().gap(px(2.));
        let mut split: Vec<String> = Vec::new();
        let mut total: u64 = 0;
        for (ci, ch) in room.channels.iter().enumerate() {
            let info = ch.info();
            let status = room.status.get(&ch.key).cloned().unwrap_or(ConnStatus::Connecting);
            let (dot, status_text) = match &status {
                ConnStatus::Connected => (p.success, "Connected".to_string()),
                ConnStatus::Connecting => (p.warning, "Connecting…".to_string()),
                ConnStatus::Idle(s) => (p.faint, s.clone()),
                ConnStatus::Disconnected(s) => (p.danger, format!("Disconnected: {s}")),
                ConnStatus::Error(s) => (p.danger, format!("Error: {s}")),
            };
            if let Some(lv) = &info.live {
                let v = lv.viewers.unwrap_or(0);
                total += v;
                split.push(format!("{} · {}", info.platform.label(), if lv.viewers.is_some() { compact_number(v) } else { "live".into() }));
            }
            let tip: SharedString = format!(
                "{} · {}\n{}{}\n\nClick to open the stream",
                info.platform.label(),
                info.display_name,
                status_text,
                if info.live.is_some() { " · live" } else { "" }
            )
            .into();
            let url = info.url();
            glyphs = glyphs.child(
                div()
                    .id(("chan-glyph", ci))
                    .relative()
                    .p(px(3.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
                    .on_click(move |_, _, _| {
                        let _ = open::that(&url);
                    })
                    .child(platform_glyph(info.platform, 14.))
                    .child(div().absolute().bottom(px(1.)).right(px(1.)).size(px(5.)).rounded_full().bg(c(dot))),
            );
        }
        let live = !split.is_empty();

        // Current stream title, or the last one while offline.
        let title = room.channels.iter().find_map(|c| c.info.read().live.as_ref().map(|lv| lv.title.clone())).or_else(|| {
            room.channels.iter().find_map(|c| c.info.read().last_title.clone())
        });
        let category = room.channels.iter().find_map(|c| c.info.read().live.as_ref().and_then(|lv| lv.category.clone()));
        let name = room.name.clone();

        let live_badge = live.then(|| {
            let tip: SharedString = if split.len() > 1 { format!("{} watching in total\n\n{}", compact_number(total), split.join("\n")).into() } else { format!("{} watching", compact_number(total)).into() };
            div()
                .id("live-badge")
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .h(px(20.))
                .px(px(6.))
                .rounded(px(4.))
                .bg(c(p.live))
                .text_color(c(0xFFFFFFFF))
                .text_size(px(11.))
                .font_weight(FontWeight::BOLD)
                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
                .child("LIVE")
                .when(total > 0, |d| d.child(icon("eye", 12., 0xFFFFFFDD)).child(compact_number(total)))
        });

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(l.header_height))
            .px_3()
            .border_b_1()
            .border_color(c(p.border_soft))
            .when(self.multi && self.focused, |d| d.border_b_2().border_color(c(p.accent)))
            .bg(c(p.bg))
            .child(
                div()
                    .id("pane-title")
                    .cursor_grab()
                    .when_some(self.room_ix, |d, ix| {
                        let drag = DraggedRoom { ix, name: name.clone(), avatar: room.primary().and_then(|c| c.info().avatar_url) };
                        d.on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
                    })
                    .when(self.multi, |d| d.tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Drag to move this chat to another split".into()), cx)))
                    .flex_none()
                    .max_w(px(if compact { 120. } else { 200. }))
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(l.ui_font_size + 0.5))
                    .text_color(c(p.text))
                    .child(name),
            )
            .children(live_badge)
            .child(glyphs)
            .child(
                div()
                    .id("stream-title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(l.ui_font_size - 1.5))
                    .text_color(c(if live { p.text_dim } else { p.faint }))
                    .when_some(title.clone(), |d, t| {
                        let tip: SharedString = match &category {
                            Some(cat) => format!("{t}\n{cat}").into(),
                            None if !live => format!("{t}\n(last stream)").into(),
                            None => t.clone().into(),
                        };
                        d.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx)).child(t)
                    }),
            )
            .when(self.closable, |d| {
                d.child(
                    icon_button("close-pane", "x", 14.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Close this split".into()), cx))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Close))),
                )
            })
            .into_any_element()
    }

    fn render_chat(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let room = room_entity.read(cx);
        let state = room.list.clone();
        let multi = room.platforms().len() > 1;
        let weak = room_entity.downgrade();
        let room_for_list = room_entity.clone();
        let following = state.is_following_tail();
        let empty = room.messages.is_empty();
        let chat_font: SharedString = th().fonts.chat.clone().into();

        let chat_list = list(state.clone(), move |ix, _window, cx| {
            let ctx = RowCtx {
                room: weak.clone(),
                settings: config::config().read().settings.clone(),
                multi_platform: multi,
                layout: lay(),
                chat_font: chat_font.clone(),
            };
            match room_for_list.read(cx).messages.get(ix) {
                Some(msg) => render_message(msg, ix, &ctx),
                None => div().into_any_element(),
            }
        })
        .size_full();

        let mut container = div().relative().flex_1().min_h_0().bg(c(p.bg)).child(chat_list);

        if empty {
            container = container.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .text_color(c(p.muted))
                    .child(icon("loader-circle", 22., p.faint))
                    .child(div().text_size(px(13.)).child("Waiting for messages…")),
            );
        }

        if !following && !empty {
            let state2 = state.clone();
            container = container.child(
                div().absolute().bottom(px(10.)).left_0().right_0().flex().justify_center().child(
                    div()
                        .id("scroll-bottom")
                        .flex()
                        .items_center()
                        .gap_1p5()
                        .px_3()
                        .py(px(5.))
                        .rounded_full()
                        .bg(c(p.accent))
                        .text_color(c(p.on_accent))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .shadow_lg()
                        .cursor_pointer()
                        .on_click(move |_, _, _| {
                            state2.scroll_to_end();
                            state2.set_follow_mode(gpui_kit::FollowMode::Tail);
                        })
                        .child(icon("arrow-down", 13., p.on_accent))
                        .child(if self.compact { "Latest" } else { "Chat paused · jump to latest" }),
                ),
            );
        }

        if let Some((author, pos)) = room.user_card.clone() {
            container = container.child(self.render_user_card(room_entity, author, pos, cx));
        }
        container.into_any_element()
    }

    fn render_user_card(
        &self,
        room_entity: &Entity<Room>,
        author: crate::model::Author,
        pos: gpui_kit::Point<gpui_kit::Pixels>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = pal();
        let room = room_entity.read(cx);
        let recent = room.messages_from(author.platform, &author.id, 8);
        let channel_url = match author.platform {
            Platform::Twitch => format!("https://twitch.tv/{}", author.login),
            Platform::Kick => format!("https://kick.com/{}", author.login),
            Platform::YouTube => format!("https://youtube.com/channel/{}", author.id),
        };
        let close_room = room_entity.downgrade();
        let close_room2 = room_entity.downgrade();
        let mention = format!("@{} ", author.display_name);
        let composer = self.composer.clone();
        let name_col = name_color(author.color.unwrap_or_else(|| crate::model::fallback_name_color(&author.login)));
        let ts = lay().timestamp_format().to_string();

        let card = div()
            .id("user-card")
            .w(px(320.))
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius + 4.))
            .shadow_lg()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .on_mouse_down_out(move |_, _, cx| {
                let _ = close_room.update(cx, |r, cx| {
                    r.user_card = None;
                    cx.notify();
                });
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(platform_glyph(author.platform, 18.))
                    .child(
                        div().font_weight(FontWeight::BOLD).text_size(px(16.)).text_color(gpui_kit::Hsla::from(name_col)).child(author.display_name.clone()),
                    )
                    .when(author.display_name.to_lowercase() != author.login, |d| {
                        d.child(div().text_color(c(p.muted)).text_size(px(12.)).child(author.login.clone()))
                    })
                    .children(author.badges.iter().map(|b| {
                        widgets::builtin_badge(&b.url, 16.).unwrap_or_else(|| crate::images::remote_image(b.url.clone(), 16., 16., 2.).into_any_element())
                    })),
            )
            .when_some(author.paint.clone(), |d, paint| d.child(div().text_size(px(11.)).text_color(c(p.muted)).child(format!("7TV paint: {}", paint.name))))
            .child(div().text_size(px(11.)).text_color(c(p.faint)).child(format!("Recent messages in this chat ({})", recent.len())))
            .child(div().flex().flex_col().gap_1().max_h(px(220.)).overflow_hidden().children(recent.iter().map(|m| {
                div()
                    .flex()
                    .gap_2()
                    .text_size(px(12.5))
                    .child(div().flex_none().text_color(c(p.timestamp)).child(m.received_at.format(&ts).to_string()))
                    .child(div().text_color(c(p.text_dim)).line_clamp(2).child(m.plain_text.clone()))
            })))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(widgets::button("uc-mention", "Mention", true).on_click(cx.listener(move |_, _, window, cx| {
                        let text = mention.clone();
                        composer.update(cx, |input, cx| {
                            let current = input.value().to_string();
                            input.set_value(format!("{current}{text}"), window, cx);
                        });
                        let _ = close_room2.update(cx, |r, cx| {
                            r.user_card = None;
                            cx.notify();
                        });
                    })))
                    .child(widgets::button("uc-open", format!("Open on {}", author.platform.label()), false).on_click(move |_, _, _| {
                        let _ = open::that(&channel_url);
                    })),
            );

        deferred(anchored().position(pos).snap_to_window_with_margin(px(8.)).child(card)).with_priority(2).into_any_element()
    }

    fn render_composer(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let compact = self.compact;
        let room = room_entity.read(cx);
        let platforms = room.platforms();
        let send = room.send_platform;
        let account = send.and_then(config::account);
        let reply = room.reply_to.clone();
        let room_weak = room_entity.downgrade();
        let room_weak2 = room_entity.downgrade();

        let can_cycle = platforms.len() > 1;
        let signed_in = account.is_some();

        // Platform switcher, only for merged chats.
        let selector = (can_cycle && signed_in).then(|| {
            div()
                .id("send-platform")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .h(px(30.))
                .px(px(6.))
                .rounded(px(l.radius))
                .bg(c(p.elevated))
                .border_1()
                .border_color(c(p.border))
                .cursor_pointer()
                .hover(|s| s.bg(c(p.elevated_2)))
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Platform you are chatting on. Click to switch.".into()), cx))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let Some(room) = room_weak.upgrade() else { return };
                    let (platforms, current) = {
                        let r = room.read(cx);
                        (r.platforms(), r.send_platform)
                    };
                    let i = current.and_then(|c| platforms.iter().position(|p| *p == c)).unwrap_or(0);
                    let next = platforms[(i + 1) % platforms.len()];
                    room.update(cx, |r, cx| r.set_send_platform(next, cx));
                }))
                .when_some(send, |d, pl| d.child(platform_glyph(pl, 15.)))
                .child(icon("chevrons-up-down", 11., p.muted))
        });

        let mut col = div().flex().flex_none().flex_col().gap_1p5().px_2().py_2().bg(c(p.bg)).border_t_1().border_color(c(p.border_soft));
        if let Some(r) = reply {
            let who = r.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default();
            let cross_platform = send.is_some_and(|pl| pl != r.channel.platform);
            col = col.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(px(l.radius - 2.))
                    .bg(c(p.elevated))
                    .text_size(px(12.))
                    .child(icon("reply", 13., p.accent))
                    .child(div().flex_none().text_color(c(p.text_dim)).child(format!("@{who}")))
                    .child(div().flex_1().truncate().text_color(c(p.muted)).child(r.plain_text.clone()))
                    .when(cross_platform, |d| {
                        d.child(
                            div()
                                .id("xplat")
                                .flex_none()
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Different platform: sent as a plain @mention".into()), cx))
                                .child(icon("triangle-alert", 13., p.warning)),
                        )
                    })
                    .child(
                        div()
                            .id("cancel-reply")
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                let _ = room_weak2.update(cx, |r, cx| {
                                    r.reply_to = None;
                                    cx.notify();
                                });
                            })
                            .child(icon("x", 13., p.muted)),
                    ),
            );
        }
        if !signed_in {
            // Greyed-out box: clicking it opens the sign-in menu, like the profile button.
            let label: SharedString = match send {
                Some(pl) if !can_cycle => format!("Sign in to {} to chat", pl.label()).into(),
                _ => "Sign in to chat".into(),
            };
            return col
                .child(
                    div()
                        .id("signin-to-chat")
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(32.))
                        .px_3()
                        .rounded(px(l.radius))
                        .bg(c(p.elevated))
                        .border_1()
                        .border_color(c(p.border_soft))
                        .opacity(0.65)
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .on_click(cx.listener(|_, ev: &gpui_kit::ClickEvent, _, cx| cx.emit(PaneEvent::SignIn(ev.position() - gpui_kit::point(px(0.), px(8.))))))
                        .child(icon("lock", 13., p.faint))
                        .child(div().flex_1().truncate().text_size(px(12.5)).text_color(c(p.faint)).child(label)),
                )
                .into_any_element();
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .children(selector)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                            if ev.keystroke.key == "tab" && !ev.keystroke.modifiers.modified() {
                                cx.stop_propagation();
                                this.complete(window, cx);
                            }
                        }))
                        .child(Input::new(&self.composer)),
                )
                .when(!compact, |d| {
                    d.child(icon_button("send", "send", 15.).p(px(7.)).on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))))
                }),
        )
        .into_any_element()
    }

    fn render_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let mut list_el = div().id("pane-picker").flex().flex_col().gap_1().w_full().max_w(px(280.)).max_h(px(420.)).overflow_y_scroll();
        for (ix, name, live, platforms) in self.choices.clone() {
            list_el = list_el.child(
                div()
                    .id(("pick", ix))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1p5()
                    .rounded(px(lay().radius))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(PaneEvent::Show(ix))))
                    .child(div().flex().gap(px(2.)).children(platforms.iter().map(|pl| platform_glyph(*pl, 14.))))
                    .child(div().flex_1().truncate().text_size(px(13.)).text_color(c(p.text)).child(name))
                    .when(live, |d| d.child(div().size(px(7.)).rounded_full().bg(c(p.live)))),
            );
        }
        div()
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_3()
            .p_4()
            .bg(c(p.bg))
            .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.text)).child("Pick a chat for this split"))
            .child(list_el)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(widgets::button("pick-add", "Add channel", true).on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::AddChannel))))
                    .when(self.closable, |d| {
                        d.child(widgets::button("pick-close", "Close split", false).on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Close))))
                    }),
            )
            .into_any_element()
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // "Send message as <name>…", like Chatterino.
        let placeholder: SharedString = self
            .room
            .as_ref()
            .and_then(|r| r.read(cx).send_platform)
            .and_then(config::account)
            .map(|a| format!("Send message as {}…", a.display_name).into())
            .unwrap_or_else(|| "Send a message…".into());
        if placeholder != self.placeholder {
            self.placeholder = placeholder.clone();
            self.composer.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        let body: Vec<AnyElement> = match self.room.clone() {
            Some(room) => vec![self.render_header(&room, cx), self.render_chat(&room, cx), self.render_composer(&room, cx)],
            None => vec![self.render_picker(cx)],
        };
        let dragging = cx.has_active_drag() && !crate::ui::RESIZING.load(std::sync::atomic::Ordering::Relaxed);
        let p = pal();
        let zone = |id: &'static str, side: DropSide, cx: &mut Context<Self>| {
            div()
                .id(id)
                .h_full()
                .when(side == DropSide::Center, |d| d.flex_1())
                .when(side != DropSide::Center, |d| d.w(gpui_kit::relative(0.3)))
                .drag_over::<DraggedRoom>(move |s, _, _, _| {
                    let s = s.bg(c(p.accent_soft));
                    match side {
                        DropSide::Left => s.border_l_4().border_color(c(p.accent)),
                        DropSide::Right => s.border_r_4().border_color(c(p.accent)),
                        DropSide::Center => s.border_2().border_color(c(p.accent)),
                    }
                })
                .on_drop(cx.listener(move |_, d: &DraggedRoom, _, cx| cx.emit(PaneEvent::Drop { room: d.ix, side })))
        };
        let overlay = dragging.then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .child(zone("drop-left", DropSide::Left, cx))
                .child(zone("drop-center", DropSide::Center, cx))
                .child(zone("drop-right", DropSide::Right, cx))
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                if !this.focused {
                    cx.emit(PaneEvent::Focus);
                }
            }))
            .children(body)
            .children(overlay)
    }
}
