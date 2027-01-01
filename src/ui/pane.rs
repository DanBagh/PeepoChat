//! A pane is one chat column: header, message list and composer. The
//! workspace lays several panes side by side for multi-chat.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription,
    Window, anchored, div, list, prelude::*, px, ListAlignment, ListState,
};
use std::rc::Rc;

use crate::config;
use crate::model::{ConnStatus, Platform};
use crate::ui::compact_number;
use crate::platforms::moderation::Mode;
use crate::ui::message::{RowCtx, render_dated};
use crate::ui::emote_edit::EmoteEdit;
use crate::ui::chatters::ChattersPanel;
use crate::ui::mentions::MentionsPage;
use crate::ui::mod_panel::{ModPanel, ModPanelEvent};
use crate::ui::points_panel::{self, PointsPanel};
use crate::ui::uploads::{self, Uploaded, Uploads};
use crate::ui::room::Room;
use crate::ui::select::{self, SelectList};
use crate::ui::theme::*;
use crate::ui::widgets::{self, RichTip, TipIcon, TipRow, TooltipContent, TooltipView, icon, icon_button, platform_glyph};

/// Mentions being dragged from its button (or its split's header) onto a pane.
#[derive(Clone)]
pub struct DraggedMentions;

impl Render for DraggedMentions {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        drag_chip(icon("at-sign", 18., pal().accent), "Mentions".into())
    }
}

/// What follows the mouse while dragging.
fn drag_chip(picture: impl IntoElement, name: SharedString) -> gpui_kit::Div {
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
        .child(picture)
        .child(div().text_size(px(13.)).text_color(c(p.text)).child(name))
}

/// A chat being dragged from the sidebar (or a split header) onto a pane.
#[derive(Clone)]
pub struct DraggedRoom {
    pub ix: usize,
    pub name: String,
    pub avatar: Option<String>,
}

