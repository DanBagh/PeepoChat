//! The main window: custom title bar, sidebar of rooms, one or more chat
//! panes side by side, and overlays.

pub mod add_channel;
pub mod embed;
pub mod message;
pub mod pane;
pub mod room;
pub mod settings;
pub mod theme;
pub mod widgets;

use std::time::Duration;

use futures::StreamExt;
use gpui_kit::component::TitleBar;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::Focusable;
use gpui_kit::{
    AnyElement, App, Context, Entity, FontWeight, InteractiveElement, IntoElement, MouseButton,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, deferred, div, prelude::*, px,
};

use crate::config::{self, RoomSort, SavedRoom};
use crate::model::Platform;
use crate::model::ChannelInfo;
use add_channel::{AddChannel, AddChannelEvent};
use pane::{DraggedRoom, DropSide, Pane, PaneEvent};
use room::Room;
use settings::{SettingsEvent, SettingsPanel};
use theme::*;
use widgets::{TooltipContent, TooltipView, icon, icon_button, platform_glyph};

/// Set while a split divider is being dragged (so panes don't show drop zones).
pub static RESIZING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Narrowest a split can be resized to.
const MIN_PANE: f32 = 180.0;

/// Drag payload for a split divider: the index of the pane on its left.
struct DividerDrag(usize);

/// Invisible drag preview.
struct NoPreview;
impl Render for NoPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Below this window width the sidebar collapses to avatars.
const NARROW_WINDOW: f32 = 640.0;
/// Below this pane width a pane drops secondary details.
const NARROW_PANE: f32 = 440.0;

pub struct Workspace {
    rooms: Vec<Entity<Room>>,
    panes: Vec<(Entity<Pane>, Subscription)>,
    focused: usize,
    add_dialog: Option<(Entity<AddChannel>, Subscription)>,
    settings: Option<(Entity<SettingsPanel>, Subscription)>,
    /// Layout being renamed: (index, name input).
    renaming: Option<(usize, Entity<InputState>, Subscription)>,
    /// Open sidebar menu and where it was opened.
    menu: Option<(SideMenu, gpui_kit::Point<gpui_kit::Pixels>)>,
    _subs: Vec<Subscription>,
    _tasks: Vec<Task<()>>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // Repaint when background work finishes (images, previews, emotes).
        let mut redraw_rx = crate::rt::install_redraw_channel();
        let redraw = cx.spawn(async move |this, cx| {
            while redraw_rx.next().await.is_some() {
                while redraw_rx.try_recv().is_ok() {}
                if this.update(cx, |_, cx| cx.refresh_windows()).is_err() {
                    break;
                }
                cx.background_executor().timer(Duration::from_millis(16)).await;
            }
        });

        // Shared animation clock (~40fps while animated emotes are visible),
        // plus live reload of the active theme file.
        let ticker = cx.spawn(async move |this, cx| {
            let mut tick: u32 = 0;
            loop {
                cx.background_executor().timer(Duration::from_millis(25)).await;
                tick = tick.wrapping_add(1);
                let animate = crate::images::take_animating();
                let reload = tick % 40 == 0 && theme::poll_reload();
                if animate || reload {
                    let res = this.update(cx, |_, cx| {
                        if reload {
                            theme::sync_kit(cx);
                        }
                        cx.refresh_windows();
                    });
                    if res.is_err() {
                        break;
                    }
                }
            }
        });

        crate::rt::spawn(crate::emotes::load_globals());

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

        let (saved, saved_panes, saved_weights) = {
            let cfg = config::config().read();
            (cfg.rooms.clone(), cfg.settings.panes.clone(), cfg.settings.pane_weights.clone())
        };
        let mut this = Self {
            rooms: Vec::new(),
            panes: Vec::new(),
            focused: 0,
            add_dialog: None,
            settings: None,
            renaming: None,
            menu: None,
            _subs: vec![appearance_sub],
            _tasks: vec![redraw, ticker],
        };
        for room in saved {
            let room = cx.new(|cx| Room::new(room, cx));
            this._subs.push(cx.observe(&room, |_, _, cx| cx.notify()));
            this.rooms.push(room);
        }
        let mut layout: Vec<Option<usize>> = saved_panes.into_iter().filter(|i| *i < this.rooms.len()).map(Some).collect();
        if layout.is_empty() {
            layout.push((!this.rooms.is_empty()).then_some(0));
        }
        for ix in layout {
            let room = ix.map(|i| this.rooms[i].clone());
            this.push_pane(room, this.panes.len(), window, cx);
        }
        if saved_weights.len() == this.panes.len() {
            for ((pane, _), w) in this.panes.iter().zip(saved_weights) {
                pane.update(cx, |p, _| p.weight = w.max(0.05));
            }
        }
        this.sync_active(cx);

