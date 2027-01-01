//! The moderator panel of a chat: modes, unban requests, held messages and nuke, for the channels you moderate in it.
//!
//! Every platform shows only what its API allows (see `platforms::moderation`); the rest is a button to its own site.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::Sizable;
use gpui_kit::{
    AnyElement, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription,
    Task, WeakEntity, Window, div, prelude::*, px,
};

use crate::model::{ChannelKey, Platform};
use crate::platforms::eventsub::{AutomodStatus, automod_action, automod_status};
use crate::platforms::moderation::{self, Mode, Nuke, UnbanRequest};
use crate::platforms::users::{ModAction, short_duration};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, icon, icon_button, pill, platform_glyph};

const WIDTH: f32 = 320.;
/// How far back a nuke can look, in seconds.
const BACK: [u64; 4] = [30, 60, 300, 900];

/// A button that has to be pressed twice, because what it does can't be undone.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sure {
    Nuke,
    Clear,
}

enum Requests {
    Loading,
    Loaded(Vec<UnbanRequest>),
    Failed(String),
}

pub enum ModPanelEvent {
    /// The sign-in is from before the app asked for a permission the panel needs.
    SignInAgain(Platform),
}

impl gpui_kit::EventEmitter<ModPanelEvent> for ModPanel {}

pub struct ModPanel {
    room: WeakEntity<Room>,
    /// The channel being moderated.
    channel: ChannelKey,
    phrase: Entity<InputState>,
    nuke: Nuke,
    action: ModAction,
    sure: Option<Sure>,
    requests: HashMap<ChannelKey, Requests>,
    /// Unban requests being answered.
    busy: Vec<String>,
    _subs: Vec<Subscription>,
    _poll: Option<Task<()>>,
}