impl Render for DraggedRoom {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let picture = div().children(self.avatar.clone().map(|url| crate::images::remote_image(url, 22., 22., 11.)));
        drag_chip(picture, self.name.clone().into())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DropSide {
    Left,
    Center,
    Right,
    Top,
    Bottom,
}

pub enum PaneEvent {
    /// A chat was dropped on this pane.
    Drop { room: usize, side: DropSide },
    /// Mentions was dropped on this pane.
    DropMentions(DropSide),
    /// Something needs permissions the sign-in on this platform doesn't have yet.
    SignInAgain(Platform),
    /// Keep this split's chat, or stop keeping it.
    Pin,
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
    /// Picking another chat doesn't replace this one.
    pub pinned: bool,
    /// Shows Mentions instead of a chat.
    pub mentions: Option<(Entity<MentionsPage>, Subscription)>,
    composer: Entity<InputState>,
    /// Pictures and videos pasted in the message box, on their way to becoming links.
    uploads: Entity<Uploads>,
    /// Suggestions for the word being typed (`:emo` for emotes, `@na` for chatters).
    suggest: Option<Suggest>,
    /// Messages sent from this box, for the up and down arrows.
    history: History,
    /// Set by the workspace before each render.
    pub compact: bool,
    pub focused: bool,
    pub closable: bool,
    pub multi: bool,
    /// Rooms offered by the empty-pane picker: (index, name, live).
    pub choices: Vec<(usize, String, bool, Vec<Platform>)>,
    /// Its place among the splits.
    pub slot: crate::ui::splits::Slot,
    /// Index of this pane's room in the workspace (for dragging).
    pub room_ix: Option<usize>,
    room_sub: Option<Subscription>,
    /// Placeholder currently shown in the message box.
    placeholder: SharedString,
    /// Open emote picker.
    picker: Option<EmotePicker>,
    /// Right-clicked message and where.
    /// Right-click menu of the header: a channel's glyph (index) or the chat.
    header_menu: Option<(HeaderMenu, gpui_kit::Point<gpui_kit::Pixels>)>,
    /// Open moderator panel, and where its button is.
    mod_panel: Option<(Entity<ModPanel>, gpui_kit::Point<gpui_kit::Pixels>)>,
    mod_panel_sub: Option<Subscription>,
    /// Open list of who's in the chat, and where.
    chatters: Option<(Entity<ChattersPanel>, gpui_kit::Point<gpui_kit::Pixels>)>,
    /// Open channel points, and where.
    points: Option<(Entity<PointsPanel>, gpui_kit::Point<gpui_kit::Pixels>)>,
    /// Asking for an emote's name, and where.
    emote_edit: Option<(Entity<EmoteEdit>, gpui_kit::Point<gpui_kit::Pixels>)>,
    /// New messages gliding in.
    glide: Rc<std::cell::Cell<Glide>>,
    /// The menu or picker on screen in a pop-up.
    shown_popup: Option<PanePopup>,
    /// New messages wait below while text is being selected.
    held: bool,
    /// Redraws in a second, while a poll counts down.
    banner_tick: Option<gpui_kit::Task<()>>,
    /// Picked in the header's menu: open the list of chatters here on the next draw.
    want_chatters: Option<gpui_kit::Point<gpui_kit::Pixels>>,
    /// Search box of the empty-split chat picker.
    pick_search: Entity<InputState>,
    /// Room on the left for the sidebar button over the message box.
    pub gutter: f32,
    /// The same on the right, when the sidebar is on the right.
    pub gutter_right: f32,
    /// The same, before the chat's name when the sidebar is on top.
    pub gutter_top: f32,
    /// Ctrl+F search in this chat.
    search: Option<ChatSearch>,
    _subs: Vec<Subscription>,
}

struct EmotePicker {
    tab: PickerTab,
    /// Where the button was clicked; the picker opens above it.
    at: gpui_kit::Point<gpui_kit::Pixels>,
    search: Entity<InputState>,
    _sub: Subscription,
}

/// What a pane shows in a pop-up.
#[derive(Clone, Copy, PartialEq, Debug)]
enum PanePopup {
    Header(HeaderMenu, gpui_kit::Point<gpui_kit::Pixels>),
    Picker,
    Moderate(gpui_kit::EntityId),
    Chatters(gpui_kit::EntityId),
    Emote(gpui_kit::EntityId),
    Points(gpui_kit::EntityId),
}

/// What the header's menu shows: one channel's links, things to do with the chat, or its translation.
#[derive(Clone, Copy, PartialEq, Debug)]
enum HeaderMenu {
    Channel(usize),
    Chat,
    Translation,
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
            InputEvent::Change => {
                // The draft was filled in by a completion, which Tab can still change.
                let value = this.composer.read(cx).value().to_string();
                if this.suggest.as_ref().is_some_and(|s| s.filled.as_ref() == Some(&value)) {
                    return;
                }
                // A message brought back with the arrow keys isn't being typed, so it doesn't open suggestions.
                if std::mem::take(&mut this.history.recalled) {
                    this.suggest = None;
                    return;
                }
                this.update_suggest(cx);
            }
            _ => {}
        });
        let pick_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search chats…"));
        let pick_sub = cx.subscribe(&pick_search, |this: &mut Self, _, ev: &InputEvent, cx| match ev {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => {
                if let Some(ix) = this.filtered_choices(cx).first().map(|c| c.0) {
                    cx.emit(PaneEvent::Show(ix));
                }
            }
            _ => {}
        });
        let uploads = cx.new(|_| Uploads::default());
        if let Ok(files) = std::env::var("PEEPOCHAT_DEV_PASTE") {
            let paths = gpui_kit::ExternalPaths(files.split(';').map(Into::into).collect());
            uploads::take(&uploads, &gpui_kit::ClipboardItem { entries: vec![gpui_kit::ClipboardEntry::ExternalPaths(paths)] }, cx);
        }
        let uploads_sub = cx.subscribe_in(&uploads, window, |this: &mut Self, _, Uploaded(link), window, cx| {
            this.composer.update(cx, |input, cx| {
                let (text, caret) = crate::upload::with_link(&input.value(), input.cursor(), link);
                if caret == text.len() {
                    input.set_value(text, window, cx);
                } else {
                    // The cursor lands at the end of a new value, which gives its position before the link.
                    input.set_value(text[..caret].to_string(), window, cx);
                    let caret = input.cursor_position();
                    input.set_value(text, window, cx);
                    input.set_cursor_position(caret, window, cx);
                }
            });
            cx.notify();
        });
        // Key bindings (Tab moves focus, Enter sends) run before key-down listeners, so the suggestion keys are caught here first, while this pane's message box has focus.
        let weak = cx.entity().downgrade();
        let keys_sub = cx.intercept_keystrokes(move |ev, window, cx| {
            let Some(pane) = weak.upgrade() else { return };
            let mods = ev.keystroke.modifiers;
            let shift_tab = ev.keystroke.key == "tab" && mods.shift && !(mods.control || mods.alt || mods.platform);
            // Ctrl+E opens the emotes, Ctrl+Enter sends and keeps the text, like Chatterino.
            let ctrl = mods.secondary(cx) && !(mods.shift || mods.alt) && matches!(ev.keystroke.key.as_str(), "e" | "enter");
            if mods.modified() && !shift_tab && !ctrl {
                return;
            }
            pane.update(cx, |this, cx| {
                if !gpui_kit::Focusable::focus_handle(this.composer.read(cx), cx).is_focused(window) {
                    return;
                }
                let key = ev.keystroke.key.as_str();
                if ctrl {
                    cx.stop_propagation();
                    if key == "enter" {
                        this.send_draft(true, window, cx);
                    } else {
                        let b = this.composer.read(cx).input_bounds();
                        this.toggle_picker(gpui_kit::point(b.right() - px(8.), b.center().y), window, cx);
                    }
                    return;
                }
                if key == "tab" {
                    if this.complete(shift_tab, window, cx) {
                        cx.stop_propagation();
                    }
                    return;
                }
                // Left and right move through the suggestions, up and down through sent messages.
                let used = (this.list_shown() && this.suggest_key(key, window, cx)) || this.history_key(key, window, cx);
                // Moving the cursor onto or off a `:word` opens or closes the suggestions.
                if !used && matches!(key, "left" | "right" | "home" | "end") {
                    cx.defer_in(window, |this, _, cx| {
                        this.update_suggest(cx);
                        // Moving through plain words isn't typing them.
                        if this.suggest.as_ref().is_some_and(|s| !s.asked) {
                            this.suggest = None;
                        }
                    });
                }
                if used {
                    cx.stop_propagation();
                }
            });
        });
        let mut this = Self {
            room: None,
            composer,
            uploads,
            suggest: None,
            history: History::default(),
            compact: false,
            focused: false,
            closable: false,
            multi: false,
            choices: Vec::new(),
            room_ix: None,
            slot: Default::default(),
            room_sub: None,
            placeholder: SharedString::default(),
            picker: None,
            header_menu: None,
            mod_panel: None,
            mod_panel_sub: None,
            mentions: None,
            pinned: false,
            chatters: None,
            points: None,
            emote_edit: None,
            glide: Default::default(),
            shown_popup: None,
            held: false,
            banner_tick: None,
            want_chatters: None,
            pick_search,
            gutter: 0.,
            gutter_right: 0.,
            gutter_top: 0.,
            search: None,
            _subs: vec![sub, pick_sub, keys_sub, uploads_sub],
        };
        this.set_room(room, cx);
        this
    }

    pub fn set_mentions(&mut self, page: (Entity<MentionsPage>, Subscription), cx: &mut Context<Self>) {
        self.set_room(None, cx);
        self.mentions = Some(page);
    }

    pub fn set_room(&mut self, room: Option<Entity<Room>>, cx: &mut Context<Self>) {
        self.mentions = None;
        self.pinned &= room.is_some();
        if self.room != room {
            self.leave_thread(cx);
        }
        self.room_sub = room.as_ref().map(|r| cx.observe(r, |_, _, cx| cx.notify()));
        if let Some(r) = &room {
            r.update(cx, |r, _| {
                r.mark_read();
                r.list.scroll_to_end();
            });
        }
        self.room = room;
        self.suggest = None;
        self.picker = None;
        self.header_menu = None;
        self.mod_panel = None;
        self.chatters = None;
        self.points = None;
        self.emote_edit = None;
        self.glide = Default::default();
        cx.notify();
    }

    /// The selection changed: keep the chat still while the mouse is down, so the text doesn't move away.
    fn selecting(&mut self, cx: &mut Context<Self>) {
        if select::dragging()
            && let Some(room) = &self.room
        {
            let list = &room.read(cx).list;
            if list.is_following_tail() {
                leave_bottom(list, 0.);
                self.held = true;
            }
        }
        cx.notify();
    }

    /// Done selecting: back to the newest messages, if that's where it was.
    fn release_chat(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.held)
            && let Some(room) = &self.room
        {
            let list = &room.read(cx).list;
            list.scroll_to_end();
            list.set_follow_mode(gpui_kit::FollowMode::Tail);
            cx.notify();
        }
    }

    /// Put the cursor in the message box (Enter anywhere in the window).
    pub fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.room.is_some() {
            self.composer.update(cx, |input, cx| gpui_kit::Focusable::focus_handle(input, cx).focus(window, cx));
        }
    }

    /// Chats offered by the empty-split picker, filtered by its search box.
    fn filtered_choices(&self, cx: &gpui_kit::App) -> Vec<(usize, String, bool, Vec<Platform>)> {
        let q = self.pick_search.read(cx).value().trim().to_lowercase();
        let mut out: Vec<_> = self.choices.iter().filter(|(_, name, _, _)| q.is_empty() || name.to_lowercase().contains(&q)).cloned().collect();
        if !q.is_empty() {
            out.sort_by_key(|(_, name, _, _)| !name.to_lowercase().starts_with(&q));
        }
        out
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
                        None => out.push(("Twitch".into(), Vec::new(), Some("Sign in for your subscriber emotes.".into()))),
                        Some(acct) => match crate::emotes::user_emotes().read().get(&acct.user_id) {
                            None => out.push(("Twitch".into(), Vec::new(), Some("Loading your emotes…".into()))),
                            Some(Err(err)) => out.push(("Twitch".into(), Vec::new(), Some(err.clone()))),
                            Some(Ok(groups)) => out.extend(groups.iter().map(|(l, v)| (l.clone(), v.clone(), None))),
                        },
                    }
                }
                if room.platforms().contains(&P::Kick) {
                    out.push(("Kick".into(), Vec::new(), Some("Kick doesn't share which emotes you can use.".into())));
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
            rows.push(PickerRow::Note(if query.is_empty() { "No emotes yet".into() } else { format!("No emotes match “{query}”").into() }));
        }
        rows
    }

    /// Open, swap or close the pop-up to match the header menu and emote picker.
    fn sync_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let want = match (self.header_menu, &self.picker) {
            (Some((target, at)), _) => Some(PanePopup::Header(target, at)),
            (None, Some(_)) => Some(PanePopup::Picker),
            (None, None) => match (&self.emote_edit, &self.mod_panel) {
                (Some((e, _)), _) => Some(PanePopup::Emote(e.entity_id())),
                (None, m) => m.as_ref().map(|(m, _)| PanePopup::Moderate(m.entity_id())).or(self.chatters.as_ref().map(|(m, _)| PanePopup::Chatters(m.entity_id()))).or(self.points.as_ref().map(|(m, _)| PanePopup::Points(m.entity_id()))),
            },
        };
        if want == self.shown_popup {
            return;
        }
        self.shown_popup = want;
        let Some(want) = want else {
            crate::ui::popup::close_all(cx);
            return;
        };
        let (at, focus) = match (want, &self.picker) {
            (PanePopup::Header(_, at), _) => (at, None),
            (PanePopup::Picker, Some(pk)) => (pk.at, Some(gpui_kit::Focusable::focus_handle(pk.search.read(cx), cx))),
            (PanePopup::Picker, None) => return,
            (PanePopup::Emote(_), _) => match &self.emote_edit {
                Some((e, at)) => (*at, Some(e.read(cx).focus(cx))),
                None => return,
            },
            (PanePopup::Chatters(_), _) => match &self.chatters {
                Some((m, at)) => (*at, Some(m.read(cx).focus(cx))),
                None => return,
            },
            (PanePopup::Points(_), _) => match &self.points {
                Some((m, at)) => (*at, Some(m.read(cx).focus(cx))),
                None => return,
            },
            (PanePopup::Moderate(_), _) => match &self.mod_panel {
                Some((m, at)) => (*at, Some(m.read(cx).focus(cx))),
                None => return,
            },
        };
        let pane = cx.entity().downgrade();
        let closed = pane.clone();
        let on_close: Box<dyn FnOnce(&mut gpui_kit::App)> = Box::new(move |cx| {
            let _ = closed.update(cx, |this, cx| {
                if this.shown_popup == Some(want) {
                    this.shown_popup = None;
                    this.header_menu = None;
                    this.picker = None;
                    this.mod_panel = None;
                    this.chatters = None;
                    this.points = None;
                    this.emote_edit = None;
                    cx.notify();
                }
            });
        });
        let options = crate::ui::popup::Options { focus, on_close: Some(on_close) };
        crate::ui::popup::open_with(window, at, options, cx, move |place, _, cx| {
            pane.update(cx, |this, cx| {
                let room = this.room.clone()?;
                match want {
                    PanePopup::Header(..) => this.render_header_menu(&room, place.anchor, cx),
                    PanePopup::Picker => this.render_emote_picker(&room, place.anchor, cx),
                    PanePopup::Emote(_) => {
                        let (edit, _) = this.emote_edit.as_ref()?;
                        Some(anchored().position(place.anchor).snap_to_window_with_margin(px(8.)).child(edit.clone()).into_any_element())
                    }
                    PanePopup::Chatters(_) => {
                        let (panel, _) = this.chatters.as_ref()?;
                        Some(anchored().position(place.anchor + gpui_kit::point(px(-20.), px(14.))).snap_to_window_with_margin(px(8.)).child(panel.clone()).into_any_element())
                    }
                    PanePopup::Points(_) => {
                        let (panel, _) = this.points.as_ref()?;
                        Some(anchored().anchor(gpui_kit::Anchor::BottomRight).position(place.anchor + gpui_kit::point(px(14.), px(-16.))).snap_to_window_with_margin(px(8.)).child(panel.clone()).into_any_element())
                    }
                    PanePopup::Moderate(_) => {
                        let (panel, _) = this.mod_panel.as_ref()?;
                        Some(anchored().anchor(gpui_kit::Anchor::TopRight).position(place.anchor + gpui_kit::point(px(12.), px(14.))).snap_to_window_with_margin(px(8.)).child(panel.clone()).into_any_element())
                    }
                }
            })
            .ok()
            .flatten()
            .unwrap_or_else(|| div().into_any_element())
        });
    }

    fn render_emote_picker(&self, room: &Entity<Room>, at: gpui_kit::Point<gpui_kit::Pixels>, cx: &mut Context<Self>) -> Option<AnyElement> {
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
            // Wheel and clicks stop here instead of reaching the chat underneath.
            .occlude()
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
        Some(anchored().anchor(gpui_kit::Anchor::BottomRight).position(at + gpui_kit::point(px(14.), px(-16.))).snap_to_window_with_margin(px(8.)).child(panel).into_any_element())
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_draft(false, window, cx);
    }

    /// Send what's in the message box; `keep` leaves it there to send again.
    fn send_draft(&mut self, keep: bool, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.composer.read(cx).value().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(room) = self.room.clone() else { return };
        self.history.push(text.clone());
        let text = {
            let cfg = config::config().read();
            let own = crate::commands::find(&cfg.settings.commands, &text);
            own.map(|(cmd, words)| {
                let mut context = room.read(cx).command_context();
                context.set("input.text", words);
                crate::commands::expand(&cmd.text, words, &context)
            })
        }
        .unwrap_or(text);
        self.run_or_send(&text, window, cx);
        if !keep {
            self.composer.update(cx, |input, cx| input.set_value("", window, cx));
        }
        self.suggest = None;
        cx.notify();
    }

    /// Do what a command says, or send the text as a message.
    fn run_or_send(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        if text.is_empty() || self.run_command(text, window, cx) {
            return;
        }
        let text = replace_shortcodes(text);
        let in_thread = self.search.as_ref().is_some_and(|s| s.thread.is_some());
        room.update(cx, |room, cx| {
            // With a conversation open, every message goes to it.
            let target = room.reply_to.clone().filter(|_| in_thread);
            room.send(text, cx);
            room.reply_to = target;
        });
    }

    fn open_chatters(&mut self, at: gpui_kit::Point<gpui_kit::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        self.chatters = ChattersPanel::open(&room, window, cx).map(|m| (m, at));
        cx.notify();
    }

    fn open_points(&mut self, at: gpui_kit::Point<gpui_kit::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        self.points = PointsPanel::open(&room, window, cx).map(|m| (m, at));
        cx.notify();
    }

    fn open_mod_panel(&mut self, phrase: &str, at: gpui_kit::Point<gpui_kit::Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        self.mod_panel = ModPanel::open(&room, phrase, window, cx).map(|m| (m, at));
        self.mod_panel_sub = self.mod_panel.as_ref().map(|(m, _)| {
            cx.subscribe(m, |this, _, ev: &ModPanelEvent, cx| {
                let ModPanelEvent::SignInAgain(platform) = ev;
                cx.emit(PaneEvent::SignInAgain(*platform));
                this.mod_panel = None;
                cx.notify();
            })
        });
        if self.mod_panel.is_none() {
            room.update(cx, |r, cx| r.note("You don't moderate this chat.", cx));
        }
        cx.notify();
    }

    /// Commands handled by PeepoChat itself. Returns false for anything else, which is sent as typed.
    fn run_command(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        use crate::platforms::users::ModAction;
        let Some(rest) = text.strip_prefix('/') else { return false };
        let Some(room) = self.room.clone() else { return false };
        let mut parts = rest.splitn(2, ' ');
        let cmd = parts.next().unwrap_or_default().to_lowercase();
        let args = parts.next().unwrap_or_default().trim().to_string();
        let first = args.split_whitespace().next().unwrap_or_default().trim_start_matches('@').to_string();
        let note = |text: String, cx: &mut Context<Self>| room.update(cx, |r, cx| r.note(text, cx));
        let need_name = |usage: &str, cx: &mut Context<Self>| {
            note(format!("Usage: {usage}"), cx);
        };
        match cmd.as_str() {
            "help" | "commands" => {
                for (name, what) in COMMANDS {
                    note(format!("{name} · {what}"), cx);
                }
                let own = config::config().read().settings.commands.clone();
                for c in own.iter().filter(|c| !c.trigger.is_empty()) {
                    note(format!("{} · {}", c.trigger, c.text), cx);
                }
            }
            "clear" => room.update(cx, |r, cx| r.clear_local(cx)),
            "w" | "whisper" => {
                let text = args.splitn(2, ' ').nth(1).unwrap_or_default().trim().to_string();
                if first.is_empty() || text.is_empty() {
                    need_name("/w name message", cx);
                } else {
                    let room = room.downgrade();
                    cx.spawn(async move |_, cx| {
                        if let Err(err) = crate::rt::run(crate::platforms::eventsub::send_whisper(first, text)).await {
                            let _ = room.update(cx, |r, cx| r.note(format!("{err:#}"), cx));
                        }
                    })
                    .detach();
                }
            }
            "search" | "find" => {
                self.open_search(window, cx);
                if !args.is_empty() {
                    self.dev_search(&args, window, cx);
                }
            }
            "user" | "usercard" => {
                if first.is_empty() {
                    need_name("/user name", cx);
                } else {
                    let platform = room.read(cx).send_platform.or_else(|| room.read(cx).platforms().first().copied());
                    if let Some(platform) = platform {
                        let author = room.read(cx).find_author(&first, platform);
                        let at = gpui_kit::point(px(120.), px(120.));
                        crate::ui::usercard::open_user_card(room.downgrade(), author, window, at, cx);
                    }
                }
            }
            "ignore" | "unignore" => {
                if first.is_empty() {
                    need_name(&format!("/{cmd} name"), cx);
                } else {
                    let on = cmd == "ignore";
                    crate::highlights::set_user_ignored(&first, on);
                    note(if on { format!("Ignoring {first}.") } else { format!("No longer ignoring {first}.") }, cx);
                }
            }
            "ban" | "unban" => {
                if first.is_empty() {
                    need_name(&format!("/{cmd} name"), cx);
                } else {
                    let action = if cmd == "ban" { ModAction::Ban } else { ModAction::Unban };
                    room.update(cx, |r, cx| r.moderate_name(&first, action, cx));
                }
            }
            "timeout" | "to" => {
                let secs = args.split_whitespace().nth(1).map(parse_duration).unwrap_or(Some(600));
                match (first.is_empty(), secs) {
                    (false, Some(secs)) => room.update(cx, |r, cx| r.moderate_name(&first, ModAction::Timeout(secs), cx)),
                    _ => need_name("/timeout name [10m | 1h | 1d | seconds]", cx),
                }
            }
            "untimeout" => {
                if first.is_empty() {
                    need_name("/untimeout name", cx);
                } else {
                    room.update(cx, |r, cx| r.moderate_name(&first, ModAction::Unban, cx));
                }
            }
            "nuke" | "mod" => {
                let b = self.composer.read(cx).input_bounds();
                self.open_mod_panel(if cmd == "nuke" { &args } else { "" }, b.center(), window, cx);
            }
            "slow" | "slowoff" | "followers" | "followersoff" | "subscribers" | "subscribersoff" | "emoteonly" | "emoteonlyoff" | "uniquechat" | "uniquechatoff" | "shield" | "shieldoff" => {
                let (name, on) = cmd.strip_suffix("off").map_or((cmd.as_str(), true), |n| (n, false));
                let mode = match name {
                    "slow" => Mode::Slow,
                    "followers" => Mode::Followers,
                    "subscribers" => Mode::Subs,
                    "emoteonly" => Mode::Emotes,
                    "uniquechat" => Mode::Unique,
                    _ => Mode::Shield,
                };
                let length = match mode {
                    Mode::Slow if first.is_empty() => Some(30),
                    Mode::Slow => parse_duration(&first),
                    Mode::Followers if first.is_empty() => Some(0),
                    // A bare number is minutes, as on Twitch.
                    Mode::Followers => first.parse().ok().or_else(|| parse_duration(&first).map(|s| s / 60)),
                    _ => Some(0),
                };
                let key = room.read(cx).send_platform.and_then(|p| room.read(cx).channels.iter().find(|c| c.key.platform == p).map(|c| c.key.clone()));
                match (key, length) {
                    (Some(key), Some(n)) => room.update(cx, |r, cx| r.set_mode(&key, mode, on.then_some(n), cx)),
                    _ => need_name(&format!("/{name} [length]"), cx),
                }
            }
            "clearchat" => {
                let key = room.read(cx).send_platform.and_then(|p| room.read(cx).channels.iter().find(|c| c.key.platform == p).map(|c| c.key.clone()));
                if let Some(key) = key {
                    room.update(cx, |r, cx| r.clear_for_everyone(&key, cx));
                }
            }
            "uptime" | "viewers" => {
                let lines: Vec<String> = room
                    .read(cx)
                    .channels
                    .iter()
                    .map(|c| {
                        let i = c.info();
                        match &i.live {
                            Some(l) => format!(
                                "{} on {}: live{}{}",
                                i.display_name,
                                i.platform.label(),
                                l.uptime().map(|u| format!(" for {u}")).unwrap_or_default(),
                                l.viewers.map(|v| format!(" with {} viewers", crate::ui::compact_number(v))).unwrap_or_default()
                            ),
                            None => format!("{} on {}: offline", i.display_name, i.platform.label()),
                        }
                    })
                    .collect();
                for l in lines {
                    note(l, cx);
                }
            }
            "stream" | "open" => {
                let urls: Vec<String> = room.read(cx).channels.iter().map(|c| c.info().url()).collect();
                for u in urls.into_iter().take(1) {
                    crate::rt::open_url(&u);
                }
            }
            _ => return false,
        }
        true
    }

    /// Look at the word the cursor is on: `:` lists emotes and emoji, `@` lists chatters from this chat. Plain words only complete with Tab.
    fn update_suggest(&mut self, cx: &mut Context<Self>) {
        let had = self.suggest.is_some();
        self.suggest = self.find_suggest(false, cx);
        if had || self.suggest.is_some() {
            cx.notify();
        }
    }

    fn list_shown(&self) -> bool {
        self.suggest.as_ref().is_some_and(|s| s.shown)
    }

    /// What the word at the cursor could become. Plain words suggest emotes as you type; `tab` when Tab asked for it: then names and commands count on their own too.
    fn find_suggest(&self, tab: bool, cx: &Context<Self>) -> Option<Suggest> {
        let input = self.composer.read(cx);
        let value = input.value().to_string();
        let (mut start, end) = word_at(&value, input.cursor());
        // Right after a word and its space, Tab still completes that word.
        if tab && start == end && value[..end].ends_with(' ') {
            start = word_at(&value, end - 1).0;
        }
        let word = value[start..end].trim_end();
        let r = self.room.as_ref()?.read(cx);
        // Chatters who wrote most recently first.
        let users = |q: &str, at: bool| -> Vec<SuggestItem> {
            let q = q.to_lowercase();
            let mut seen = std::collections::HashSet::new();
            r.messages
                .iter()
                .rev()
                .take(1000)
                .filter_map(|m| m.author.as_ref())
                .filter(|a| a.login.starts_with(&q) || a.display_name.to_lowercase().starts_with(&q))
                .filter(|a| seen.insert(a.login.clone()))
                .take(SUGGEST_MAX)
                .map(|a| SuggestItem::User(a.display_name.clone(), crate::ui::message::name_color_for(a), at))
                .collect()
        };
        let emotes = |overlays: bool| crate::emotes::completions(&r.channels, overlays).into_iter().map(|e| (e.name.to_string(), SuggestItem::Emote(e)));
        let asked = word.starts_with([':', '@']);
        // Short `:D`-like words are more often a face than a search, so there Enter sends unless you moved through the suggestions. The same goes for plain words.
        let mut active = asked;
        let mut items: Vec<SuggestItem> = match word.chars().next() {
            Some('@') => users(&word[1..], true),
            Some(':') if !word.contains("://") => {
                // `:~name` looks through overlay (zero-width) emotes only.
                let overlays = word.starts_with(":~");
                let typed = word[1 + overlays as usize..].trim_end_matches(':');
                active = overlays || typed.chars().count() >= 2;
                let mut all: Vec<_> = emotes(overlays).collect();
                // Not for a lone `:`, where one-letter emoji would fill the top.
                if !overlays && !typed.is_empty() {
                    all.extend(emojis::iter().flat_map(|e| e.shortcodes().map(move |code| (code.to_string(), SuggestItem::Emoji(e.as_str(), code)))));
                }
                // An emoji can have several names that fit; its best one is enough.
                let mut seen = std::collections::HashSet::new();
                let (best, rest) = crate::emotes::best_and_rest(all, typed, false);
                best.into_iter().chain(rest).filter(|i| !matches!(i, SuggestItem::Emoji(e, _) if !seen.insert(*e))).collect()
            }
            Some(_) if word.chars().count() >= 2 && !word.contains("://") => {
                let (mut found, rest) = crate::emotes::best_and_rest(emotes(false).collect(), word, true);
                // Nothing to suggest for ordinary words, or once the word is the only match.
                let known = matches!((found.as_slice(), rest.is_empty()), ([SuggestItem::Emote(e)], true) if e.name == word);
                if !tab && (known || found.is_empty() && rest.is_empty()) {
                    return None;
                }
                found.extend(users(word, false));
                if start == 0 {
                    let q = word.to_lowercase();
                    found.extend(COMMANDS.iter().map(|(n, help)| (n.split(' ').next().unwrap_or_default(), *help)).filter(|(n, _)| n.starts_with(&q)).map(|(n, help)| SuggestItem::Command(n.into(), help.into())));
                    let cfg = config::config().read();
                    found.extend(cfg.settings.commands.iter().filter(|c| !c.trigger.is_empty() && c.trigger.to_lowercase().starts_with(&q)).map(|c| SuggestItem::Command(c.trigger.clone().into(), c.text.clone().into())));
                }
                found.extend(rest);
                found
            }
            _ => Vec::new(),
        };
        items.truncate(SUGGEST_MAX);
        (!items.is_empty()).then(|| Suggest { start, end, items: items.into(), sel: 0, asked, active, shown: true, filled: None, scroll: Default::default() })
    }

    /// Tab: put in the marked or first match, then the next one each time, and the one before with Shift+Tab. The suggestions stay up to show where you are. Returns true if the key was used.
    fn complete(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (value, caret) = {
            let input = self.composer.read(cx);
            (input.value().to_string(), input.cursor())
        };
        match &self.suggest {
            // Still where the last completion left it: on to the next.
            Some(s) if s.filled.as_ref() == Some(&value) && s.end == caret => {
                let n = s.items.len();
                let ix = if back { (s.sel + n - 1) % n } else { (s.sel + 1) % n };
                self.fill_suggest(ix, window, cx);
            }
            Some(s) if s.filled.is_none() && s.end == caret => {
                let ix = s.sel;
                self.fill_suggest(ix, window, cx);
            }
            _ => match self.find_suggest(true, cx) {
                Some(s) => {
                    self.suggest = Some(s);
                    self.fill_suggest(0, window, cx);
                }
                // In an empty box Tab moves on to the next control.
                None => return !value.is_empty(),
            },
        }
        true
    }

    /// Put a match in place of the word being typed. The suggestions stay up unless it was the only one.
    fn fill_suggest(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sg) = self.suggest.as_mut() else { return };
        let Some(item) = sg.items.get(ix) else { return };
        let value = self.composer.read(cx).value().to_string();
        let text = match item {
            SuggestItem::Emote(e) => e.name.to_string(),
            SuggestItem::User(name, _, true) => format!("@{name}"),
            SuggestItem::User(name, _, false) => name.to_string(),
            SuggestItem::Emoji(e, _) => e.to_string(),
            SuggestItem::Command(name, _) => name.to_string(),
        };
        let (Some(before), Some(after)) = (value.get(..sg.start), value.get(sg.end..)) else { return };
        let before = format!("{before}{text} ");
        let next = format!("{before}{after}");
        sg.end = before.len();
        sg.sel = ix;
        sg.filled = Some(next.clone());
        sg.active = true;
        sg.shown = sg.items.len() > 1;
        sg.scroll.scroll_to_item(ix);
        let at_end = after.is_empty();
        self.composer.update(cx, |input, cx| {
            if at_end {
                input.set_value(next, window, cx);
            } else {
                // The cursor lands at the end of a new value, which gives its position after the word.
                input.set_value(before, window, cx);
                let caret = input.cursor_position();
                input.set_value(next, window, cx);
                input.set_cursor_position(caret, window, cx);
            }
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// Up and down walk through the messages sent from this box, like Chatterino. What you were typing comes back after the newest one; down from there keeps it in the history and clears the box. Returns true if the key was used.
    fn history_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let current = self.composer.read(cx).value().to_string();
        let Some(next) = (match key {
            "up" => self.history.up(&current),
            "down" => self.history.down(&current),
            _ => None,
        }) else {
            return false;
        };
        if next != current {
            self.history.recalled = true;
            self.composer.update(cx, |input, cx| input.set_value(next, window, cx));
        }
        self.suggest = None;
        cx.notify();
        true
    }

    /// Put in a match and close the suggestions. Tab still goes on from it.
    fn pick_suggest(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.fill_suggest(ix, window, cx);
        if let Some(sg) = self.suggest.as_mut() {
            sg.shown = false;
        }
    }

    /// Arrow keys, Enter and Esc while suggestions are showing. Returns true if the key was used.
    fn suggest_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let at_end = {
            let input = self.composer.read(cx);
            input.cursor() >= input.value().len()
        };
        let Some(sg) = self.suggest.as_mut() else { return false };
        let n = sg.items.len();
        let filled = sg.filled.is_some();
        let to = match key {
            // From a plain word, right steps into the suggestions once the cursor has nowhere to go.
            "right" if !sg.active => {
                if !at_end {
                    return false;
                }
                0
            }
            "right" => (sg.sel + 1) % n,
            "left" if sg.active && sg.sel > 0 => sg.sel - 1,
            // Left from the first one steps back out.
            "left" if sg.active && !sg.asked && !filled => {
                sg.active = false;
                cx.notify();
                return true;
            }
            "down" if sg.active && !filled => (sg.sel + 1) % n,
            "up" if sg.active && !filled => (sg.sel + n - 1) % n,
            "enter" if sg.active && !filled => {
                let ix = sg.sel;
                self.pick_suggest(ix, window, cx);
                return true;
            }
            "enter" => {
                self.suggest = None;
                return false;
            }
            "escape" => {
                self.suggest = None;
                cx.notify();
                return true;
            }
            _ => return false,
        };
        if filled {
            self.fill_suggest(to, window, cx);
        } else {
            sg.sel = to;
            sg.active = true;
            sg.scroll.scroll_to_item(to);
            cx.notify();
        }
        true
    }

    /// The strip of suggestions, or a preview of the draft with its emotes drawn when it has any, shown just above the message box.
    fn render_suggest(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let l = lay();
        let panel = || {
            div()
                .absolute()
                .left_0()
                .bottom(px(38.))
                .occlude()
                .bg(c(p.elevated))
                .border_1()
                .border_color(c(p.border))
                .rounded(px(l.radius))
                .shadow_lg()
                .p(px(4.))
        };
        if let Some(sg) = self.suggest.as_ref().filter(|s| s.shown) {
            let cells = sg.items.iter().enumerate().map(|(i, item)| {
                let cell = div()
                    .id(("suggest", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .h(px(36.))
                    .min_w(px(36.))
                    .px(px(4.))
                    .rounded(px(l.radius - 3.))
                    .cursor_pointer()
                    // Marked when Enter picks it, fainter when only Tab would.
                    .when(i == sg.sel, |d| d.bg(c(if sg.active { p.accent_soft } else { p.hover })))
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(cx.listener(move |this, _, window, cx| this.pick_suggest(i, window, cx)));
                match item {
                    SuggestItem::Emote(e) => {
                        let scale = (28. / e.height.max(1.)).min(84. / e.width.max(1.));
                        cell.child(crate::images::lazy_image(e.url.clone(), (e.width * scale).max(8.), e.height * scale))
                    }
                    SuggestItem::Emoji(e, _) => cell.text_size(px(22.)).child(*e),
                    SuggestItem::Command(name, _) => cell.font_weight(FontWeight::SEMIBOLD).text_color(c(p.text)).whitespace_nowrap().child(name.clone()),
                    SuggestItem::User(name, color, _) => cell.font_weight(FontWeight::SEMIBOLD).text_color(gpui_kit::Hsla::from(*color)).whitespace_nowrap().child(name.clone()),
                }
            });
            let (name, note): (SharedString, SharedString) = match sg.items.get(sg.sel)? {
                SuggestItem::Emote(e) => (e.name.clone(), e.provider.label().into()),
                SuggestItem::Emoji(_, code) => (format!(":{code}:").into(), "Emoji".into()),
                SuggestItem::Command(name, help) => (name.clone(), help.clone()),
                SuggestItem::User(name, ..) => (name.clone(), "".into()),
            };
            return Some(
                panel()
                    .w_full()
                    .max_w(px(520.))
                    .flex()
                    .flex_col()
                    .child(div().id("suggest-strip").flex().gap(px(2.)).overflow_x_scroll().track_scroll(&sg.scroll).children(cells))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px(px(6.))
                            .pt(px(3.))
                            .child(div().min_w_0().truncate().text_size(px(12.)).text_color(c(p.text)).child(name))
                            .child(div().min_w_0().truncate().text_size(px(11.)).text_color(c(p.faint)).child(note)),
                    )
                    .into_any_element(),
            );
        }
        // Emotes in the draft can't be drawn inside the text box itself, so show how the message will look.
        let room = self.room.as_ref()?.read(cx);
        let value = self.composer.read(cx).value().to_string();
        let mut any = false;
        let mut line = div().flex().flex_wrap().items_center().gap_x(px(4.)).gap_y(px(2.));
        for word in value.split_whitespace() {
            match crate::emotes::typed_emote(&room.channels, word) {
                Some(e) => {
                    any = true;
                    let scale = 24. / e.height.max(1.);
                    line = line.child(crate::images::remote_image(e.url.clone(), (e.width * scale).max(8.), 24., 0.));
                }
                None => line = line.child(div().text_color(c(p.text)).child(word.to_string())),
            }
        }
        any.then(|| panel().max_w(px(420.)).px(px(8.)).py(px(4.)).child(line).into_any_element())
    }

    // -----------------------------------------------------------------------

    fn render_header(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> AnyElement {
        let l = lay();
        let p = pal();
        let compact = self.compact;
        let room = room_entity.read(cx);

        // One glyph per platform, with a connection dot; click opens the stream.
        let mut glyphs = div().flex().flex_none().items_center().gap(px(2.));
        // Live channels: platform, name, viewers (None when the platform doesn't say).
        let mut split: Vec<(Platform, String, Option<u64>)> = Vec::new();
        // The first live channel's preview, and when the earliest one went live.
        let mut thumb: Option<String> = None;
        let mut started: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut total: u64 = 0;
        // One row per channel for the header's card, plus a line for any that isn't connected.
        let mut chan_rows: Vec<TipRow> = Vec::new();
        // Slow mode and so on, shown to everyone.
        let mut modes: Vec<(Mode, String)> = Vec::new();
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
                split.push((info.platform, info.display_name.clone(), lv.viewers));
            }
            if thumb.is_none() {
                thumb = info.thumbnail_url();
            }
            if let Some(t) = info.live.as_ref().and_then(|l| l.started_at) {
                started = Some(started.map_or(t, |s: chrono::DateTime<chrono::Utc>| s.min(t)));
            }
            let row = TipRow::new(Some(TipIcon::Platform(info.platform)), info.display_name.clone()).paint(crate::emotes::owner_paint(&ch.key));
            chan_rows.push(match &info.live {
                Some(lv) if lv.viewers.is_none() && lv.uptime().is_none() => row.value("Live"),
                Some(lv) => row.stats(lv.viewers, lv.uptime()),
                None => row.value("Offline").muted(),
            });
            if !matches!(status, ConnStatus::Connected) {
                chan_rows.push(TipRow::new(Some(TipIcon::Dot(dot)), status_text).muted());
            }
            for (mode, text) in ch.modes.read().on() {
                chan_rows.push(TipRow::new(Some(TipIcon::Icon(mode.icon(), p.muted)), text.clone()));
                if !modes.iter().any(|(m, _)| *m == mode) {
                    modes.push((mode, text));
                }
            }
            let url = info.url();
            glyphs = glyphs.child(
                div()
                    .id(("chan-glyph", ci))
                    .relative()
                    .p(px(3.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .hover(|s| s.bg(c(p.hover)))
                    .on_click(move |_, _, _| {
                        crate::rt::open_url(&url);
                    })
                    .on_mouse_down(
                        gpui_kit::MouseButton::Right,
                        cx.listener(move |this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.header_menu = Some((HeaderMenu::Channel(ci), ev.position));
                            cx.notify();
                        }),
                    )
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
        let paint = room.paint();

        // Everything about the chat in one card, shown wherever the header is hovered.
        let card = {
            let mut tip = RichTip::titled(None, name.clone()).paint(paint.clone()).total(total).image(if live { thumb.clone() } else { None });
            if let Some(t) = &title {
                tip = tip.row(TipRow::new(Some(TipIcon::Icon("type", p.muted)), t.clone()));
            }
            if let Some(cat) = &category {
                tip = tip.row(TipRow::new(Some(TipIcon::Icon("gamepad-2", p.muted)), cat.clone()));
            }
            if !live && title.is_some() {
                tip = tip.row(TipRow::new(Some(TipIcon::Icon("clock", p.faint)), "Last stream").muted());
            }
            for r in chan_rows {
                tip = tip.row(r);
            }
            tip
        };

        let live_badge = live.then(|| {
            // The red box holds only LIVE; the viewer count sits beside it.
            div()
                .id("live-badge")
                .flex()
                .flex_none()
                .items_center()
                .h(px(20.))
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(18.))
                        .px(px(5.))
                        .rounded(px(4.))
                        .bg(c(p.live))
                        .text_color(c(0xFFFFFFFF))
                        .text_size(px(10.5))
                        .line_height(px(18.))
                        .font_weight(FontWeight::BOLD)
                        .child("LIVE"),
                )
                .when(total > 0, |d| {
                    d.child(
                        div()
                            .id("viewers")
                            .flex()
                            .items_center()
                            .h(px(18.))
                            .gap(px(4.))
                            .cursor_pointer()
                            .hover(|s| s.opacity(0.75))
                            .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, window, cx| this.open_chatters(ev.position(), window, cx)))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(p.live_text))
                            .child(icon("users", 13., p.live_text))
                            .child(compact_number(total)),
                    )
                })
        });

        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(px(l.header_height))
            .px_3()
            .when(self.gutter_top > 0., |d| d.pl(px(self.gutter_top + 6.)))
            .border_b_1()
            .border_color(c(p.border_soft))
            .when(self.multi && self.focused, |d| d.border_b_2().border_color(c(p.accent)))
            .bg(c(p.bg))
            .id("pane-header")
            .on_mouse_down(
                gpui_kit::MouseButton::Right,
                cx.listener(|this, ev: &gpui_kit::MouseDownEvent, _, cx| {
                    this.header_menu = Some((HeaderMenu::Chat, ev.position));
                    cx.notify();
                }),
            )
            .child({
                let info = div()
                    .id("header-info")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .items_center()
                    .gap_2()
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Rich(card.clone()), cx));
                info.child(
                div()
                    .id("pane-title")
                    .cursor_grab()
                    .when_some(self.room_ix, |d, ix| {
                        let drag = DraggedRoom { ix, name: name.clone(), avatar: room.primary().and_then(|c| c.info().avatar_url) };
                        d.on_drag(drag, |d, _, _, cx| cx.new(|_| d.clone()))
                    })
                    .flex_none()
                    .max_w(px(if compact { 120. } else { 200. }))
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .text_size(px(l.ui_font_size + 0.5))
                    .text_color(c(p.text))
                    .child(crate::ui::message::streamer_name(name, p.text, paint)),
            )
            .children(live_badge)
            .child(glyphs)
            .when(!modes.is_empty(), |d| d.child(div().flex().flex_none().items_center().gap_1().children(modes.iter().map(|(m, _)| icon(m.icon(), 13., p.muted)))))
            .child(
                div()
                    .id("stream-title")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(l.ui_font_size - 1.5))
                    .text_color(c(if live { p.text_dim } else { p.faint }))
                    .when_some(title.clone(), |d, t| d.child(t)),
            )
            })
            .when(!room.moderated().is_empty(), |d| {
                d.child(
                    icon_button("mod-panel-open", "shield", 14.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Moderate".into()), cx))
                        .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, window, cx| this.open_mod_panel("", ev.position(), window, cx))),
                )
            })
            .when(self.pinned || (self.closable && !compact), |d| {
                let on = self.pinned;
                d.child(
                    icon_button("pin-pane", "pin", 14.)
                        .when(on, |d| d.bg(c(p.accent_soft)))
                        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if on { "Unpin this split".into() } else { "Pin: other chats open elsewhere".into() }), cx))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Pin))),
                )
            })
            .when(self.closable, |d| {
                d.child(
                    icon_button("close-pane", "x", 14.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Close this split".into()), cx))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(PaneEvent::Close))),
                )
            })
            .into_any_element()
    }

    /// Right-click menu of the header: links for one channel, or chat actions.
    fn render_header_menu(&self, room_entity: &Entity<Room>, at: gpui_kit::Point<gpui_kit::Pixels>, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (target, _) = self.header_menu?;
        let p = pal();
        let l = lay();
        let room = room_entity.read(cx);
        let row = |id: String, icon_name: &'static str, label: String| {
            div()
                .id(SharedString::from(id))
                .flex()
                .items_center()
                .gap_2()
                .h(px(26.))
                .px(px(8.))
                .rounded(px(l.radius - 3.))
                .cursor_pointer()
                .text_size(px(l.ui_font_size - 0.5))
                .hover(|s| s.bg(c(p.hover)))
                .child(icon(icon_name, 13., p.muted))
                .child(label)
        };
        let close = |this: &mut Self, cx: &mut Context<Self>| {
            this.header_menu = None;
            cx.notify();
        };
        let mut body = div().flex().flex_col().p(px(4.)).min_w(px(210.));
        match target {
            HeaderMenu::Channel(ci) => {
                let info = room.channels.get(ci)?.info();
                let login = info.login.trim_start_matches('@').to_string();
                let links: Vec<(&'static str, &'static str, String)> = match info.platform {
                    Platform::Twitch => vec![
                        ("external-link", "Open stream in browser", format!("https://www.twitch.tv/{login}")),
                        ("monitor-play", "Open player in browser", format!("https://player.twitch.tv/?channel={login}&parent=twitch.tv")),
                        ("message-square", "Open popout chat", format!("https://www.twitch.tv/popout/{login}/chat")),
                        ("shield", "Open mod view in browser", format!("https://www.twitch.tv/moderator/{login}")),
                    ],
                    Platform::Kick => vec![
                        ("external-link", "Open stream in browser", format!("https://kick.com/{login}")),
                        ("monitor-play", "Open player in browser", format!("https://player.kick.com/{login}")),
                        ("message-square", "Open popout chat", format!("https://kick.com/popout/{login}/chat")),
                    ],
                    Platform::YouTube => vec![
                        ("external-link", "Open channel in browser", info.url()),
                        ("monitor-play", "Open live stream in browser", format!("https://www.youtube.com/channel/{}/live", info.id)),
                    ],
                    Platform::TikTok => vec![
                        ("external-link", "Open live stream in browser", info.url()),
                        ("user-round", "Open profile in browser", format!("https://www.tiktok.com/@{login}")),
                    ],
                };
                body = body.child(div().flex().items_center().gap_1p5().px(px(8.)).py(px(5.)).child(platform_glyph(info.platform, 13.)).child(div().font_weight(FontWeight::BOLD).text_size(px(l.ui_font_size)).child(info.display_name.clone())));
                for (i, (ic, label, url)) in links.into_iter().enumerate() {
                    body = body.child(row(format!("hm-{i}"), ic, label.into()).on_click(cx.listener(move |this, _, _, cx| {
                        crate::rt::open_url(&url);
                        close(this, cx);
                    })));
                }
                let url = info.url();
                body = body.child(row("hm-copy".into(), "link", "Copy channel link".into()).on_click(cx.listener(move |this, _, _, cx| {
                    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(url.clone()));
                    close(this, cx);
                })));
            }
            HeaderMenu::Translation => body = body.child(self.render_translation_menu(room_entity, cx)),
            HeaderMenu::Chat => {
                let weak = room_entity.downgrade();
                let weak2 = weak.clone();
                body = body
                    .child(row("hm-chatters".into(), "users", "Chatters".into()).on_click(cx.listener(move |this, _, _, cx| {
                        let at = this.header_menu.map(|(_, at)| at).unwrap_or_default();
                        close(this, cx);
                        // Opened from the chat's window, not the menu's.
                        this.want_chatters = Some(at);
                    })))
                    .child(row("hm-translation".into(), "languages", "Translation".into()).on_click(cx.listener(|this, _, _, cx| {
                        if let Some((menu, _)) = &mut this.header_menu {
                            *menu = HeaderMenu::Translation;
                        }
                        cx.notify();
                    })))
                    .child(row("hm-reconnect".into(), "refresh-cw", "Reconnect".into()).on_click(cx.listener(move |this, _, _, cx| {
                        let _ = weak.update(cx, |r, cx| r.reconnect(cx));
                        close(this, cx);
                    })))
                    .child(row("hm-emotes".into(), "face-slightly-smiling", "Reload channel emotes".into()).on_click(cx.listener(move |this, _, _, cx| {
                        let _ = weak2.update(cx, |r, _| r.reload_emotes());
                        close(this, cx);
                    })))
                    .child(row("hm-clear".into(), "eraser", "Clear messages here".into()).on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(room) = this.room.clone() {
                            room.update(cx, |r, cx| r.clear_local(cx));
                        }
                        close(this, cx);
                    })));
                if self.closable || self.pinned {
                    let (name, label) = if self.pinned { ("pin-off", "Unpin split") } else { ("pin", "Pin split") };
                    body = body.child(row("hm-pin".into(), name, label.into()).on_click(cx.listener(move |this, _, _, cx| {
                        close(this, cx);
                        cx.emit(PaneEvent::Pin);
                    })));
                }
                if self.closable {
                    body = body.child(div().my_1().h(px(1.)).bg(c(p.border_soft))).child(row("hm-close".into(), "x", "Close split".into()).on_click(cx.listener(move |this, _, _, cx| {
                        close(this, cx);
                        cx.emit(PaneEvent::Close);
                    })));
                }
            }
        }
        let panel = div()
            .id("header-menu")
            .occlude()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(l.radius))
            .shadow_lg()
            .text_color(c(p.text))
            .child(body);
        Some(anchored().position(at).snap_to_window_with_margin(px(8.)).child(panel).into_any_element())
    }

    /// Translating this whole chat: what others write, and what you write.
    fn render_translation_menu(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> gpui_kit::Div {
        let p = pal();
        let size = lay().ui_font_size - 0.5;
        let current = room_entity.read(cx).translation.clone();
        let change = |id: gpui_kit::Stateful<gpui_kit::Div>, to: config::ChatTranslation, cx: &mut Context<Self>| {
            let room = room_entity.downgrade();
            id.on_click(cx.listener(move |_, _, _, cx| {
                let _ = room.update(cx, |r, cx| r.set_translation(to.clone(), cx));
                cx.notify();
            }))
        };
        let read = div()
            .id("tr-read")
            .flex()
            .items_center()
            .gap_2()
            .h(px(28.))
            .px(px(8.))
            .rounded(px(lay().radius - 3.))
            .cursor_pointer()
            .text_size(px(size))
            .hover(|s| s.bg(c(p.hover)))
            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Sends every message here to Microsoft".into()), cx))
            .child(icon("languages", 13., p.muted))
            .child(div().flex_1().child("Translate messages"))
            .child(crate::ui::add_channel::tick_box(current.read));
        let langs = std::iter::once((None, "Off")).chain(crate::translate::LANGUAGES.iter().map(|(code, name)| (Some(code.to_string()), *name)));
        let pills: Vec<AnyElement> = langs
            .enumerate()
            .map(|(i, (code, name))| {
                let on = code == current.write;
                change(widgets::pill(("tr-write", i), name, on), config::ChatTranslation { write: code, ..current.clone() }, cx).into_any_element()
            })
            .collect();
        div()
            .w(px(270.))
            .child(change(read, config::ChatTranslation { read: !current.read, ..current.clone() }, cx))
            .child(div().my_1().h(px(1.)).bg(c(p.border_soft)))
            .child(div().px(px(8.)).pt(px(4.)).flex().items_center().gap_2().text_size(px(size)).child(icon("pencil", 13., p.muted)).child("Send mine in"))
            .child(div().flex().flex_wrap().gap(px(5.)).p(px(8.)).children(pills))
    }

    /// Open (or focus) the search bar of this chat.
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.room.is_none() {
            return;
        }
        if self.search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Search this chat · from:name has:link has:emote is:mention is:reply"));
            let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if let Some(s) = &mut this.search {
                        s.seen = usize::MAX;
                    }
                    cx.notify();
                }
                InputEvent::PressEnter { .. } => {
                    // Enter jumps to the newest match.
                    if let Some(m) = this.search.as_ref().and_then(|s| s.results.last().cloned()) {
                        this.jump_to(m, window, cx);
                    }
                }
                _ => {}
            });
            self.search = Some(ChatSearch { input, results: Rc::new(Vec::new()), list: ListState::new(0, ListAlignment::Bottom, px(400.)), seen: usize::MAX, scroll: gpui_kit::ScrollHandle::new(), thread: None, _sub: sub });
        }
        if self.search.as_ref().is_some_and(|s| s.thread.is_some()) {
            self.drop_reply(cx);
        }
        if let Some(s) = &mut self.search {
            if s.thread.take().is_some() {
                s.seen = usize::MAX;
            }
        }
        if let Some(s) = &self.search {
            s.input.update(cx, |i, cx| gpui_kit::Focusable::focus_handle(i, cx).focus(window, cx));
        }
        cx.notify();
    }

    /// Developer hook: open the search with `q` typed in.
    pub fn dev_search(&mut self, q: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_search(window, cx);
        if let Some(s) = &self.search {
            s.input.update(cx, |i, cx| i.set_value(q.to_string(), window, cx));
            self.search.as_mut().unwrap().seen = usize::MAX;
        }
        cx.notify();
    }

    fn drop_reply(&mut self, cx: &mut Context<Self>) {
        if let Some(room) = &self.room {
            room.update(cx, |r, cx| {
                r.reply_to = None;
                cx.notify();
            });
        }
    }

    /// Close the conversation, if one is open, and stop answering it.
    fn leave_thread(&mut self, cx: &mut Context<Self>) {
        if self.search.as_ref().is_some_and(|s| s.thread.is_some()) {
            self.drop_reply(cx);
            self.search = None;
        }
    }

    /// Show the conversation `msg` is part of over the end of the chat, and answer it with what's typed.
    fn open_thread(&mut self, msg: std::sync::Arc<crate::model::ChatMessage>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.room.clone() else { return };
        let (root, all) = room.read(cx).thread(&msg);
        let with = msg.reply.as_ref().map(|r| r.author.to_string()).or_else(|| msg.author.as_ref().map(|a| a.display_name.to_string())).unwrap_or_default();
        // Our own message has no real id until the platform confirms it: answer the one before.
        let real = |m: &crate::model::ChatMessage| crate::ui::room::can_reply(m, m.channel.platform);
        let target = if real(&msg) { msg.clone() } else { all.iter().rev().find(|m| real(m)).cloned().unwrap_or_else(|| msg.clone()) };
        self.open_search(window, cx);
        room.update(cx, |r, cx| r.start_reply(target, cx));
        if let Some(s) = &mut self.search {
            s.thread = Some((root, format!("Conversation with @{with}").into()));
            s.results = Rc::new(Vec::new());
            s.scroll = gpui_kit::ScrollHandle::new();
            s.seen = usize::MAX;
        }
        self.focus_composer(window, cx);
        cx.notify();
    }

    pub fn close_search(&mut self, cx: &mut Context<Self>) {
        self.leave_thread(cx);
        self.search = None;
        cx.notify();
    }

    /// Close the search and show `msg` in the chat, highlighted.
    fn jump_to(&mut self, msg: std::sync::Arc<crate::model::ChatMessage>, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_thread(cx);
        self.search = None;
        if let Some(room) = &self.room {
            room.update(cx, |r, cx| {
                r.reveal(&msg.id, msg.received_at, cx);
            });
        }
        self.focus_composer(window, cx);
        cx.notify();
    }

    /// Re-run the search when the query or the chat changed.
    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        let (Some(s), Some(room)) = (&mut self.search, &self.room) else { return };
        let room = room.read(cx);
        let stamp = room.messages.len() ^ room.messages.back().map(|m| m.received_at.timestamp_millis() as usize).unwrap_or(0);
        if stamp == s.seen {
            return;
        }
        s.seen = stamp;
        let results = match &s.thread {
            Some((root, _)) => room.thread_by_root(root),
            None => room.search(&s.input.read(cx).value()),
        };
        let follow = s.list.logical_scroll_top().item_ix + 30 >= s.results.len();
        // Keep up with new messages, unless you've scrolled up.
        if s.thread.is_some() && results.len() != s.results.len() && (s.results.is_empty() || s.scroll.max_offset().y + s.scroll.offset().y < px(30.)) {
            s.scroll.scroll_to_bottom();
        }
        s.results = Rc::new(results);
        s.list.reset(s.results.len());
        if follow {
            s.list.scroll_to(gpui_kit::ListOffset { item_ix: s.results.len(), offset_in_item: px(0.) });
        }
    }

    /// The open conversation, above the message box and only as tall as it needs.
    fn render_thread(&mut self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.refresh_search(cx);
        let s = self.search.as_ref()?;
        let title = s.thread.as_ref()?.1.clone();
        let p = pal();
        let n = s.results.len();
        let bar = div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(c(p.border_soft))
                .bg(c(p.panel))
                .child(icon("messages-square", 14., p.muted))
                .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().flex_none().text_size(px(11.5)).text_color(c(p.muted)).child(if n == 1 { "1 message".to_string() } else { format!("{n} messages") }))
                .child(icon_button("thread-close", "x", 14.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Back (Esc)".into()), cx)).on_click(cx.listener(|this, _, window, cx| {
                    this.close_search(cx);
                    this.focus_composer(window, cx);
                })));
        let rows: Vec<AnyElement> = (0..n).map(|ix| self.render_hit(s, room_entity, ix, cx)).collect();
        Some(
            div()
                .id("thread")
                .flex_none()
                .w_full()
                .max_h(gpui_kit::relative(0.5))
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(c(p.bg))
                .border_t_1()
                .border_color(c(p.border))
                .child(bar)
                .child(
                    div()
                        .id("thread-messages")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&s.scroll)
                        .py_1()
                        .when(n == 0, |d| d.p_3().text_size(px(13.)).text_color(c(p.muted)).child("No longer loaded."))
                        .children(rows),
                )
                .into_any_element(),
        )
    }

    /// A found message. Clicking it shows it in the chat.
    fn render_hit(&self, s: &ChatSearch, room_entity: &Entity<Room>, ix: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(msg) = s.results.get(ix).cloned() else { return div().into_any_element() };
        let ctx = RowCtx {
            room: room_entity.downgrade(),
            settings: config::config().read().settings.clone(),
            multi_platform: room_entity.read(cx).platforms().len() > 1,
            layout: lay(),
            chat_font: th().fonts.chat.clone().into(),
            on_menu: None,
            flash: None,
            tint_mentions: true,
            select: None,
            on_reply: None,
        };
        let m2 = msg.clone();
        div()
            .id(("search-hit", ix))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, window, cx| this.jump_to(m2.clone(), window, cx)))
            .child(render_dated(&msg, s.results[..ix].iter().rev(), ix, &ctx, |_| {}))
            .into_any_element()
    }

    fn render_search(&mut self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> Option<(AnyElement, Option<AnyElement>)> {
        self.refresh_search(cx);
        let s = self.search.as_ref().filter(|s| s.thread.is_none())?;
        let p = pal();
        let query_empty = s.input.read(cx).value().trim().is_empty();
        let n = s.results.len();
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_2()
            .py_1p5()
            .border_b_1()
            .border_color(c(p.border_soft))
            .bg(c(p.panel))
            .child(icon("search", 14., p.muted))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .capture_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                        if ev.keystroke.key == "escape" {
                            cx.stop_propagation();
                            this.close_search(cx);
                            this.focus_composer(window, cx);
                        }
                    }))
                    .child(Input::new(&s.input)),
            )
            .child(div().flex_none().text_size(px(11.5)).text_color(c(p.muted)).child(if query_empty { String::new() } else if n == 1 { "1 match".into() } else { format!("{n} matches") }))
            .child(icon_button("search-close", "x", 14.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Close (Esc)".into()), cx)).on_click(cx.listener(|this, _, window, cx| {
                this.close_search(cx);
                this.focus_composer(window, cx);
            })));
        if query_empty {
            return Some((bar.into_any_element(), None));
        }
        let (me, room) = (cx.entity().downgrade(), room_entity.clone());
        let body = if n == 0 {
            div().flex_1().flex().items_center().justify_center().text_color(c(p.muted)).text_size(px(13.)).child("No matches in the loaded messages.").into_any_element()
        } else {
            list(s.list.clone(), move |ix, _, cx| {
                me.update(cx, |this, cx| this.search.as_ref().map(|s| this.render_hit(s, &room, ix, cx))).ok().flatten().unwrap_or_else(|| div().into_any_element())
            })
            .size_full()
            .into_any_element()
        };
        let panel = div().id("search-results").flex_1().min_h_0().flex().flex_col().bg(c(p.bg)).child(body);
        Some((bar.into_any_element(), Some(panel.into_any_element())))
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
        // Where messages about you are, marked on the scrollbar.
        let last = room.messages.len().saturating_sub(1).max(1) as f32;
        let marks: Vec<f32> = room.messages.iter().enumerate().filter(|(_, m)| m.mentions_me && !crate::highlights::is_quiet(m)).map(|(i, _)| i as f32 / last).collect();
        let chat_font: SharedString = th().fonts.chat.clone().into();
        let menu_room = room_entity.downgrade();
        let on_menu: crate::ui::message::MenuHandler = std::rc::Rc::new(move |m, at, window, cx| crate::ui::msg_menu::open(m, at, menu_room.clone(), None, window, cx));

        let select_room = room_entity.downgrade();
        let select = SelectList::new(
            format!("chat-{}-{}", cx.entity_id(), room_entity.entity_id()),
            room.messages.iter(),
            Rc::new(move |a, b, cx| select_room.upgrade().and_then(|r| select::between(r.read(cx).messages.iter(), a, b))),
        );
        let pane = cx.entity().downgrade();
        let row: Rc<dyn Fn(usize, &mut gpui_kit::App) -> AnyElement> = Rc::new(move |ix, cx| {
            let ctx = RowCtx {
                room: weak.clone(),
                settings: config::config().read().settings.clone(),
                multi_platform: multi,
                layout: lay(),
                chat_font: chat_font.clone(),
                on_menu: Some(on_menu.clone()),
                flash: room_for_list.read(cx).flash.as_ref().map(|(m, _)| m.clone()),
                tint_mentions: true,
                select: room_for_list.read(cx).messages.get(ix).map(|m| select.row(m, ix)),
                on_reply: None,
            };
            let messages = &room_for_list.read(cx).messages;
            let pane = pane.clone();
            match messages.get(ix) {
                Some(msg) => render_dated(msg, messages.range(..ix).rev(), ix, &ctx, move |cx| {
                    let _ = pane.update(cx, |p, cx| p.selecting(cx));
                }),
                None => div().into_any_element(),
            }
        });
        let chat_list = {
            let row = row.clone();
            list(state.clone(), move |ix, _, cx| row(ix, cx)).size_full()
        };
        // A new message would jump the chat up by its height. The list is made that much taller instead, past the bottom edge, and shrinks back.
        let glide = self.glide.clone();
        let (count, total) = (room.messages.len(), room.pushed);
        let fresh = glide.get().fresh(total, count);
        let smooth = config::config().read().settings.smooth_chat && following && room.is_active;
        glide.set(Glide { seen: Some(total), ..if smooth { glide.get() } else { Glide::default() } });
        let chat_list = if smooth && (fresh > 0 || glide.get().offset() > 0.) {
            gpui_kit::canvas(
                move |bounds, window, cx| {
                    if fresh > 0 {
                        let space = gpui_kit::size(gpui_kit::AvailableSpace::Definite(bounds.size.width), gpui_kit::AvailableSpace::MinContent);
                        let added: f32 = (count - fresh..count).map(|ix| f32::from(row(ix, cx).layout_as_root(space, window, cx).height)).sum();
                        glide.set(glide.get().push(added, f32::from(bounds.size.height)));
                    }
                    let extra = px(glide.get().offset());
                    let mut el = chat_list.into_any_element();
                    let size = gpui_kit::size(bounds.size.width, bounds.size.height + extra);
                    el.prepaint_as_root(bounds.origin, size.map(gpui_kit::AvailableSpace::Definite), window, cx);
                    window.request_animation_frame();
                    el
                },
                |_, mut el, window, cx| el.paint(window, cx),
            )
            .size_full()
            .into_any_element()
        } else {
            chat_list.into_any_element()
        };

        let mut container = div()
            .id("chat-area")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(c(p.bg))
            .on_mouse_up(gpui_kit::MouseButton::Left, cx.listener(|this, _, _, cx| this.release_chat(cx)))
            .on_mouse_up_out(gpui_kit::MouseButton::Left, cx.listener(|this, _, _, cx| this.release_chat(cx)))
            // Scrolling away while selecting stays there.
            .on_scroll(cx.listener(|this, _, _, _| this.held = false))
            .child(chat_list);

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

        if !following && !empty && !self.held {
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
                        .child("Latest"),
                ),
            );
        }

        container = container.child(crate::ui::scrollbar::marked_scrollbar(format!("chat-{}", cx.entity_id()), &state, marks));
        container.into_any_element()
    }

    fn render_composer(&self, room_entity: &Entity<Room>, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let compact = self.compact;
        let room = room_entity.read(cx);
        let platforms = room.send_platforms();
        let send = room.send_platform;
        let account = send.and_then(config::account);
        let reply = room.reply_to.clone();
        let room_weak = room_entity.downgrade();
        let room_weak2 = room_entity.downgrade();

        let can_cycle = platforms.len() > 1;
        let signed_in = account.is_some();

        // Platform switcher, only for merged chats. Shown even when you aren't signed in on the chosen platform, so you can switch back to one you are.
        let selector = can_cycle.then(|| {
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
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Switch platform".into()), cx))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let Some(room) = room_weak.upgrade() else { return };
                    let (platforms, current) = {
                        let r = room.read(cx);
                        (r.send_platforms(), r.send_platform)
                    };
                    let i = current.and_then(|c| platforms.iter().position(|p| *p == c)).unwrap_or(0);
                    let next = platforms[(i + 1) % platforms.len()];
                    room.update(cx, |r, cx| r.set_send_platform(next, cx));
                }))
                .when_some(send, |d, pl| d.child(platform_glyph(pl, 15.)))
                .child(icon("chevrons-up-down", 11., p.muted))
        });

        // What you write goes out in another language: always in sight, and a click away from turning off.
        let write_in = room.translation.write.clone().map(|code| {
            let name = crate::translate::name_of(&code).unwrap_or_default();
            let short = code.split('-').next().unwrap_or_default().to_uppercase();
            div()
                .id("write-in")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .h(px(30.))
                .px(px(7.))
                .rounded(px(l.radius))
                .bg(c(p.accent_soft))
                .border_1()
                .border_color(c(p.accent))
                .cursor_pointer()
                .text_size(px(11.5))
                .font_weight(FontWeight::SEMIBOLD)
                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("Sends in {name}").into()), cx))
                .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, _, cx| {
                    this.header_menu = Some((HeaderMenu::Translation, ev.position()));
                    cx.notify();
                }))
                .child(icon("languages", 13., p.accent))
                .child(short)
        });

        let mut col = div().flex().flex_none().flex_col().gap_1p5().px_2().pl(px(8. + self.gutter)).pr(px(8. + self.gutter_right)).py_2().bg(c(p.bg)).border_t_1().border_color(c(p.border_soft));
        // An open thread already shows what's being answered.
        let in_thread = |r: &crate::model::ChatMessage| self.search.as_ref().is_some_and(|s| s.thread.is_some() && s.results.iter().any(|m| m.id == r.id));
        if let Some(r) = reply.filter(|r| !in_thread(r) || send.is_some_and(|pl| !crate::ui::room::can_reply(r, pl))) {
            let who = r.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default();
            let as_mention = send.is_some_and(|pl| !crate::ui::room::can_reply(&r, pl));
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
                    .when(as_mention, |d| {
                        d.child(
                            div()
                                .id("xplat")
                                .flex_none()
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Sent as an @mention".into()), cx))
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
        if platforms.is_empty() {
            // Only read-only platforms (TikTok) here: no message box at all.
            return col
                .child(
                    div()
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
                        .child(icon("eye", 13., p.faint))
                        .child(div().flex_1().truncate().text_size(px(12.5)).text_color(c(p.faint)).child("TikTok chat is read-only")),
                )
                .into_any_element();
        }
        if !signed_in {
            // Greyed-out box: clicking it opens the sign-in menu, like the profile button.
            let label: SharedString = match send {
                Some(pl) => format!("Sign in to {} to chat", pl.label()).into(),
                None => "Sign in to chat".into(),
            };
            return col
                .child(
                    div().flex().items_center().gap_1p5().children(selector).child(
                    div()
                        .id("signin-to-chat")
                        .flex_1()
                        .min_w_0()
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
                    ),
                )
                .into_any_element();
        }
        // Only while writing on Twitch.
        let points = points_panel::channel_of(room).filter(|_| send == Some(Platform::Twitch)).map(|ch| {
            let balance = crate::points::balance(&ch.key.id).filter(|_| crate::points::connected());
            let tip = match balance {
                Some(n) => format!("{} channel points", crate::ui::compact_number(n)),
                None => "Channel points".into(),
            };
            div()
                .id("points-btn")
                .h_full()
                .flex()
                .items_center()
                .gap_1()
                .cursor_pointer()
                .opacity(if self.points.is_some() { 1. } else { 0.7 })
                .hover(|s| s.opacity(1.))
                .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                .on_mouse_down(
                    gpui_kit::MouseButton::Left,
                    cx.listener(|this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_points(ev.position, window, cx);
                    }),
                )
                .when_some(balance.filter(|_| !compact), |d, n| d.child(div().text_size(px(11.5)).text_color(c(p.muted)).child(crate::ui::compact_number(n))))
                .child(icon("coins", 15., p.muted))
        });
        let points_room = match &points {
            Some(_) if !compact && points_panel::channel_of(room).is_some_and(|ch| crate::points::balance(&ch.key.id).is_some()) => 62.,
            Some(_) => 22.,
            None => 0.,
        };
        if !self.uploads.read(cx).is_empty() {
            col = col.child(self.uploads.clone());
        }
        col.child(
            div()
                .flex()
                .items_center()
                .gap_1p5()
                .children(selector)
                .children(write_in)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        // Esc: drop the completion, conversation or reply first, then leave the message box.
                        .capture_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                            if ev.keystroke.key != "escape" || ev.keystroke.modifiers.modified() {
                                return;
                            }
                            cx.stop_propagation();
                            if this.list_shown() {
                                this.suggest = None;
                            } else if this.search.as_ref().is_some_and(|s| s.thread.is_some()) {
                                this.close_search(cx);
                            } else if let Some(room) = this.room.clone().filter(|r| r.read(cx).reply_to.is_some()) {
                                room.update(cx, |r, cx| {
                                    r.reply_to = None;
                                    cx.notify();
                                });
                            } else {
                                window.blur(cx);
                            }
                            cx.notify();
                        }))
                        .relative()
                        .children(self.render_suggest(cx))
                        // Room on the right for the emote button laid over the box.
                        .child(Input::new(&self.composer).suffix(div().w(px(18. + points_room))).on_paste({
                            let uploads = self.uploads.clone();
                            move |item, _, cx| uploads::take(&uploads, item, cx)
                        }))
                        .child(
                            div()
                                .absolute()
                                .right(px(8.))
                                .top_0()
                                .bottom_0()
                                .flex()
                                .items_center()
                                .gap_2()
                                .children(points)
                                .child(
                                    div()
                                        .id("emote-picker-btn")
                                        .h_full()
                                        .flex()
                                        .items_center()
                                        .cursor_pointer()
                                        .opacity(if self.picker.is_some() { 1. } else { 0.7 })
                                        .hover(|s| s.opacity(1.))
                                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Emotes (Ctrl+E)".into()), cx))
                                        .on_mouse_down(
                                            gpui_kit::MouseButton::Left,
                                            cx.listener(|this, ev: &gpui_kit::MouseDownEvent, window, cx| {
                                                cx.stop_propagation();
                                                this.toggle_picker(ev.position, window, cx);
                                            }),
                                        )
                                        .child(icon("face-slightly-smiling", 16., p.muted)),
                                ),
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
        let choices = self.filtered_choices(cx);
        if choices.is_empty() {
            list_el = list_el.child(div().py_2().text_center().text_size(px(12.5)).text_color(c(p.faint)).child("No chats match"));
        }
        for (ix, name, live, platforms) in choices {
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
            .when(self.choices.len() > 1, |d| d.child(div().w_full().max_w(px(280.)).child(Input::new(&self.pick_search).prefix(icon("search", 14., p.faint)))))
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
        if let Some(at) = self.want_chatters.take() {
            self.open_chatters(at, window, cx);
        }
        self.sync_popup(window, cx);
        // "Send message as <name>…", like Chatterino.
        let placeholder: SharedString = self
            .room
            .as_ref()
            .and_then(|r| r.read(cx).send_platform)
            .and_then(config::account)
            .map(|a| format!("Send message as {}…", a.display_name).into())
            .unwrap_or_else(|| "Send a message…".into());
        // Text sent here from elsewhere (e.g. Mention in a user card window).
        if let Some(room) = self.room.clone() {
            if let Some(m) = room.update(cx, |r, _| r.pending_thread.take()) {
                self.open_thread(m, window, cx);
            }
            if let Some(change) = room.update(cx, |r, _| r.pending_emote.take()) {
                self.emote_edit = Some((EmoteEdit::open(room.downgrade(), change, window, cx), window.mouse_position()));
                // Shown on the next frame, once the menu that asked for it is gone.
                cx.defer_in(window, |_, _, cx| cx.notify());
            }
            if room.update(cx, |r, _| std::mem::take(&mut r.pending_focus)) {
                self.focus_composer(window, cx);
            }
            if let Some(text) = room.update(cx, |r, _| r.pending_command.take()) {
                cx.defer_in(window, move |this, window, cx| this.run_or_send(&text, window, cx));
            }
            if let Some(text) = room.update(cx, |r, _| r.pending_insert.take()) {
                self.composer.update(cx, |input, cx| {
                    let current = input.value().to_string();
                    // A whisper from a user card goes first, or it wouldn't be a command.
                    if text.starts_with('/') {
                        let rest = if current.starts_with('/') { "" } else { current.as_str() };
                        input.set_value(format!("{text}{rest}"), window, cx);
                        gpui_kit::Focusable::focus_handle(input, cx).focus(window, cx);
                        return;
                    }
                    let sep = if current.is_empty() || current.ends_with(' ') { "" } else { " " };
                    input.set_value(format!("{current}{sep}{text}"), window, cx);
                    gpui_kit::Focusable::focus_handle(input, cx).focus(window, cx);
                });
            }
        }
        if placeholder != self.placeholder {
            self.placeholder = placeholder.clone();
            self.composer.update(cx, |input, cx| input.set_placeholder(placeholder, window, cx));
        }
        let body: Vec<AnyElement> = match self.room.clone() {
            Some(room) => {
                let header = self.render_header(&room, cx);
                let thread = self.render_thread(&room, cx);
                let chat = match self.render_search(&room, cx) {
                    _ if thread.is_some() => vec![div().flex().flex_col().flex_1().min_h_0().child(self.render_chat(&room, cx)).children(thread).into_any_element()],
                    // Searching: the bar, then the matches in place of the chat.
                    Some((bar, Some(results))) => vec![bar, results],
                    Some((bar, None)) => vec![bar, self.render_chat(&room, cx)],
                    None => vec![self.render_chat(&room, cx)],
                };
                let mut v = vec![header];
                if config::config().read().settings.chat_banners {
                    let channels = room.read(cx).channels.clone();
                    let (banners, ticking) = crate::ui::banners::render(&channels);
                    v.extend(banners);
                    if ticking && self.banner_tick.is_none() {
                        self.banner_tick = Some(cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                            let _ = this.update(cx, |this, cx| {
                                this.banner_tick = None;
                                cx.notify();
                            });
                        }));
                    }
                }
                v.extend(chat);
                v.push(self.render_composer(&room, cx));
                v
            }
            None => match &self.mentions {
                Some((page, _)) => {
                    let split = crate::ui::mentions::Split { compact: self.compact, closable: self.closable, footer: self.gutter > 0. || self.gutter_right > 0., gutter_top: self.gutter_top };
                    page.update(cx, |p, _| p.split = Some(split));
                    vec![div().flex().flex_1().min_h_0().w_full().child(page.clone()).into_any_element()]
                }
                None => vec![self.render_picker(cx)],
            },
        };
        let dragging = cx.has_active_drag() && !crate::ui::RESIZING.load(std::sync::atomic::Ordering::Relaxed);
        let p = pal();
        let zone = |id: &'static str, side: DropSide, cx: &mut Context<Self>| {
            let lit = move |s: gpui_kit::StyleRefinement| {
                let s = s.bg(c(p.accent_soft));
                match side {
                    DropSide::Left => s.border_l_4().border_color(c(p.accent)),
                    DropSide::Right => s.border_r_4().border_color(c(p.accent)),
                    DropSide::Top => s.border_t_4().border_color(c(p.accent)),
                    DropSide::Bottom => s.border_b_4().border_color(c(p.accent)),
                    DropSide::Center => s.border_2().border_color(c(p.accent)),
                }
            };
            div()
                .id(id)
                .map(|d| match side {
                    DropSide::Left | DropSide::Right => d.h_full().w(gpui_kit::relative(0.27)),
                    DropSide::Top | DropSide::Bottom => d.w_full().h(gpui_kit::relative(0.27)),
                    DropSide::Center => d.w_full().flex_1(),
                })
                .drag_over::<DraggedRoom>(move |s, _, _, _| lit(s))
                .drag_over::<DraggedMentions>(move |s, _, _, _| lit(s))
                .on_drop(cx.listener(move |_, _: &DraggedMentions, _, cx| cx.emit(PaneEvent::DropMentions(side))))
                .on_drop(cx.listener(move |_, d: &DraggedRoom, _, cx| cx.emit(PaneEvent::Drop { room: d.ix, side })))
        };
        let overlay = dragging.then(|| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .child(zone("drop-left", DropSide::Left, cx))
                .child(
                    div()
                        .h_full()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .child(zone("drop-top", DropSide::Top, cx))
                        .child(zone("drop-center", DropSide::Center, cx))
                        .child(zone("drop-bottom", DropSide::Bottom, cx)),
                )
                .child(zone("drop-right", DropSide::Right, cx))
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .size_full()
            .capture_any_mouse_down(cx.listener(|this, _, _, cx| {
                if !this.focused {
                    cx.emit(PaneEvent::Focus);
                }
            }))
            .children(body)
            .children(overlay)
    }
}