        // Developer hooks for screenshots / manual testing without clicking.
        if let Ok(q) = std::env::var("PEEPOCHAT_DEV_ADD") {
            this.open_add_dialog(None, window, cx);
            if let Some((dialog, _)) = &this.add_dialog {
                dialog.update(cx, |d, cx| d.prefill_and_search(&q, window, cx));
            }
        } else if std::env::var("PEEPOCHAT_DEV_SETTINGS").is_ok() {
            this.open_settings(window, cx);
        }
        this
    }

    // -----------------------------------------------------------------------
    // Panes
    // -----------------------------------------------------------------------

    fn push_pane(&mut self, room: Option<Entity<Room>>, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let pane = cx.new(|cx| Pane::new(room, window, cx));
        let sub = cx.subscribe_in(&pane, window, |this, pane, ev: &PaneEvent, window, cx| {
            let Some(ix) = this.panes.iter().position(|(p, _)| p == pane) else { return };
            match ev {
                PaneEvent::Focus => this.focused = ix,
                PaneEvent::Drop { room, side } => this.drop_room(*room, ix, *side, window, cx),
                PaneEvent::OpenSettings => this.open_settings(window, cx),
                PaneEvent::AddToRoom(room) => this.open_add_dialog(Some(room.clone()), window, cx),
                PaneEvent::Split => {
                    this.push_pane(None, ix + 1, window, cx);
                    this.focused = ix + 1;
                    this.persist(cx);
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
        let at = at.min(self.panes.len());
        if !self.panes.is_empty() {
            let avg = self.panes.iter().map(|(p, _)| p.read(cx).weight).sum::<f32>() / self.panes.len() as f32;
            pane.update(cx, |p, _| p.weight = avg);
        }
        self.panes.insert(at, (pane, sub));
    }

    fn close_pane(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.panes.len() <= 1 || ix >= self.panes.len() {
            return;
        }
        self.panes.remove(ix);
        self.focused = self.focused.min(self.panes.len() - 1);
        self.sync_active(cx);
        self.persist(cx);
    }

    /// Show a room in the focused pane, or focus the pane already showing it.
    fn show_room(&mut self, room_ix: usize, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        if let Some(i) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            self.focused = i;
        } else if let Some((pane, _)) = self.panes.get(self.focused) {
            pane.update(cx, |p, cx| p.set_room(Some(room), cx));
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Open a room in a new pane to the right of the focused one.
    fn show_room_in_split(&mut self, room_ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        if let Some(i) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            self.focused = i;
        } else {
            let at = self.focused + 1;
            self.push_pane(Some(room), at, window, cx);
            self.focused = at.min(self.panes.len() - 1);
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// A chat was dragged onto pane `target`: open it beside, or in, that pane.
    /// A chat already open elsewhere moves, so splits can be rearranged.
    fn drop_room(&mut self, room_ix: usize, mut target: usize, side: DropSide, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.rooms.get(room_ix).cloned() else { return };
        if let Some(existing) = self.panes.iter().position(|(p, _)| p.read(cx).room.as_ref() == Some(&room)) {
            if existing == target {
                if side == DropSide::Center || self.panes.len() == 1 {
                    return;
                }
            }
            if self.panes.len() > 1 {
                self.panes.remove(existing);
                if existing < target {
                    target -= 1;
                } else if existing == target {
                    // Dropped on its own edge: re-insert next to where it was.
                    target = target.min(self.panes.len() - 1);
                    let at = if side == DropSide::Left { target } else { target + 1 };
                    self.push_pane(Some(room), at, window, cx);
                    self.focused = at.min(self.panes.len() - 1);
                    self.sync_active(cx);
                    self.persist(cx);
                    return;
                }
            } else {
                return;
            }
        }
        match side {
            DropSide::Center => {
                if let Some((pane, _)) = self.panes.get(target) {
                    pane.update(cx, |p, cx| p.set_room(Some(room), cx));
                }
                self.focused = target;
            }
            DropSide::Left | DropSide::Right => {
                let at = if side == DropSide::Left { target } else { target + 1 };
                self.push_pane(Some(room), at, window, cx);
                self.focused = at.min(self.panes.len() - 1);
            }
        }
        self.sync_active(cx);
        self.persist(cx);
        cx.notify();
    }

    /// Rooms visible in any pane count as read.
    fn sync_active(&mut self, cx: &mut Context<Self>) {
        let visible: Vec<Entity<Room>> = self.panes.iter().filter_map(|(p, _)| p.read(cx).room.clone()).collect();
        for room in &self.rooms {
            let on = visible.contains(room);
            room.update(cx, |r, _| {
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
        let mut panes = Vec::new();
        let mut weights = Vec::new();
        for (p, _) in &self.panes {
            let p = p.read(cx);
            if let Some(ix) = p.room.as_ref().and_then(|r| self.room_ix(r)) {
                panes.push(ix);
                weights.push(p.weight);
            }
        }
        {
            let mut cfg = config::config().write();
            cfg.rooms = rooms;
            cfg.settings.panes = panes;
            cfg.settings.pane_weights = weights;
        }
        config::save();
    }

    /// Move the divider right of pane `i` to `x` (px from the left of the pane row).
    fn resize(&mut self, i: usize, x: f32, width: f32, cx: &mut Context<Self>) {
        if i + 1 >= self.panes.len() || width <= 0.0 {
            return;
        }
        let w: Vec<f32> = self.panes.iter().map(|(p, _)| p.read(cx).weight).collect();
        let total: f32 = w.iter().sum();
        let start: f32 = w[..i].iter().sum::<f32>() / total * width;
        let pair = (w[i] + w[i + 1]) / total * width;
        let min = MIN_PANE.min(pair / 2.0);
        let left = (x - start).clamp(min, pair - min);
        let (a, b) = (left / width * total, (pair - left) / width * total);
        self.panes[i].0.update(cx, |p, _| p.weight = a);
        self.panes[i + 1].0.update(cx, |p, _| p.weight = b);
        cx.notify();
    }

    fn reset_widths(&mut self, cx: &mut Context<Self>) {
        for (p, _) in &self.panes {
            p.update(cx, |p, _| p.weight = 1.0);
        }
        self.persist(cx);
        cx.notify();
    }

    // -----------------------------------------------------------------------
    // Saved layouts
    // -----------------------------------------------------------------------

    fn current_layout(&self, cx: &App) -> (Vec<String>, Vec<f32>) {
        let mut rooms = Vec::new();
        let mut weights = Vec::new();
        for (p, _) in &self.panes {
            let p = p.read(cx);
            if let Some(r) = &p.room {
                rooms.push(r.read(cx).key());
                weights.push(p.weight);
            }
        }
        (rooms, weights)
    }

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let (rooms, weights) = self.current_layout(cx);
        if rooms.is_empty() {
            return;
        }
        let names: Vec<String> = self.panes.iter().filter_map(|(p, _)| p.read(cx).room.as_ref().map(|r| r.read(cx).name.clone())).collect();
        let base = names.join(" + ");
        {
            let mut cfg = config::config().write();
            let taken = |n: &str| cfg.layouts.iter().any(|l| l.name == n);
            let name = if !taken(&base) { base.clone() } else { (2..).map(|i| format!("{base} ({i})")).find(|n| !taken(n)).unwrap() };
            cfg.layouts.push(config::SavedLayout { name, rooms, weights });
        }
        config::save();
        cx.notify();
    }

    fn start_rename(&mut self, ix: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = config::config().read().layouts.get(ix).map(|l| l.name.clone()) else { return };
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Layout name").default_value(name));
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
        self.renaming = Some((ix, input, sub));
        cx.notify();
    }

    fn finish_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some((ix, input, _)) = self.renaming.take() else { return };
        let name = input.read(cx).value().trim().to_string();
        if keep && !name.is_empty() {
            if let Some(l) = config::config().write().layouts.get_mut(ix) {
                l.name = name;
            }
            config::save();
        }
        cx.notify();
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
        let mut found: Vec<(Entity<Room>, f32)> = Vec::new();
        for (i, key) in layout.rooms.iter().enumerate() {
            if let Some(r) = self.rooms.iter().find(|r| &r.read(cx).key() == key) {
                found.push((r.clone(), layout.weights.get(i).copied().unwrap_or(1.0)));
            }
        }
        if found.is_empty() {
            return;
        }
        self.panes.clear();
        for (room, w) in found {
            let at = self.panes.len();
            self.push_pane(Some(room), at, window, cx);
            self.panes[at].0.update(cx, |p, _| p.weight = w.max(0.05));
        }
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

    fn open_add_dialog(&mut self, merge_into: Option<WeakEntity<Room>>, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| AddChannel::new(merge_into, window, cx));
        let sub = cx.subscribe_in(&dialog, window, |this, _, ev: &AddChannelEvent, _window, cx| {
            match ev {
                AddChannelEvent::Cancel => {}
                AddChannelEvent::Open { channels, merge_into } => this.add_channels(channels.clone(), merge_into.clone(), cx),
            }
            this.add_dialog = None;
            cx.notify();
        });
        self.add_dialog = Some((dialog, sub));
        cx.notify();
    }

    fn add_channels(&mut self, channels: Vec<ChannelInfo>, merge_into: Option<WeakEntity<Room>>, cx: &mut Context<Self>) {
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
            let room = cx.new(|cx| Room::new(SavedRoom { name, channels, pinned: false }, cx));
            self._subs.push(cx.observe(&room, |_, _, cx| cx.notify()));
            self.rooms.push(room);
            self.show_room(self.rooms.len() - 1, cx);
        }
        self.persist(cx);
        cx.notify();
    }

    fn open_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = cx.new(|cx| SettingsPanel::new(window, cx));
        let sub = cx.subscribe_in(&panel, window, |this, _, ev: &SettingsEvent, _window, cx| match ev {
            SettingsEvent::Close => {
                this.settings = None;
                cx.notify();
            }
            SettingsEvent::AccountsChanged => {
                for room in this.rooms.clone() {
                    room.update(cx, |r, cx| r.reconnect(cx));
                }
            }
        });
        self.settings = Some((panel, sub));
        cx.notify();
    }

    fn sign_in(&mut self, platform: Platform, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings.is_none() {
            self.open_settings(window, cx);
        }
        if let Some((panel, _)) = &self.settings {
            panel.update(cx, |s, cx| s.login(platform, cx));
        }
    }

    fn sign_out(&mut self, platform: Platform, cx: &mut Context<Self>) {
        config::config().write().accounts.set(platform, None);
        config::save();
        for room in self.rooms.clone() {
            room.update(cx, |r, cx| r.reconnect(cx));
        }
        cx.notify();
    }

    fn open_menu(&mut self, menu: SideMenu, at: gpui_kit::Point<gpui_kit::Pixels>, cx: &mut Context<Self>) {
        self.menu = if self.menu.as_ref().is_some_and(|(m, _)| *m == menu) { None } else { Some((menu, at)) };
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
        let expanded = config::config().read().settings.sidebar_expanded;
        TitleBar::new()
            .h(px(l.titlebar_height))
            // macOS keeps the bar's own left padding, which leaves room for the traffic lights.
            .when(!cfg!(target_os = "macos"), |t| t.pl(px(6.)))
            .bg(c(p.panel))
            .border_color(c(p.border_soft))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .child(
                        icon_button("toggle-sidebar", if expanded { "panel-left-close" } else { "panel-left-open" }, 15.)
                            .on_mouse_down(MouseButton::Left, stop)
                            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Toggle sidebar".into()), cx))
                            .on_click(cx.listener(|_, _, _, cx| {
                                {
                                    let mut cfg = config::config().write();
                                    cfg.settings.sidebar_expanded = !cfg.settings.sidebar_expanded;
                                }
                                config::save();
                                cx.notify();
                            })),
                    )
                    .child(div().size(px(7.)).rounded_full().bg(c(p.accent)))
                    .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.muted)).child("PeepoChat")),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_0p5()
                    .pr_1()
                    .child(
                        icon_button("tb-split", "columns-2", 15.)
                            .on_mouse_down(MouseButton::Left, stop)
                            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Add a split (several chats side by side)".into()), cx))
                            .on_click(cx.listener(|this, _, window, cx| {
                                let at = this.focused + 1;
                                this.push_pane(None, at, window, cx);
                                this.focused = at.min(this.panes.len() - 1);
                                cx.notify();
                            })),
                    )
            )
            .into_any_element()
    }

    fn render_sidebar(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let (live_only, sort) = {
            let cfg = config::config().read();
            (cfg.settings.live_only, cfg.settings.sort)
        };
        let width = if compact { l.sidebar_compact_width } else { l.sidebar_width };
        let avatar = l.avatar_size;
        let visible: Vec<Entity<Room>> = self.panes.iter().filter_map(|(pn, _)| pn.read(cx).room.clone()).collect();
        let focused_room = self.panes.get(self.focused).and_then(|(pn, _)| pn.read(cx).room.clone());

        // Pinned rooms first, then the rest in the chosen order (stable, so ties keep the order added).
        let keys: Vec<(bool, bool, u64, String)> = self
            .rooms
            .iter()
            .map(|r| {
                let r = r.read(cx);
                let viewers = r.channels.iter().filter_map(|c| c.info.read().live.as_ref().and_then(|lv| lv.viewers)).sum();
                (r.pinned, r.is_live(), viewers, r.name.to_lowercase())
            })
            .collect();
        let mut order: Vec<usize> = (0..self.rooms.len()).collect();
        order.sort_by(|a, b| {
            let (ka, kb) = (&keys[*a], &keys[*b]);
            kb.0.cmp(&ka.0).then_with(|| match sort {
                RoomSort::Added => std::cmp::Ordering::Equal,
                RoomSort::LiveFirst => kb.1.cmp(&ka.1),
                RoomSort::Viewers => kb.1.cmp(&ka.1).then(kb.2.cmp(&ka.2)),
                RoomSort::Name => ka.3.cmp(&kb.3),
            })
        });

        let mut items = div().id("rooms").flex().flex_col().gap(px(2.)).px(px(4.)).py_1().flex_1().overflow_y_scroll();
        let mut hidden = 0;
        for ix in order {
            let room_entity = &self.rooms[ix];
            let room = room_entity.read(cx);
            let live = room.is_live();
            let shown_in_pane = visible.contains(room_entity);
            if live_only && !live && !room.pinned && !shown_in_pane {
                hidden += 1;
                continue;
            }
            let active = focused_room.as_ref() == Some(room_entity);
            let pinned = room.pinned;
            let avatar_url = room.primary().and_then(|c| c.info().avatar_url).unwrap_or_default();
            let platforms = room.platforms();
            let unread = room.unread;
            let mention = room.unread_mention;
            let name = room.name.clone();
            let viewers: u64 = room.channels.iter().filter_map(|c| c.info.read().live.as_ref().and_then(|lv| lv.viewers)).sum();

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
                        .child(if avatar_url.is_empty() {
                            div()
                                .size_full()
                                .rounded_full()
                                .bg(c(p.elevated_2))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_color(c(p.text))
                                .font_weight(FontWeight::BOLD)
                                .child(name.chars().next().unwrap_or('?').to_uppercase().to_string())
                                .into_any_element()
                        } else {
                            let s = avatar - 7.;
                            crate::images::remote_image(avatar_url.clone(), s, s, s / 2.).into_any_element()
                        }),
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

            let tooltip_text: SharedString = {
                let chans: Vec<String> = room
                    .channels
                    .iter()
                    .map(|c| {
                        let i = c.info.read();
                        format!("{} · {}{}", i.platform.label(), i.display_name, if i.live.is_some() { " (live)" } else { "" })
                    })
                    .collect();
                format!("{}\n{}\n\nDrag onto a chat's left or right edge, or Ctrl+click, to open side by side", name, chans.join("\n")).into()
            };

            let mut item = div()
                .id(("room", ix))
                .group("room-item")
                .relative()
                .flex()
                .items_center()
                .when(compact, |d| d.justify_center())
                .gap_2()
                .p(px(5.))
                .rounded(px(l.radius))
                .cursor_pointer()
                .when(active, |d| d.bg(c(p.elevated_2)))
                .when(!active && shown_in_pane, |d| d.bg(c(p.elevated)))
                .when(!active, |d| d.hover(|s| s.bg(c(p.hover))))
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                    if ev.modifiers().control {
                        this.show_room_in_split(ix, window, cx);
                    } else {
                        this.show_room(ix, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, window, cx| this.show_room_in_split(ix, window, cx)))
                .on_drag(
                    DraggedRoom { ix, name: name.clone(), avatar: Some(avatar_url.clone()).filter(|u| !u.is_empty()) },
                    |d, _, _, cx| cx.new(|_| d.clone()),
                )
                .child(avatar_el);
            if compact {
                item = item.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tooltip_text.clone()), cx));
            } else {
                item = item
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .flex_1()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(px(l.ui_font_size))
                                            .font_weight(if unread > 0 || active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                                            .text_color(if active || unread > 0 || live { c(p.text) } else { c(p.muted) })
                                            .child(name.clone()),
                                    )
                                    .when(pinned, |d| d.child(icon("pin", 10., p.faint))),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(l.ui_font_size - 1.5))
                                    .text_color(if live { c(p.live_text) } else { c(p.faint) })
                                    .child(if live {
                                        if viewers > 0 { format!("Live · {}", compact_number(viewers)) } else { "Live".to_string() }
                                    } else {
                                        "Offline".to_string()
                                    }),
                            ),
                    )
                    .child(
                        div()
                            .absolute()
                            .right(px(4.))
                            .flex()
                            .gap(px(1.))
                            .p(px(1.))
                            .rounded(px(5.))
                            .bg(c(p.elevated_2))
                            .opacity(0.)
                            .group_hover("room-item", |s| s.opacity(1.))
                            .child(
                                icon_button(("room-split", ix), "columns-2", 12.)
                                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Open side by side".into()), cx))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.show_room_in_split(ix, window, cx);
                                    })),
                            )
                            .child(
                                icon_button(("room-pin", ix), if pinned { "pin-off" } else { "pin" }, 12.)
                                    .tooltip(move |_, cx| {
                                        TooltipView::build(
                                            TooltipContent::Text(if pinned { "Unpin".into() } else { "Pin (always shown, even with Live only)".into() }),
                                            cx,
                                        )
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.toggle_pin(ix, cx);
                                    })),
                            )
                            .child(
                                icon_button(("room-close", ix), "x", 12.)
                                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Remove chat".into()), cx))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.remove_room(ix, cx);
                                    })),
                            ),
                    );
            }
            items = items.child(item);
        }
        if hidden > 0 && !compact {
            items = items.child(div().px_2().py_1().text_size(px(11.5)).text_color(c(p.faint)).child(format!("{hidden} offline hidden")));
        }

        // Chat list header: filter/sort menu and add button. More filters can go in the menu later.
        let filtered = live_only || sort != RoomSort::Added;
        let filter_btn = icon_button("chat-filter", "list-filter", 14.)
            .when(filtered, |d| d.bg(c(p.accent_soft)))
            .tooltip(move |_, cx| {
                TooltipView::build(
                    TooltipContent::Text(
                        format!("Filter & sort\n{} · {}", if live_only { "Live only" } else { "All chats" }, sort.label()).into(),
                    ),
                    cx,
                )
            })
            .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, _, cx| this.open_menu(SideMenu::Filter, ev.position(), cx)));
        let add_btn = icon_button("add-room", "plus", 14.)
            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Add a channel (Twitch, Kick or YouTube)".into()), cx))
            .on_click(cx.listener(|this, _, window, cx| this.open_add_dialog(None, window, cx)));
        let header = if compact {
            div().flex().flex_col().items_center().gap(px(2.)).py_1().child(filter_btn).child(add_btn)
        } else {
            div()
                .flex()
                .items_center()
                .h(px(28.))
                .pl(px(10.))
                .pr(px(4.))
                .child(div().flex_1().text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(c(p.faint)).child("CHATS"))
                .when(live_only, |d| d.child(div().mr_1().text_size(px(10.5)).text_color(c(p.live_text)).child("LIVE")))
                .child(filter_btn)
                .child(add_btn)
        };

        div()
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .h_full()
            .bg(c(p.panel))
            .border_r_1()
            .border_color(c(p.border_soft))
            .children(self.render_layouts(compact, cx))
            .child(header)
            .child(items)
            .child(self.render_account(compact, cx))
            .into_any_element()
    }

    /// Signed-in profiles at the bottom of the sidebar; opens the account menu (sign in/out, settings).
    fn render_account(&self, compact: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let l = lay();
        let accounts: Vec<(Platform, String, Option<String>)> = {
            let cfg = config::config().read();
            Platform::ALL
                .iter()
                .filter_map(|pl| cfg.accounts.get(*pl).map(|a| (*pl, a.display_name.clone(), a.avatar_url.clone())))
                .collect()
        };
        let size = 28.;
        let avatar = |platform: Option<Platform>, name: &str, url: Option<String>| {
            let inner = match url {
                Some(u) => crate::images::remote_image(u, size, size, size / 2.).into_any_element(),
                None if platform.is_some() => div()
                    .size(px(size))
                    .rounded_full()
                    .bg(c(p.elevated_2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(FontWeight::BOLD)
                    .child(name.chars().next().unwrap_or('?').to_uppercase().to_string())
                    .into_any_element(),
                None => div()
                    .size(px(size))
                    .rounded_full()
                    .bg(c(p.elevated_2))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("user-round", 15., p.muted))
                    .into_any_element(),
            };
            div()
                .relative()
                .flex_none()
                .size(px(size + 4.))
                .p(px(2.))
                .rounded_full()
                .bg(c(p.panel))
                .child(inner)
                .children(platform.map(|pl| {
                    div().absolute().bottom(px(-2.)).right(px(-3.)).child(platform_glyph(pl, 11.).p(px(1.5)).rounded(px(4.)).bg(c(p.panel)))
                }))
        };

        // Overlapping avatars, one per signed-in platform.
        let stack = if accounts.is_empty() {
            div().flex().child(avatar(None, "", None))
        } else {
            let shown: Vec<_> = if compact { accounts.iter().take(1).collect() } else { accounts.iter().collect() };
            div().flex().children(shown.into_iter().enumerate().map(|(i, (pl, name, url))| {
                avatar(Some(*pl), name, url.clone()).when(i > 0, |d| d.ml(px(-10.)))
            }))
        };
        let (title, subtitle) = match accounts.as_slice() {
            [] => ("Not signed in".to_string(), "Sign in to chat".to_string()),
            [(pl, name, _)] => (name.clone(), pl.label().to_string()),
            [(_, name, _), rest @ ..] => (name.clone(), format!("+{} more account{}", rest.len(), if rest.len() == 1 { "" } else { "s" })),
        };
        let open = self.menu.as_ref().is_some_and(|(m, _)| *m == SideMenu::Account);

        let trigger = div()
            .id("account")
            .flex()
            .items_center()
            .when(compact, |d| d.justify_center())
            .gap_2()
            .flex_1()
            .min_w_0()
            .p(px(4.))
            .rounded(px(l.radius))
            .cursor_pointer()
            .when(open, |d| d.bg(c(p.elevated_2)))
            .hover(|s| s.bg(c(p.hover)))
            .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, _, cx| this.open_menu(SideMenu::Account, ev.position(), cx)))
            .child(stack);
        let trigger = if compact {
            trigger.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("{title}\n{subtitle}").into()), cx))
        } else {
            trigger.child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .flex_1()
                    .child(div().truncate().text_size(px(l.ui_font_size - 0.5)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.text)).child(title))
                    .child(div().truncate().text_size(px(l.ui_font_size - 2.)).text_color(c(p.faint)).child(subtitle)),
            )
        };

        div()
            .flex()
            .items_center()
            .gap_1()
            .p(px(5.))
            .border_t_1()
            .border_color(c(p.border_soft))
            .child(trigger)
            .when(!compact, |d| {
                d.child(
                    icon_button("sidebar-settings", "settings", 15.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Settings & themes".into()), cx))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.menu = None;
                            this.open_settings(window, cx);
                        })),
                )
            })
            .into_any_element()
    }

    fn render_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (menu, mut at) = self.menu?;
        // Open just below the filter button, or just above the account area.
        match menu {
            SideMenu::Filter => at.y += px(12.),
            SideMenu::Account => at = gpui_kit::point(px(6.), at.y - px(24.)),
        }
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
        let heading = |t: &'static str| div().px(px(8.)).pt(px(6.)).pb(px(2.)).text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(c(p.faint)).child(t);
        let sep = || div().my_1().h(px(1.)).bg(c(p.border_soft));

        let mut body = div().flex().flex_col().p(px(4.)).min_w(px(210.));
        let anchor;
        match menu {
            SideMenu::Filter => {
                anchor = gpui_kit::Anchor::TopLeft;
                let (live_only, sort) = {
                    let cfg = config::config().read();
                    (cfg.settings.live_only, cfg.settings.sort)
                };
                body = body.child(heading("SHOW"));
                for (label, value) in [("All chats", false), ("Live only", true)] {
                    body = body.child(
                        row(format!("show-{value}").into())
                            .child(check(live_only == value))
                            .child(label)
                            .when(value, |d| d.child(div().flex_1()).child(div().text_size(px(10.5)).text_color(c(p.faint)).child("pinned still show")))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if config::config().read().settings.live_only != value {
                                    toggle_live_only(cx);
                                }
                                this.menu = None;
                                cx.notify();
                            })),
                    );
                }
                body = body.child(sep()).child(heading("SORT BY"));
                for option in RoomSort::ALL {
                    body = body.child(
                        row(format!("sort-{option:?}").into()).child(check(sort == option)).child(option.label()).on_click(cx.listener(
                            move |this, _, _, cx| {
                                config::config().write().settings.sort = option;
                                config::save();
                                this.menu = None;
                                cx.notify();
                            },
                        )),
                    );
                }
            }
            SideMenu::Account => {
                anchor = gpui_kit::Anchor::BottomLeft;
                let accounts = config::config().read().accounts.clone();
                body = body.child(heading("ACCOUNTS"));
                for platform in Platform::ALL {
                    let item = match accounts.get(platform) {
                        Some(a) => row(format!("acct-{platform:?}").into())
                            .group("acct-row")
                            .child(platform_glyph(platform, 14.))
                            .child(div().flex_1().min_w_0().truncate().text_color(c(p.text)).child(a.display_name.clone()))
                            .child(div().text_size(px(11.)).text_color(c(p.faint)).group_hover("acct-row", |s| s.text_color(c(p.danger))).child("Sign out"))
                            .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(format!("Sign out of {}", platform.label()).into()), cx))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.menu = None;
                                this.sign_out(platform, cx);
                            })),
                        None => row(format!("acct-{platform:?}").into())
                            .child(platform_glyph(platform, 14.))
                            .child(div().flex_1().text_color(c(p.text_dim)).child(format!("Sign in to {}", platform.label())))
                            .child(icon("log-in", 13., p.faint))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.menu = None;
                                this.sign_in(platform, window, cx);
                            })),
                    };
                    body = body.child(item);
                }
                body = body.child(sep()).child(
                    row("menu-settings".into())
                        .child(icon("settings", 14., p.muted))
                        .child("Settings")
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.menu = None;
                            this.open_settings(window, cx);
                        })),
                );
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
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.menu = None;
                cx.notify();
            }))
            .child(body);
        Some(
            deferred(gpui_kit::anchored().position(at).anchor(anchor).snap_to_window_with_margin(px(8.)).child(panel))
                .with_priority(2)
                .into_any_element(),
        )
    }

    fn render_layouts(&self, compact: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let l = lay();
        let layouts = config::config().read().layouts.clone();
        let multi = self.panes.iter().filter(|(pn, _)| pn.read(cx).room.is_some()).count() > 1;
        if layouts.is_empty() && !multi {
            return None;
        }
        let (current, _) = self.current_layout(cx);
        let renaming = self.renaming.as_ref().map(|(i, input, _)| (*i, input.clone()));
        let save = |cx: &mut Context<Self>| {
            icon_button("save-layout", "plus", 13.)
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Save the current splits as a layout".into()), cx))
                .on_click(cx.listener(|this, _, _, cx| this.save_layout(cx)))
        };

        let mut col = div().flex().flex_col().gap(px(2.)).px(px(4.)).pt_1().pb_1().border_b_1().border_color(c(p.border_soft));
        if !compact {
            let mut header = div()
                .flex()
                .items_center()
                .justify_between()
                .h(px(22.))
                .pl(px(6.))
                .child(div().text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(c(p.faint)).child("LAYOUTS"));
            if multi {
                header = header.child(save(cx));
            }
            col = col.child(header);
        }
        for (i, layout) in layouts.iter().enumerate() {
            let active = layout.rooms == current;
            if let (Some((ri, input)), false) = (&renaming, compact) {
                if *ri == i {
                    col = col.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .px(px(4.))
                            .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                                if ev.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    this.finish_rename(false, cx);
                                }
                            }))
                            .child(icon("columns-3", 14., p.accent))
                            .child(div().flex_1().min_w_0().child(Input::new(input))),
                    );
                    continue;
                }
            }
            let tip: SharedString = format!("{}\n{} chats side by side", layout.name, layout.rooms.len()).into();
            let mut item = div()
                .id(("layout", i))
                .group("layout-item")
                .relative()
                .flex()
                .items_center()
                .when(compact, |d| d.justify_center())
                .gap_2()
                .px(px(6.))
                .py(px(4.))
                .rounded(px(l.radius))
                .cursor_pointer()
                .when(active, |d| d.bg(c(p.elevated_2)))
                .when(!active, |d| d.hover(|s| s.bg(c(p.hover))))
                .on_click(cx.listener(move |this, ev: &gpui_kit::ClickEvent, window, cx| {
                    if ev.click_count() >= 2 && !compact {
                        this.start_rename(i, window, cx);
                    } else {
                        this.restore_layout(i, window, cx);
                    }
                }))
                .child(icon("columns-3", 14., if active { p.accent } else { p.muted }));
            if compact {
                item = item.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx));
            } else {
                item = item
                    .child(div().flex_1().min_w_0().truncate().text_size(px(l.ui_font_size - 0.5)).text_color(if active { c(p.text) } else { c(p.text_dim) }).child(layout.name.clone()))
                    .child(
                        div()
                            .absolute()
                            .right(px(4.))
                            .flex()
                            .gap(px(1.))
                            .p(px(1.))
                            .rounded(px(5.))
                            .bg(c(p.elevated_2))
                            .opacity(0.)
                            .group_hover("layout-item", |s| s.opacity(1.))
                            .child(
                                icon_button(("layout-ren", i), "pencil", 12.)
                                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Rename (or double-click)".into()), cx))
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        cx.stop_propagation();
                                        this.start_rename(i, window, cx);
                                    })),
                            )
                            .child(
                                icon_button(("layout-del", i), "x", 12.)
                                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Delete layout".into()), cx))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.delete_layout(i, cx);
                                    })),
                            ),
                    );
            }
            col = col.child(item);
        }
        if compact && multi {
            col = col.child(div().flex().justify_center().child(save(cx)));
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
            .child(div().text_size(px(22.)).font_weight(FontWeight::BOLD).text_color(c(p.text)).child("PeepoChat"))
            .child(
                div()
                    .max_w(px(440.))
                    .text_center()
                    .text_size(px(13.5))
                    .text_color(c(p.muted))
                    .child("One native chat for Twitch, Kick and YouTube. Add a streamer and PeepoChat will find their other channels and merge them into a single chat."),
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
        let compact_sidebar = !config::config().read().settings.sidebar_expanded || width < NARROW_WINDOW;
        let sidebar_w = if compact_sidebar { l.sidebar_compact_width } else { l.sidebar_width };
        let n = self.panes.len().max(1);
        let total_weight: f32 = self.panes.iter().map(|(pn, _)| pn.read(cx).weight).sum::<f32>().max(0.01);
        let row_w = width - sidebar_w - 5.0 * (n as f32 - 1.0);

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
            pane.update(cx, |pn, _| {
                pn.room_ix = room_ix;
                pn.compact = row_w * pn.weight / total_weight < NARROW_PANE;
                pn.focused = i == focused;
                pn.closable = n > 1;
                pn.multi = n > 1;
                pn.choices = choices;
            });
        }

        let titlebar = self.render_titlebar(cx);
        let sidebar = self.render_sidebar(compact_sidebar, cx);
        let main: AnyElement = if self.rooms.is_empty() && n == 1 {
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
            for (i, (pane, _)) in self.panes.iter().enumerate() {
                if i > 0 {
                    row = row.child(
                        div()
                            .id(("divider", i))
                            .group("divider")
                            .flex()
                            .justify_center()
                            .w(px(5.))
                            .h_full()
                            .flex_none()
                            .bg(c(p.bg))
                            .cursor_col_resize()
                            .child(div().w(px(1.)).h_full().bg(c(p.border)).group_hover("divider", |s| s.w(px(3.)).bg(c(p.accent))))
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Drag to resize · double-click to make all splits equal".into()), cx))
                                .on_click(cx.listener(|this, ev: &gpui_kit::ClickEvent, _, cx| {
                                    if ev.click_count() >= 2 {
                                        this.reset_widths(cx);
                                    }
                                }))
                                .on_drag(DividerDrag(i - 1), |_, _, _, cx| {
                                    RESIZING.store(true, std::sync::atomic::Ordering::Relaxed);
                                    cx.new(|_| NoPreview)
                                }),
                    );
                }
                let w = pane.read(cx).weight;
                row = row.child(div().flex().h_full().min_w_0().flex_grow(w).flex_shrink(1.).flex_basis(px(0.)).child(pane.clone()));
            }
            row.into_any_element()
        };

        let mut root = div()
            .id("workspace")
            .size_full()
            .flex()
            .flex_col()
            .bg(c(p.bg))
            .text_color(c(p.text))
            .text_size(px(l.ui_font_size))
            .font_family(SharedString::from(t.fonts.ui.clone()))
            .capture_any_mouse_up(cx.listener(|this, _, _, cx| {
                if RESIZING.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    this.persist(cx);
                    cx.notify();
                }
            }))
            .child(titlebar)
            .child(div().flex().flex_1().min_h_0().child(sidebar).child(main));

        if let Some(menu) = self.render_menu(cx) {
            root = root.child(menu);
        }
        if let Some((dialog, _)) = &self.add_dialog {
            root = root.child(modal_backdrop(dialog.clone().into_any_element()));
        }
        if let Some((panel, _)) = &self.settings {
            root = root.child(modal_backdrop(panel.clone().into_any_element()));
        }
        root
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideMenu {
    Filter,
    Account,
}

fn modal_backdrop(child: AnyElement) -> impl IntoElement {
    deferred(
        div()
            .id("modal-backdrop")
            .absolute()
            .inset_0()
            .bg(c(0x00000099))
            .flex()
            .items_center()
            .justify_center()
            .p_2()
            .occlude()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(child),
    )
    .with_priority(1)
}

pub fn compact_number(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=999_999 => format!("{:.1}K", n as f64 / 1_000.0).replace(".0K", "K"),
        _ => format!("{:.1}M", n as f64 / 1_000_000.0).replace(".0M", "M"),
    }
}
