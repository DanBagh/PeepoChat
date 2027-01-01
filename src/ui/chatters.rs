//! Who's in a chat. Twitch has a full list (see `crate::chatters`); elsewhere it's whoever has written since the chat was opened.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::Sizable;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    App, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, div, prelude::*, px,
};

use crate::chatters::Chatters;
use crate::model::{Author, ChannelKey, Platform};
use crate::platforms::users::Role;
use crate::ui::compact_number;
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, icon, platform_glyph};

const WIDTH: f32 = 280.;
const ROW: f32 = 26.;

enum List {
    Loading,
    Full(Arc<Chatters>),
    /// Only those who have written.
    Seen,
}

pub struct ChattersPanel {
    room: WeakEntity<Room>,
    channel: ChannelKey,
    search: Entity<InputState>,
    list: List,
    /// Everyone seen writing in the channel, by login.
    seen: HashMap<String, Author>,
    rows: Rc<Vec<Row>>,
    total: u64,
    _subs: Vec<Subscription>,
    _task: Option<Task<()>>,
}

enum Row {
    Group(&'static str, usize),
    Person(SharedString, Option<gpui_kit::Rgba>),
}

impl ChattersPanel {
    pub fn open(room: &Entity<Room>, window: &mut Window, cx: &mut App) -> Option<Entity<ChattersPanel>> {
        let first = room.read(cx).primary()?.key.clone();
        let weak = room.downgrade();
        Some(cx.new(|cx| {
            let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
            let subs = vec![cx.subscribe(&search, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.build(cx);
                }
            })];
            let mut this = Self { room: weak, channel: first.clone(), search, list: List::Seen, seen: HashMap::new(), rows: Default::default(), total: 0, _subs: subs, _task: None };
            this.pick(first, cx);
            this
        }))
    }

    pub fn focus(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }

    fn pick(&mut self, channel: ChannelKey, cx: &mut Context<Self>) {
        self.channel = channel;
        self._task = None;
        self.list = List::Seen;
        self.seen.clear();
        if let Some(room) = self.room.upgrade() {
            let room = room.read(cx);
            for a in room.messages.iter().rev().filter(|m| m.channel == self.channel).filter_map(|m| m.author.as_ref()).filter(|a| !a.login.is_empty()) {
                self.seen.entry(a.login.clone()).or_insert_with(|| a.clone());
            }
            let login = room.channels.iter().find(|c| c.key == self.channel).map(|c| c.info().login).filter(|_| self.channel.platform == Platform::Twitch);
            if let Some(login) = login {
                self.list = List::Loading;
                self._task = Some(cx.spawn(async move |this, cx| {
                    let list = crate::rt::run(async move { crate::chatters::twitch(&login).await }).await;
                    let _ = this.update(cx, |this, cx| {
                        this.list = match list {
                            Ok(list) if list.count > 0 => List::Full(list),
                            other => {
                                if let Err(err) = other {
                                    log::warn!("chatters: {err:#}");
                                }
                                List::Seen
                            }
                        };
                        this.build(cx);
                    });
                }));
            }
        }
        self.build(cx);
    }

    fn build(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let mut rows = Vec::new();
        let mut group = |name: &'static str, people: Vec<(SharedString, Option<gpui_kit::Rgba>)>| {
            if !people.is_empty() {
                rows.push(Row::Group(name, people.len()));
                rows.extend(people.into_iter().map(|(n, c)| Row::Person(n, c)));
            }
        };
        match &self.list {
            List::Full(list) => {
                self.total = list.count;
                // Some bots are listed as moderators too.
                let mut listed: HashSet<&str> = HashSet::new();
                for (name, logins) in list.groups() {
                    let people = logins
                        .iter()
                        .filter(|l| listed.insert(l) && (query.is_empty() || l.to_lowercase().contains(&query)))
                        .map(|l| match self.seen.get(l) {
                            Some(a) => (a.display_name.clone(), a.color),
                            None => (l.clone().into(), None),
                        });
                    group(name, people.collect());
                }
            }
            List::Loading => self.total = 0,
            List::Seen => {
                self.total = self.seen.len() as u64;
                let mut people: Vec<&Author> = self.seen.values().filter(|a| query.is_empty() || a.login.to_lowercase().contains(&query) || a.display_name.to_lowercase().contains(&query)).collect();
                people.sort_by_key(|a| a.display_name.to_lowercase());
                for (name, role) in [("Broadcaster", Role::Broadcaster), ("Staff", Role::Staff), ("Moderators", Role::Moderator), ("VIPs", Role::Vip), ("Chatters", Role::Viewer)] {
                    group(name, people.iter().filter(|a| Role::of(a) == role).map(|a| (a.display_name.clone(), a.color)).collect());
                }
            }
        }
        self.rows = Rc::new(rows);
        cx.notify();
    }
}