/// Stop following new messages and go up from the newest by `by` pixels, or as little as possible.
///
/// While following, the list's position is "past the last message", not the real top of the view, so scroll_by from there lands below the bottom, gets clamped, and the list re-attaches. This starts from the real bottom instead, and leaves it by more than the 1px it re-attaches within.
fn leave_bottom(list: &gpui_kit::ListState, by: f32) {
    let bottom = list.max_offset_for_scrollbar().y;
    list.pause_following_tail();
    list.set_offset_from_scrollbar(gpui_kit::point(px(0.), -(bottom - px(by.max(2.)))));
}

/// How far new messages still have to glide in.
#[derive(Clone, Copy, Default)]
struct Glide {
    /// The room's message count when it was last drawn.
    seen: Option<u64>,
    from: f32,
    start: Option<crate::rt::Instant>,
}

impl Glide {
    const TIME: f32 = 0.18;

    /// Messages to glide in now: none on the first draw, or when so many came at once that it would only blur.
    fn fresh(&self, total: u64, count: usize) -> usize {
        let n = self.seen.map_or(0, |s| total.saturating_sub(s)) as usize;
        if n > 6 || n > count { 0 } else { n }
    }

    fn at(&self, secs: f32) -> f32 {
        let left = (1. - secs / Self::TIME).clamp(0., 1.);
        self.from * left * left * left
    }

