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
    /// Open emote picker.
    picker: Option<EmotePicker>,
    _subs: Vec<Subscription>,
}

struct EmotePicker {
    tab: PickerTab,
    /// Where the button was clicked; the picker opens above it.
    at: gpui_kit::Point<gpui_kit::Pixels>,
    search: Entity<InputState>,
    _sub: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickerTab {
    Channel,
    Mine,
    Global,
}

/// A row of the emote picker: a section heading or a run of emotes.
#[derive(Clone)]
enum PickerRow {
    Heading(SharedString),
    Note(SharedString),
    Emotes(Vec<std::sync::Arc<crate::model::Emote>>),
}

const PICKER_COLS: usize = 8;
const PICKER_CELL: f32 = 38.;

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
            picker: None,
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
        self.picker = None;
        cx.notify();
    }

    fn toggle_picker(&mut self, at: gpui_kit::Point<gpui_kit::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            cx.notify();
            return;
        }
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search emotes…"));
        let sub = cx.subscribe(&search, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        search.update(cx, |i, cx| gpui_kit::Focusable::focus_handle(i, cx).focus(window, cx));
        self.picker = Some(EmotePicker { tab: PickerTab::Channel, at, search, _sub: sub });
        crate::rt::spawn(crate::emotes::load_user_emotes());
        cx.notify();
    }

    /// Add an emote name to the message box.
    fn insert_emote(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.composer.update(cx, |input, cx| {
            let current = input.value().to_string();
            let sep = if current.is_empty() || current.ends_with(' ') { "" } else { " " };
            input.set_value(format!("{current}{sep}{name} "), window, cx);
        });
    }

    /// Picker sections for a tab, or for every tab when searching.
    fn picker_sections(&self, room: &Room, tab: PickerTab) -> Vec<(String, Vec<std::sync::Arc<crate::model::Emote>>, Option<String>)> {
        use crate::model::Platform as P;
        let sorted = |m: &std::collections::HashMap<String, std::sync::Arc<crate::model::Emote>>| {
            let mut v: Vec<_> = m.values().cloned().collect();
            v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
            v
        };
        let mut out = Vec::new();
        let merged = room.channels.len() > 1;
        match tab {
            PickerTab::Channel => {
                for ch in &room.channels {
                    let name = ch.info.read().display_name.clone();
                    let suffix = if merged { format!(" · {name} ({})", ch.key.platform.label()) } else { String::new() };
                    let e = ch.emotes.read();
                    if let Some((_, list)) = e.kick_sets.iter().find(|(l, _)| l != "Global" && l != "Emojis") {
                        out.push((format!("Kick{suffix}"), list.clone(), None));
                    }
                    out.push((format!("7TV{suffix}"), sorted(&e.seventv), None));
                    out.push((format!("BetterTTV{suffix}"), sorted(&e.bttv), None));
                    out.push((format!("FrankerFaceZ{suffix}"), sorted(&e.ffz), None));
                }
            }
            PickerTab::Mine => {
                if room.platforms().contains(&P::Twitch) || config::account(P::Twitch).is_some() {
                    match config::account(P::Twitch) {
                        None => out.push(("Twitch".into(), Vec::new(), Some("Sign in to Twitch to see your subscriber emotes.".into()))),
                        Some(acct) => match crate::emotes::user_emotes().read().get(&acct.user_id) {
                            None => out.push(("Twitch".into(), Vec::new(), Some("Loading your emotes…".into()))),
                            Some(Err(err)) => out.push(("Twitch".into(), Vec::new(), Some(err.clone()))),
                            Some(Ok(groups)) => out.extend(groups.iter().map(|(l, v)| (l.clone(), v.clone(), None))),
                        },
                    }
                }
                if room.platforms().contains(&P::Kick) {
                    out.push(("Kick".into(), Vec::new(), Some("Kick doesn't share which emotes you can use; the Channel tab has this channel's.".into())));
                }
            }
            PickerTab::Global => {
                let g = crate::emotes::global().read();
                for ch in room.channels.iter().filter(|c| c.key.platform == P::Kick).take(1) {
                    for (label, list) in ch.emotes.read().kick_sets.iter().filter(|(l, _)| l == "Global" || l == "Emojis") {
                        out.push((format!("Kick {}", label.to_lowercase()), list.clone(), None));
                    }
                }
                out.push(("7TV global".into(), sorted(&g.seventv), None));
                out.push(("BetterTTV global".into(), sorted(&g.bttv), None));
                out.push(("FrankerFaceZ global".into(), sorted(&g.ffz), None));
            }
        }
        out
    }

    fn picker_rows(&self, room: &Room, picker: &EmotePicker, cx: &gpui_kit::App) -> Vec<PickerRow> {
        let query = picker.search.read(cx).value().trim().to_lowercase();
        let tabs: &[PickerTab] = if query.is_empty() { std::slice::from_ref(&picker.tab) } else { &[PickerTab::Channel, PickerTab::Mine, PickerTab::Global] };
        let mut rows = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for tab in tabs {
            for (label, list, note) in self.picker_sections(room, *tab) {
                let list: Vec<_> = list.into_iter().filter(|e| query.is_empty() || e.name.to_lowercase().contains(&query)).filter(|e| query.is_empty() || seen.insert(e.name.to_string())).collect();
                if list.is_empty() && (note.is_none() || !query.is_empty()) {
                    continue;
                }
                rows.push(PickerRow::Heading(label.into()));
                if let Some(n) = note {
                    rows.push(PickerRow::Note(n.into()));
                }
                rows.extend(list.chunks(PICKER_COLS).map(|c| PickerRow::Emotes(c.to_vec())));
            }
        }
        if rows.is_empty() {
            rows.push(PickerRow::Note(if query.is_empty() { "No emotes yet — they load when the chat connects.".into() } else { format!("No emotes match “{query}”").into() }));
        }
        rows
    }

    fn render_emote_picker(&self, room: &Entity<Room>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let picker = self.picker.as_ref()?;
        let p = pal();
        let rows = std::rc::Rc::new(self.picker_rows(room.read(cx), picker, cx));
        let tab = picker.tab;
        let tab_btn = |id: &'static str, label: &'static str, t: PickerTab, cx: &mut Context<Self>| {
            div()
                .id(id)
                .px_2()
                .py_1()
                .rounded(px(5.))
                .text_size(px(12.5))
                .cursor_pointer()
                .when(t == tab, |d| d.bg(c(p.accent_soft)).text_color(c(p.text)))
                .when(t != tab, |d| d.text_color(c(p.muted)).hover(|s| s.bg(c(p.hover))))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(pk) = &mut this.picker {
                        pk.tab = t;
                    }
                    cx.notify();
                }))
                .child(label)
        };
        let weak = cx.entity().downgrade();
        let list_rows = rows.clone();
        let list = gpui_kit::uniform_list("emote-rows", rows.len(), move |range, _, _| {
            range
                .map(|i| match &list_rows[i] {
                    PickerRow::Heading(t) => div().h(px(PICKER_CELL)).flex().items_end().pb_1().px_1().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(c(pal().faint)).child(t.to_uppercase()).into_any_element(),
                    PickerRow::Note(t) => div().h(px(PICKER_CELL)).flex().items_center().px_1().text_size(px(12.)).text_color(c(pal().muted)).child(t.clone()).into_any_element(),
                    PickerRow::Emotes(list) => div()
                        .h(px(PICKER_CELL))
                        .flex()
                        .children(list.iter().enumerate().map(|(j, e)| {
                            let (w, h) = {
                                let scale = 28. / e.height.max(e.width).max(1.);
                                ((e.width * scale).max(8.), (e.height * scale).max(8.))
                            };
                            let (weak, name, tip) = (weak.clone(), e.name.to_string(), e.clone());
                            div()
                                .id(("emote-cell", i * 64 + j))
                                .size(px(PICKER_CELL))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(|s| s.bg(c(pal().hover)))
                                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Emotes(vec![tip.clone()]), cx))
                                .on_click(move |_, window, cx| {
                                    let _ = weak.update(cx, |this, cx| this.insert_emote(&name, window, cx));
                                })
                                .child(crate::images::remote_image(e.url.clone(), w, h, 0.))
                        }))
                        .into_any_element(),
                })
                .collect::<Vec<_>>()
        })
        .h(px(320.))
        .w_full();

        let panel = div()
            .id("emote-picker")
            .w(px(PICKER_CELL * PICKER_COLS as f32 + 26.))
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius + 4.))
            .shadow_lg()
            .p_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.picker = None;
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    this.picker = None;
                    cx.notify();
                }
            }))
            .child(gpui_kit::component::Sizable::small(Input::new(&picker.search)))
            .child(
                div()
                    .flex()
                    .gap_1()
                    .child(tab_btn("pk-channel", "Channel", PickerTab::Channel, cx))
                    .child(tab_btn("pk-mine", "My emotes", PickerTab::Mine, cx))
                    .child(tab_btn("pk-global", "Global", PickerTab::Global, cx)),
            )
            .child(list);
        Some(
            deferred(anchored().anchor(gpui_kit::Anchor::BottomRight).position(picker.at + gpui_kit::point(px(14.), px(-16.))).snap_to_window_with_margin(px(8.)).child(panel))
                .with_priority(2)
                .into_any_element(),
        )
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
        use crate::platforms::users::{ModAction, short_duration};
        let p = pal();
        let room = room_entity.read(cx);
        let recent = room.messages_from(author.platform, &author.id, 20);
        let profile = room.user_profile.clone();
        let note = room.user_card_note.clone();
        let channel_url = match author.platform {
            Platform::Twitch => format!("https://twitch.tv/{}", author.login),
            Platform::Kick => format!("https://kick.com/{}", author.login),
            Platform::YouTube => format!("https://youtube.com/channel/{}", author.id),
        };
        // Moderation needs a signed-in account on that platform; the API says if we aren't a mod.
        let can_mod = author.platform != Platform::YouTube && config::account(author.platform).is_some() && !author.id.is_empty();
        let weak = room_entity.downgrade();
        let mention = format!("@{} ", author.display_name);
        let composer = self.composer.clone();
        let name_col = name_color(author.color.unwrap_or_else(|| crate::model::fallback_name_color(&author.login)));
        let ts = lay().timestamp_format().to_string();
        let date = |d: &chrono::DateTime<chrono::Local>| d.format("%b %-d, %Y").to_string();

        let close = {
            let weak = weak.clone();
            move |cx: &mut gpui_kit::App| {
                let _ = weak.update(cx, |r, cx| {
                    r.user_card = None;
                    cx.notify();
                });
            }
        };

        // Header: avatar, name, login, badges.
        let avatar_url = profile.as_ref().and_then(|p| p.avatar_url.clone());
        let header = div()
            .flex()
            .gap_3()
            .items_center()
            .child(match &avatar_url {
                Some(url) => crate::images::remote_image(url.clone(), 56., 56., 28.).into_any_element(),
                None => div().size(px(56.)).rounded_full().bg(c(p.elevated_2)).flex().items_center().justify_center().child(platform_glyph(author.platform, 24.)).into_any_element(),
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_1p5()
                            .child(platform_glyph(author.platform, 15.))
                            .child(div().font_weight(FontWeight::BOLD).text_size(px(16.)).text_color(gpui_kit::Hsla::from(name_col)).child(author.display_name.clone()))
                            .children(author.badges.iter().map(|b| {
                                widgets::builtin_badge(&b.url, 16.).unwrap_or_else(|| crate::images::remote_image(b.url.clone(), 16., 16., 2.).into_any_element())
                            })),
                    )
                    .when(author.display_name.to_lowercase() != author.login.to_lowercase(), |d| {
                        d.child(div().text_color(c(p.muted)).text_size(px(12.)).child(author.login.clone()))
                    })
                    .when_some(author.paint.clone(), |d, paint| d.child(div().text_size(px(11.)).text_color(c(p.muted)).child(format!("7TV paint: {}", paint.name)))),
            );

        // Facts: created, followers, following, subscribed.
        let fact = |icon_name: &'static str, text: String| {
            div().flex().items_center().gap_1p5().text_size(px(12.)).text_color(c(p.text_dim)).child(icon(icon_name, 13., p.muted)).child(text)
        };
        let mut facts = div().flex().flex_col().gap_1();
        match &profile {
            None if author.platform != Platform::YouTube => facts = facts.child(div().text_size(px(12.)).text_color(c(p.faint)).child("Loading profile…")),
            None => {}
            Some(pr) => {
                if pr.banned {
                    facts = facts.child(fact("ban", "Banned from the platform".into()).text_color(c(p.danger)));
                }
                if let Some(d) = &pr.created {
                    facts = facts.child(fact("calendar", format!("Created {}", date(d))));
                }
                if let Some(n) = pr.followers {
                    facts = facts.child(fact("users", format!("{} followers", compact_number(n))));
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
                            let tier = tier.as_deref().map(|t| format!(" (tier {})", t.trim_end_matches("000"))).unwrap_or_default();
                            fact("star", format!("Subscribed for {m} month{}{tier}", if m == 1 { "" } else { "s" }))
                        }
                        (None, Some(t)) => fact("star-off", format!("Not subscribed ({t})")),
                        (None, None) => fact("star-off", "Not subscribed".into()),
                    });
                }
                if let Some(bio) = pr.bio.clone().filter(|b| !b.trim().is_empty()) {
                    facts = facts.child(div().text_size(px(12.)).text_color(c(p.muted)).line_clamp(3).child(bio));
                }
            }
        }

        // Moderation: timeouts like Chatterino, then ban and unban.
        let moderation = can_mod.then(|| {
            let mut row = div().flex().flex_wrap().gap_1();
            for secs in [1u64, 30, 60, 300, 1800, 3600, 86_400, 604_800] {
                let (weak, author) = (weak.clone(), author.clone());
                row = row.child(
                    div()
                        .id(SharedString::from(format!("uc-to-{secs}")))
                        .px(px(7.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .bg(c(p.elevated_2))
                        .text_size(px(11.5))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(p.accent_soft)))
                        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("Time out for {}", short_duration(secs)).into()), cx))
                        .on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |r, cx| r.moderate(&author, ModAction::Timeout(secs), cx));
                        })
                        .child(short_duration(secs)),
                );
            }
            let (w1, a1, w2, a2) = (weak.clone(), author.clone(), weak.clone(), author.clone());
            div()
                .flex()
                .flex_col()
                .gap_1p5()
                .pt_1()
                .border_t_1()
                .border_color(c(p.border_soft))
                .child(div().text_size(px(11.)).text_color(c(p.faint)).child("MODERATION"))
                .child(row)
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(widgets::button("uc-ban", "Ban", false).text_color(c(p.danger)).on_click(move |_, _, cx| {
                            let _ = w1.update(cx, |r, cx| r.moderate(&a1, ModAction::Ban, cx));
                        }))
                        .child(widgets::button("uc-unban", "Unban", false).on_click(move |_, _, cx| {
                            let _ = w2.update(cx, |r, cx| r.moderate(&a2, ModAction::Unban, cx));
                        })),
                )
        });

        let card = div()
            .id("user-card")
            .w(px(340.))
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius + 4.))
            .shadow_lg()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .on_mouse_down_out({
                let close = close.clone();
                move |_, _, cx| close(cx)
            })
            .child(header)
            .child(facts)
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(widgets::button("uc-mention", "Mention", true).on_click(cx.listener({
                        let close = close.clone();
                        move |_, _, window, cx| {
                            let text = mention.clone();
                            composer.update(cx, |input, cx| {
                                let current = input.value().to_string();
                                input.set_value(format!("{current}{text}"), window, cx);
                            });
                            close(cx);
                        }
                    })))
                    .child(widgets::button("uc-open", format!("Open on {}", author.platform.label()), false).on_click(move |_, _, _| {
                        let _ = open::that(&channel_url);
                    })),
            )
            .children(moderation)
            .when_some(note, |d, (ok, text)| d.child(div().text_size(px(12.)).text_color(if ok { c(p.success) } else { c(p.danger) }).child(text)))
            .child(div().text_size(px(11.)).text_color(c(p.faint)).child(format!("RECENT MESSAGES HERE ({})", recent.len())))
            .child(
                div()
                    .id("uc-recent")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .children(recent.iter().enumerate().map(|(i, m)| {
                        let deleted = m.is_deleted();
                        let (weak, author, id) = (weak.clone(), author.clone(), m.id.clone());
                        div()
                            .id(("uc-msg", i))
                            .group("uc-msg")
                            .flex()
                            .gap_2()
                            .text_size(px(12.5))
                            .when(deleted, |d| d.opacity(0.45))
                            .child(div().flex_none().text_color(c(p.timestamp)).child(m.received_at.format(&ts).to_string()))
                            .child(div().flex_1().text_color(c(p.text_dim)).line_clamp(3).child(m.plain_text.clone()))
                            .when(can_mod && !deleted && !id.is_empty(), |d| {
                                d.child(
                                    div()
                                        .id(("uc-del", i))
                                        .flex_none()
                                        .opacity(0.)
                                        .group_hover("uc-msg", |s| s.opacity(1.))
                                        .cursor_pointer()
                                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Delete message".into()), cx))
                                        .on_click(move |_, _, cx| {
                                            let _ = weak.update(cx, |r, cx| r.moderate(&author, ModAction::Delete(id.clone()), cx));
                                        })
                                        .child(icon("trash", 13., p.danger)),
                                )
                            })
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
                        .relative()
                        // Room on the right for the emote button laid over the box.
                        .child(Input::new(&self.composer).suffix(div().w(px(18.))))
                        .child(
                            div()
                                .id("emote-picker-btn")
                                .absolute()
                                .right(px(8.))
                                .top_0()
                                .bottom_0()
                                .flex()
                                .items_center()
                                .cursor_pointer()
                                .opacity(if self.picker.is_some() { 1. } else { 0.7 })
                                .hover(|s| s.opacity(1.))
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Emotes (Twitch, 7TV, BTTV, FFZ, Kick)".into()), cx))
                                .on_mouse_down(
                                    gpui_kit::MouseButton::Left,
                                    cx.listener(|this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.toggle_picker(ev.position, window, cx);
                                    }),
                                )
                                .child(icon("face-slightly-smiling", 16., p.muted))
                                .children(self.render_emote_picker(room_entity, cx)),
                        ),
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