impl ModPanel {
    /// None if you moderate no channel in this chat.
    pub fn open(room: &Entity<Room>, phrase: &str, window: &mut Window, cx: &mut gpui_kit::App) -> Option<Entity<ModPanel>> {
        let channel = {
            let r = room.read(cx);
            let mine: Vec<ChannelKey> = r.moderated().iter().map(|c| c.key.clone()).collect();
            mine.iter().find(|k| Some(k.platform) == r.send_platform).or(mine.first()).cloned()?
        };
        let weak = room.downgrade();
        let phrase = phrase.to_string();
        Some(cx.new(|cx| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder("Word or phrase").default_value(phrase.clone()));
            let subs = vec![
                cx.subscribe(&input, |this: &mut Self, input, ev: &InputEvent, cx| {
                    if matches!(ev, InputEvent::Change) {
                        this.nuke.phrase = input.read(cx).value().to_string();
                        this.sure = None;
                        cx.notify();
                    }
                }),
                // New messages change what a nuke hits, and who it's about to hit is never pressed blind.
                cx.observe_in(room, window, |_, _, _, cx| cx.notify()),
            ];
            let mut this = Self {
                room: weak,
                channel: channel.clone(),
                phrase: input,
                nuke: Nuke { phrase, regex: false, back: 300 },
                action: ModAction::Timeout(600),
                sure: None,
                requests: HashMap::new(),
                busy: Vec::new(),
                _subs: subs,
                _poll: None,
            };
            this.pick(channel, cx);
            this
        }))
    }

    pub fn focus(&self, cx: &gpui_kit::App) -> FocusHandle {
        self.phrase.read(cx).focus_handle(cx)
    }

    fn pick(&mut self, channel: ChannelKey, cx: &mut Context<Self>) {
        self.channel = channel.clone();
        self.sure = None;
        self._poll = (channel.platform == Platform::Twitch).then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    let key = channel.clone();
                    let both = crate::rt::run(async move { Ok(futures::join!(moderation::shield(&key), moderation::unban_requests(&key))) }).await;
                    let (shield, requests) = both.unwrap_or_else(|err| (Err(anyhow::anyhow!("unknown")), Err(err)));
                    let res = this.update(cx, |this, cx| {
                        if let (Ok(on), Some(ch)) = (shield, this.state(cx)) {
                            ch.modes.write().shield = on;
                        }
                        let requests = match requests {
                            Ok(list) => Requests::Loaded(list),
                            Err(err) => Requests::Failed(format!("{err:#}")),
                        };
                        this.requests.insert(channel.clone(), requests);
                        cx.notify();
                    });
                    if res.is_err() {
                        return;
                    }
                    cx.background_executor().timer(Duration::from_secs(30)).await;
                }
            })
        });
        if channel_wants_loading(&self.channel) {
            self.requests.entry(self.channel.clone()).or_insert(Requests::Loading);
        }
        cx.notify();
    }

    fn state(&self, cx: &gpui_kit::App) -> Option<std::sync::Arc<crate::channel::ChannelState>> {
        self.room.upgrade()?.read(cx).channels.iter().find(|c| c.key == self.channel).cloned()
    }

    /// The first press of a dangerous button arms it; true on the second.
    fn sure(&mut self, what: Sure, cx: &mut Context<Self>) -> bool {
        let go = self.sure == Some(what);
        self.sure = (!go).then_some(what);
        cx.notify();
        go
    }

    fn answer(&mut self, req: UnbanRequest, approve: bool, cx: &mut Context<Self>) {
        if self.busy.contains(&req.id) {
            return;
        }
        self.busy.push(req.id.clone());
        let key = self.channel.clone();
        let Ok(answer) = self.room.update(cx, |r, cx| r.answer_unban(&key, &req, approve, cx)) else { return };
        cx.spawn(async move |this, cx| {
            let done = answer.await.is_ok();
            let _ = this.update(cx, |this, cx| {
                this.busy.retain(|b| *b != req.id);
                if let (true, Some(Requests::Loaded(list))) = (done, this.requests.get_mut(&key)) {
                    list.retain(|r| r.id != req.id);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn render_modes(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !moderation::shows_modes(self.channel.platform) {
            return None;
        }
        let p = pal();
        let state = self.state(cx)?;
        let modes = state.modes.read().clone();
        let can_set = moderation::sets_modes(self.channel.platform);
        let shown = Mode::ALL.into_iter().filter(|m| can_set || !matches!(m, Mode::Unique | Mode::Shield));
        let mut row = div().flex().gap_1();
        for mode in shown {
            let on = modes.get(mode);
            let tip = match on.filter(|_| !mode.lengths().is_empty()) {
                Some(n) => format!("{}: {}", mode.label(), mode.length(n)),
                None => mode.label().to_string(),
            };
            let tip = format!("{tip}\n{}", mode.about());
            let active = if mode == Mode::Shield { p.danger } else { p.accent };
            let room = self.room.clone();
            let key = self.channel.clone();
            row = row.child(
                div()
                    .id(mode.label())
                    .flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .h(px(32.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(c(if on.is_some() { active } else { p.border_soft }))
                    .bg(c(if on.is_some() { p.accent_soft } else { p.bg }))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                    .when(can_set, |d| {
                        d.cursor_pointer().hover(|s| s.border_color(c(p.accent))).on_click(move |_, _, cx| {
                            // Slow and followers only start at a common length; the row below changes it.
                            let to = on.is_none().then_some(match mode {
                                Mode::Slow => 30,
                                Mode::Followers => 10,
                                _ => 0,
                            });
                            let _ = room.update(cx, |r, cx| r.set_mode(&key, mode, to, cx));
                        })
                    })
                    .when(!can_set && on.is_none(), |d| d.opacity(0.5))
                    .child(icon(mode.icon(), 15., if on.is_some() { active } else { p.muted })),
            );
        }
        let mut out = div().flex().flex_col().gap_1p5().child(row);
        if can_set {
            for mode in [Mode::Slow, Mode::Followers] {
                let Some(now) = modes.get(mode) else { continue };
                let about = if mode == Mode::Slow { "Time between messages" } else { "How long they must have followed" };
                let mut lengths = div().flex().items_center().gap_1().child(hint(mode.icon(), about));
                for n in mode.lengths() {
                    let (room, key) = (self.room.clone(), self.channel.clone());
                    lengths = lengths.child(pill((mode.label(), *n as usize), mode.length(*n), now == *n).px(px(7.)).on_click(move |_, _, cx| {
                        let _ = room.update(cx, |r, cx| r.set_mode(&key, mode, Some(*n), cx));
                    }));
                }
                out = out.child(lengths);
            }
        }
        Some(out.into_any_element())
    }

    fn render_nuke(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let room = self.room.upgrade();
        let hits = room.as_ref().map(|r| r.read(cx).nuke_hits(&self.nuke, &self.channel)).unwrap_or_default();
        let people = moderation::people(&hits);
        let bad = matches!(self.nuke.matcher(), Some(Err(_)));
        // YouTube only lets apps act on people, not on single messages.
        let actions: Vec<(ModAction, &'static str)> = [(ModAction::Delete(String::new()), "Delete"), (ModAction::Timeout(60), "1m"), (ModAction::Timeout(600), "10m"), (ModAction::Timeout(3600), "1h"), (ModAction::Ban, "Ban")]
            .into_iter()
            .filter(|(a, _)| self.channel.platform != Platform::YouTube || !matches!(a, ModAction::Delete(_)))
            .collect();
        let choice = |n: usize| div().flex().items_center().gap_1().child(if n == 0 { hint("clock", "How far back to look") } else { hint("gavel", "What happens to them") });
        let mut back = choice(0);
        for secs in BACK {
            back = back.child(pill(("nuke-back", secs as usize), short_duration(secs), self.nuke.back == secs).on_click(cx.listener(move |this, _, _, cx| {
                this.nuke.back = secs;
                this.sure = None;
                cx.notify();
            })));
        }
        let mut what = choice(1);
        for (i, (action, label)) in actions.into_iter().enumerate() {
            let on = std::mem::discriminant(&self.action) == std::mem::discriminant(&action) && (matches!(action, ModAction::Delete(_)) || self.action == action);
            what = what.child(pill(("nuke-do", i), label, on).on_click(cx.listener(move |this, _, _, cx| {
                this.action = action.clone();
                this.sure = None;
                cx.notify();
            })));
        }
        let deleting = matches!(self.action, ModAction::Delete(_));
        let count = if deleting { hits.len() } else { people.len() };
        let armed = self.sure == Some(Sure::Nuke) && count > 0;
        let verb = match &self.action {
            _ if count == 0 => if self.nuke.phrase.trim().is_empty() { "Nuke" } else { "No matches" }.to_string(),
            ModAction::Delete(_) => format!("Delete {count} message{}", if count == 1 { "" } else { "s" }),
            ModAction::Timeout(s) => format!("Time out {count} for {}", short_duration(*s)),
            _ => format!("Ban {count}"),
        };
        let mut preview = div().flex().flex_col().gap(px(1.));
        for m in people.iter().rev().take(4) {
            let who = m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default();
            preview = preview.child(div().truncate().text_size(px(11.5)).text_color(c(p.muted)).child(format!("{who}: {}", m.plain_text)));
        }
        div()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(heading("Nuke").id("nuke-heading").tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Act on everyone who said something".into()), cx)))
            .child(
                div().flex().items_center().gap_1().child(div().flex_1().min_w_0().child(Input::new(&self.phrase).small())).child(
                    icon_button("nuke-regex", "regex", 14.)
                        .when(self.nuke.regex, |d| d.bg(c(p.accent_soft)))
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Regex".into()), cx))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.nuke.regex = !this.nuke.regex;
                            this.sure = None;
                            cx.notify();
                        })),
                ),
            )
            .child(back)
            .child(what)
            .when(bad, |d| d.child(div().text_size(px(11.5)).text_color(c(p.danger)).child("Invalid regex")))
            .when(!people.is_empty(), |d| d.child(preview))
            .child(danger("nuke-go", "bomb", if armed { format!("{verb}?") } else { verb }, armed, count > 0).when(count > 0, |d| {
                d.on_click(cx.listener(|this, _, _, cx| {
                    if !this.sure(Sure::Nuke, cx) {
                        return;
                    }
                    let (nuke, key, action) = (this.nuke.clone(), this.channel.clone(), this.action.clone());
                    let _ = this.room.update(cx, |r, cx| r.nuke(&nuke, &key, action, cx));
                }))
            }))
            .into_any_element()
    }

    fn render_requests(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let requests = self.requests.get(&self.channel)?;
        let line = |text: String, color: u32| div().text_size(px(12.)).text_color(c(color)).child(text).into_any_element();
        let body = match requests {
            Requests::Loading => line("…".into(), p.muted),
            Requests::Failed(err) if err.to_lowercase().contains("missing scope") => div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(line("Needs a new permission".into(), p.muted))
                .child(crate::ui::widgets::button("scope-sign-in", "Sign in again", true).flex_none().on_click(cx.listener(|this, _, _, cx| cx.emit(ModPanelEvent::SignInAgain(this.channel.platform)))))
                .into_any_element(),
            Requests::Failed(err) => line(err.clone(), p.danger),
            Requests::Loaded(list) if list.is_empty() => line("None".into(), p.muted),
            Requests::Loaded(list) => div()
                .id("unban-list")
                .flex()
                .flex_col()
                .gap_1()
                .max_h(px(200.))
                .overflow_y_scroll()
                .children(list.iter().enumerate().map(|(i, r)| {
                    let busy = self.busy.contains(&r.id);
                    let (yes, no) = (r.clone(), r.clone());
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .p_1p5()
                        .rounded(px(6.))
                        .bg(c(p.bg))
                        .when(busy, |d| d.opacity(0.5))
                        .child(
                            div()
                                .id(("unban-who", i))
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.8))
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Their messages in this chat".into()), cx))
                                .on_click({
                                    let (room, channel, list) = (self.room.clone(), self.channel.clone(), list.clone());
                                    move |ev: &gpui_kit::ClickEvent, window, cx| crate::ui::usercard::open_unban_requests(room.clone(), channel.clone(), list.clone(), i, window, ev.position(), cx)
                                })
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_baseline()
                                        .gap_1p5()
                                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).child(r.name.clone()))
                                        .children(r.at.map(|at| div().text_size(px(11.)).text_color(c(p.faint)).child(at.format("%-d %b").to_string()))),
                                )
                                .child(div().text_size(px(12.)).text_color(c(p.text_dim)).child(r.text.clone())),
                        )
                        .child(
                            icon_button(("unban-yes", i), "check", 15.)
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Unban".into()), cx))
                                .on_click(cx.listener(move |this, _, _, cx| this.answer(yes.clone(), true, cx))),
                        )
                        .child(
                            icon_button(("unban-no", i), "x", 15.)
                                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Deny".into()), cx))
                                .on_click(cx.listener(move |this, _, _, cx| this.answer(no.clone(), false, cx))),
                        )
                }))
                .into_any_element(),
        };
        Some(div().flex().flex_col().gap_1p5().child(heading("Unban requests")).child(body).into_any_element())
    }

    /// Messages AutoMod is holding, which scroll away in a busy chat.
    fn render_held(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal();
        let room = self.room.upgrade()?;
        let held: Vec<(String, String, String)> = room
            .read(cx)
            .messages
            .iter()
            .filter(|m| m.channel == self.channel)
            .filter_map(|m| {
                let id = m.id.strip_prefix("automod:")?;
                (automod_status(id) == Some(AutomodStatus::Pending)).then(|| (id.to_string(), m.author.as_ref().map(|a| a.display_name.to_string()).unwrap_or_default(), m.plain_text.clone()))
            })
            .collect();
        if held.is_empty() {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(heading("Held by AutoMod"))
                .children(held.into_iter().rev().take(5).enumerate().map(|(i, (id, who, text))| {
                    let (yes, no) = (id.clone(), id);
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(c(p.text_dim)).child(format!("{who}: {text}")))
                        .child(icon_button(("held-yes", i), "check", 15.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Allow".into()), cx)).on_click(move |_, _, _| automod_action(yes.clone(), true)))
                        .child(icon_button(("held-no", i), "x", 15.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Deny".into()), cx)).on_click(move |_, _, _| automod_action(no.clone(), false)))
                }))
                .into_any_element(),
        )
    }
}

fn channel_wants_loading(key: &ChannelKey) -> bool {
    key.platform == Platform::Twitch
}

/// An icon in front of a row of choices, saying what they are.
fn hint(icon_name: &'static str, tip: &'static str) -> gpui_kit::Stateful<gpui_kit::Div> {
    div().id(tip).flex_none().child(icon(icon_name, 13., pal().muted)).tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.into()), cx))
}

fn heading(text: &'static str) -> gpui_kit::Div {
    div().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(pal().muted)).child(text.to_uppercase())
}