    fn offset(&self) -> f32 {
        self.start.map_or(0., |s| self.at(s.elapsed().as_secs_f32()))
    }

    /// Add `height` to what's left, never more than a screen.
    fn push(self, height: f32, screen: f32) -> Glide {
        Glide { from: (self.offset() + height).min(screen), start: Some(crate::rt::Instant::now()), ..self }
    }
}

#[cfg(test)]
mod glide_tests {
    use super::Glide;

    #[test]
    fn glides_only_a_few_new_messages() {
        assert_eq!(Glide::default().fresh(500, 100), 0);
        let g = Glide { seen: Some(10), ..Default::default() };
        assert_eq!((g.fresh(10, 9), g.fresh(12, 9), g.fresh(40, 40)), (0, 2, 0));
    }

    #[test]
    fn ends_where_it_should() {
        let g = Glide::default().push(40., 600.);
        assert_eq!((g.at(0.), g.at(Glide::TIME), g.at(9.)), (40., 0., 0.));
        assert!(g.at(0.05) < 40. && g.at(0.05) > g.at(0.1));
        assert_eq!(Glide::default().push(900., 600.).from, 600.);
    }
}

struct ChatSearch {
    input: Entity<InputState>,
    results: Rc<Vec<std::sync::Arc<crate::model::ChatMessage>>>,
    list: ListState,
    /// Chat state the results were computed for (usize::MAX: query changed).
    seen: usize,
    /// Scrolling of the thread.
    scroll: gpui_kit::ScrollHandle,
    /// Showing a reply thread (its first message's id, and a title) instead of search results.
    thread: Option<(String, SharedString)>,
    _sub: Subscription,
}