impl Render for ChattersPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let channels = self.room.upgrade().map(|r| r.read(cx).channels.clone()).unwrap_or_default();
        let mut head = div().flex().items_center().gap_1().px_1().child(icon("users", 14., p.accent)).child(div().text_size(px(13.)).font_weight(FontWeight::BOLD).child(match self.list {
            List::Loading => String::new(),
            _ => compact_number(self.total),
        }));
        // Say what the list is when it isn't everyone, and who it's from when it is.
        let about = match self.list {
            List::Full(_) => crate::chatters::SOURCE,
            List::Seen => "have chatted",
            List::Loading => "",
        };
        head = head.child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(c(p.faint)).child(about));
        if channels.len() > 1 {
            for (i, ch) in channels.iter().enumerate() {
                let (key, on, name) = (ch.key.clone(), ch.key == self.channel, SharedString::from(ch.info().display_name));
                head = head.child(
                    div()
                        .id(("chatters-channel", i))
                        .p_1()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .when(on, |d| d.bg(c(p.accent_soft)))
                        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(name.clone()), cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.pick(key.clone(), cx)))
                        .child(platform_glyph(ch.key.platform, 14.)),
                );
            }
        }
        let rows = self.rows.clone();
        let (room, platform) = (self.room.clone(), self.channel.platform);
        let n = rows.len();
        // As tall as what's in it, up to a limit.
        let height = (n as f32 * ROW).clamp(ROW * 3., 420.);
        let body = if n == 0 {
            let text = if matches!(self.list, List::Loading) { "Loading…" } else { "Nobody" };
            div().h(px(height)).flex().items_center().justify_center().text_size(px(12.5)).text_color(c(p.faint)).child(text).into_any_element()
        } else {
            gpui_kit::uniform_list("chatters", n, move |range, _, _| {
                range
                    .map(|i| match &rows[i] {
                        Row::Group(name, n) => div()
                            .h(px(ROW))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .px_2()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c(p.muted))
                            .child(*name)
                            .child(div().text_color(c(p.faint)).child(compact_number(*n as u64)))
                            .into_any_element(),
                        Row::Person(name, color) => {
                            let (room, name2) = (room.clone(), name.clone());
                            div()
                                .id(("chatter", i))
                                .h(px(ROW))
                                .flex()
                                .items_center()
                                .px_2()
                                .rounded(px(5.))
                                .cursor_pointer()
                                .text_size(px(13.))
                                .text_color(color.map_or(c(p.text_dim), |x| name_color(x).into()))
                                .hover(|s| s.bg(c(p.hover)))
                                .on_click(move |ev, window, cx| {
                                    let author = room.upgrade().map(|r| r.read(cx).find_author(&name2, platform)).unwrap_or_else(|| Author::named(platform, &name2));
                                    crate::ui::usercard::open_user_card(room.clone(), author, window, ev.position(), cx);
                                })
                                .child(div().truncate().child(name.clone()))
                                .into_any_element()
                        }
                    })
                    .collect()
            })
            .h(px(height))
            .into_any_element()
        };
        div()
            .id("chatters-panel")
            .occlude()
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius))
            .shadow_lg()
            .text_color(c(p.text))
            .child(head)
            .child(Input::new(&self.search).small().prefix(icon("search", 13., p.faint)))
            .child(body)
    }
}