fn danger(id: &'static str, icon_name: &'static str, label: String, armed: bool, enabled: bool) -> gpui_kit::Stateful<gpui_kit::Div> {
    let p = pal();
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .h(px(30.))
        .rounded(px(7.))
        .border_1()
        .border_color(c(p.danger))
        .text_size(px(12.5))
        .when(armed, |d| d.bg(c(p.danger)).text_color(c(0xFFFFFFFF)))
        .when(!armed, |d| d.text_color(c(p.danger)))
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.opacity(0.85)))
        .when(!enabled, |d| d.opacity(0.4))
        .child(icon(icon_name, 14., if armed { 0xFFFFFFFF } else { p.danger }))
        .child(label)
}

impl Render for ModPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let channels = self.room.upgrade().map(|r| r.read(cx).moderated()).unwrap_or_default();
        let info = channels.iter().find(|ch| ch.key == self.channel).map(|ch| ch.info());
        let mut head = div().flex().items_center().gap_1();
        for (i, ch) in channels.iter().enumerate() {
            let (key, on, name) = (ch.key.clone(), ch.key == self.channel, ch.info().display_name);
            head = head.child(
                div()
                    .id(("mod-channel", i))
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .px_1p5()
                    .py_1()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(on && channels.len() > 1, |d| d.bg(c(p.accent_soft)))
                    .when(!on, |d| {
                        let tip: gpui_kit::SharedString = format!("Moderate {name}").into();
                        d.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone()), cx))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.pick(key.clone(), cx)))
                    .child(platform_glyph(ch.key.platform, 14.))
                    .when(on, |d| d.child(div().max_w(px(130.)).truncate().text_size(px(13.)).font_weight(FontWeight::BOLD).child(name))),
            );
        }
        head = head.child(div().flex_1());
        if self.channel.platform == Platform::Twitch {
            let armed = self.sure == Some(Sure::Clear);
            head = head.child(
                icon_button("mod-clear", "eraser", 15.)
                    .when(armed, |d| d.bg(c(p.danger)))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(if armed { "Press again to clear".into() } else { "Clear chat for everyone".into() }), cx))
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.sure(Sure::Clear, cx) {
                            let key = this.channel.clone();
                            let _ = this.room.update(cx, |r, cx| r.clear_for_everyone(&key, cx));
                        }
                    })),
            );
        }
        if let Some(info) = info {
            let label = format!("Moderate on {}", self.channel.platform.label());
            head = head.child(
                icon_button("mod-site", "external-link", 15.).tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(label.clone().into()), cx)).on_click(move |_, _, _| {
                    crate::rt::open_url(&moderation::dashboard(&info));
                }),
            );
        }
        div()
            .id("mod-panel")
            .occlude()
            .w(px(WIDTH))
            .flex()
            .flex_col()
            .gap_3()
            .p_3()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius + 4.))
            .shadow_lg()
            .text_color(c(p.text))
            .child(head)
            .children(self.render_modes(cx))
            .children(self.render_held(cx))
            .children(self.render_requests(cx))
            .child(self.render_nuke(cx))
    }
}