/// Commands PeepoChat handles itself, for /help and Tab completion.
const COMMANDS: &[(&str, &str)] = &[
    ("/help", "list these commands"),
    ("/user name", "open someone's user card"),
    ("/search words", "search this chat (also Ctrl+F)"),
    ("/clear", "clear this chat on your screen only"),
    ("/w name message", "whisper someone on Twitch"),
    ("/ignore name", "hide someone's messages everywhere"),
    ("/unignore name", "show them again"),
    ("/timeout name 10m", "time someone out (s, m, h, d, w; default 10m)"),
    ("/untimeout name", "lift a timeout"),
    ("/ban name", "ban someone"),
    ("/unban name", "unban someone"),
    ("/mod", "open the moderator panel"),
    ("/nuke phrase", "act on everyone who just said something"),
    ("/slow 30s", "slow mode; /slowoff ends it"),
    ("/followers 10m", "followers only; /followersoff ends it"),
    ("/subscribers", "subscribers only; /subscribersoff ends it"),
    ("/emoteonly", "emotes only; /emoteonlyoff ends it"),
    ("/uniquechat", "no repeated messages; /uniquechatoff ends it"),
    ("/shield", "shield mode; /shieldoff ends it"),
    ("/clearchat", "clear the chat for everyone"),
    ("/uptime", "how long each channel has been live, and viewers"),
    ("/stream", "open the stream in your browser"),
];

/// "90", "90s", "10m", "2h", "1d", "1w" → seconds.
fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    let (num, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: u64 = num.parse().ok()?;
    let mult = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        "w" => 604_800,
        _ => return None,
    };
    Some(n * mult)
}

#[cfg(test)]
mod tests {
    #[test]
    fn completes_the_word_at_the_cursor() {
        assert_eq!(super::word_at("hi kap", 6), (3, 6));
        // Mid-message and mid-word: only what's before the cursor.
        assert_eq!(super::word_at("hi kap there", 6), (3, 6));
        assert_eq!(super::word_at("hi kappa", 5), (3, 5));
        assert_eq!(super::word_at("hi ", 3), (3, 3));
        assert_eq!(super::word_at("é kap", 6), (3, 6));
        assert_eq!(super::word_at("", 0), (0, 0));
    }

    #[test]
    fn durations() {
        assert_eq!(super::parse_duration("90"), Some(90));
        assert_eq!(super::parse_duration("10m"), Some(600));
        assert_eq!(super::parse_duration("2h"), Some(7200));
        assert_eq!(super::parse_duration("1w"), Some(604_800));
        assert_eq!(super::parse_duration("soon"), None);
    }
}

struct Suggest {
    /// Where the word being completed starts in the draft.
    start: usize,
    /// Where it ends, which is where the cursor was.
    end: usize,
    items: std::rc::Rc<Vec<SuggestItem>>,
    sel: usize,
    /// Opened by typing `:` or `@` rather than by a plain word.
    asked: bool,
    /// Whether Enter picks the selection. If not, it sends the message.
    active: bool,
    /// Out of sight after a pick, though Tab still goes on from it.
    shown: bool,
    /// The whole draft once a match was put in. While it stays like that, Tab and the arrow keys swap in the others.
    filled: Option<String>,
    scroll: gpui_kit::ScrollHandle,
}

/// Most emotes, emoji or chatters to list at once.
const SUGGEST_MAX: usize = 200;

/// The start and end of the word before the cursor.
fn word_at(value: &str, caret: usize) -> (usize, usize) {
    let mut end = caret.min(value.len());
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    let start = value[..end].char_indices().rev().find(|(_, ch)| ch.is_whitespace()).map_or(0, |(i, ch)| i + ch.len_utf8());
    (start, end)
}

enum SuggestItem {
    Emote(std::sync::Arc<crate::model::Emote>),
    /// A chatter's display name and name colour, and whether to put an @ before it.
    User(SharedString, gpui_kit::Rgba, bool),
    /// A command and what it does.
    Command(SharedString, SharedString),
    /// An emoji and its name.
    Emoji(&'static str, &'static str),
}

/// `:lemon:` anywhere in a message becomes 🍋, like Chatterino and Discord. Unknown names stay as typed.
fn replace_shortcodes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(':') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let name_len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')).unwrap_or(after.len());
        match (after[name_len..].starts_with(':') && name_len > 0).then(|| emojis::get_by_shortcode(&after[..name_len])).flatten() {
            Some(e) => {
                out.push_str(e.as_str());
                rest = &after[name_len + 1..];
            }
            None => {
                out.push(':');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod emoji_tests {
    use super::*;

    #[test]
    fn names_become_emoji() {
        assert_eq!(replace_shortcodes("hi :lemon: and :nope: 12:30 :+1:"), "hi 🍋 and :nope: 12:30 👍");
    }
}

/// Sent messages of one message box, oldest first, and where the arrow keys are in them.
#[derive(Default)]
struct History {
    sent: Vec<String>,
    /// The entry shown, or None while on your own draft.
    at: Option<usize>,
    /// What was in the box before going up.
    draft: String,
    /// The next change to the box came from here (see `Pane::new`).
    recalled: bool,
}

impl History {
    const MAX: usize = 100;

    fn push(&mut self, text: String) {
        self.at = None;
        self.draft.clear();
        if self.sent.last() != Some(&text) {
            self.sent.push(text);
            if self.sent.len() > Self::MAX {
                self.sent.remove(0);
            }
        }
    }

    /// The text to show after pressing up, or None when there's nothing older.
    fn up(&mut self, current: &str) -> Option<String> {
        let ix = match self.at {
            None if self.sent.is_empty() => return None,
            None => {
                self.draft = current.to_string();
                self.sent.len() - 1
            }
            Some(0) => return Some(current.to_string()),
            Some(i) => i - 1,
        };
        self.at = Some(ix);
        Some(self.sent[ix].clone())
    }

    /// The text to show after pressing down, or None when there's nothing to do.
    fn down(&mut self, current: &str) -> Option<String> {
        match self.at {
            Some(i) if i + 1 < self.sent.len() => {
                self.at = Some(i + 1);
                Some(self.sent[i + 1].clone())
            }
            Some(_) => {
                self.at = None;
                Some(std::mem::take(&mut self.draft))
            }
            // On the draft: keep it for later (up brings it back) and start over.
            None if !current.trim().is_empty() => {
                self.push(current.to_string());
                Some(String::new())
            }
            None => None,
        }
    }
}

#[cfg(test)]
mod history_tests {
    use super::History;

    #[test]
    fn walks_back_and_returns_to_the_draft() {
        let mut h = History::default();
        h.push("one".into());
        h.push("two".into());
        assert_eq!(h.up("typing").as_deref(), Some("two"));
        assert_eq!(h.up("two").as_deref(), Some("one"));
        assert_eq!(h.up("one").as_deref(), Some("one"));
        assert_eq!(h.down("one").as_deref(), Some("two"));
        assert_eq!(h.down("two").as_deref(), Some("typing"));
        assert_eq!(h.down("typing").as_deref(), Some(""));
        assert_eq!(h.up("").as_deref(), Some("typing"));
    }

    #[test]
    fn empty_history_leaves_the_keys_alone() {
        let mut h = History::default();
        assert_eq!(h.up("x"), None);
        assert_eq!(h.down(""), None);
    }
}
