//! Your channel points in a chat, and the rewards to spend them on.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Task, WeakEntity, Window, div,
    prelude::*, px,
};

use crate::channel::ChannelState;
use crate::model::Platform;
use crate::points::{self, Kind, Login, Reward, Shop};
use crate::ui::compact_number;
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, button, icon, icon_button};

const WIDTH: f32 = 312.;
const TILE: f32 = 88.;

enum State {
    Loading,
    Loaded(Shop),
    Failed(String),
}

pub struct PointsPanel {
    room: WeakEntity<Room>,
    channel: Arc<ChannelState>,
    state: State,
    /// The reward you're about to redeem, and its message.
    picked: Option<Reward>,
    text: Entity<InputState>,
    redeeming: bool,
    /// Why the last one didn't work.
    error: Option<String>,
    /// Whether the sign-in was there when the rewards were last asked for.
    asked: bool,
    _sub: Subscription,
    _task: Option<Task<()>>,
}

/// The channel whose points a chat is about.
pub fn channel_of(room: &Room) -> Option<Arc<ChannelState>> {
    room.channels.iter().find(|c| c.key.platform == Platform::Twitch).cloned()
}

fn grouped(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(d);
    }
    out
}

impl PointsPanel {
    pub fn open(room: &Entity<Room>, window: &mut Window, cx: &mut App) -> Option<Entity<Self>> {
        let channel = channel_of(room.read(cx))?;
        let weak = room.downgrade();
        Some(cx.new(|cx| {
            let text = cx.new(|cx| InputState::new(window, cx).placeholder("Your message"));
            let sub = cx.subscribe_in(&text, window, |this: &mut Self, _, ev: &InputEvent, _, cx| match ev {
                InputEvent::PressEnter { .. } => this.redeem(cx),
                InputEvent::Change => cx.notify(),
                _ => {}
            });
            Self { room: weak, channel, state: State::Loading, picked: None, text, redeeming: false, error: None, asked: false, _sub: sub, _task: None }
        }))
    }

    pub fn focus(&self, cx: &App) -> FocusHandle {
        self.text.read(cx).focus_handle(cx)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let id = self.channel.key.id.clone();
        self._task = Some(cx.spawn(async move |this, cx| {
            let res = crate::rt::run(async move { points::load(&id).await }).await;
            let _ = this.update(cx, |this, cx| {
                this.state = match res {
                    Ok(shop) => State::Loaded(shop),
                    Err(err) => State::Failed(format!("{err:#}")),
                };
                cx.notify();
            });
        }));
    }

    fn pick(&mut self, reward: Option<Reward>, window: &mut Window, cx: &mut Context<Self>) {
        self.error = None;
        self.text.update(cx, |t, cx| {
            t.set_value("", window, cx);
            t.focus(window, cx);
        });
        self.picked = reward;
        cx.notify();
    }

    /// The balance, once it's known.
    fn balance(&self) -> Option<u64> {
        points::balance(&self.channel.key.id)
    }

    /// Why the picked reward can't be redeemed as it is.
    fn stopped(&self, r: &Reward, cx: &App) -> Option<String> {
        if let Some(why) = self.closed(r) {
            return Some(why);
        }
        (r.needs_text && self.text.read(cx).value().trim().is_empty()).then(|| "Write a message first".into())
    }

    fn closed(&self, r: &Reward) -> Option<String> {
        if let Some(why) = r.closed {
            return Some(why.into());
        }
        let short = r.cost.saturating_sub(self.balance()?);
        (short > 0).then(|| format!("{} more to go", grouped(short)))
    }

    fn redeem(&mut self, cx: &mut Context<Self>) {
        let Some(r) = self.picked.clone() else { return };
        if self.redeeming || self.stopped(&r, cx).is_some() {
            return;
        }
        self.redeeming = true;
        self.error = None;
        let (id, text, room) = (self.channel.key.id.clone(), self.text.read(cx).value().trim().to_string(), self.room.clone());
        // Kept going if the panel closes: the points are spent either way, so the chat says how it went.
        cx.spawn(async move |this, cx| {
            let shop_of = id.clone();
            let res = crate::rt::run(async move { points::redeem(&id, &r, &text).await }).await;
            let failed = res.as_ref().err().map(|e| format!("{e:#}"));
            let open = this
                .update(cx, |this, cx| {
                    this.redeeming = false;
                    this.error = failed.clone();
                    if failed.is_none() {
                        this.picked = None;
                    }
                    this.load(cx);
                    cx.notify();
                })
                .is_ok();
            let _ = room.update(cx, |room, cx| match (res, failed) {
                (Ok(done), _) => room.note(done, cx),
                (_, Some(err)) if !open => room.note(format!("Couldn't redeem: {err}"), cx),
                _ => {}
            });
            if !open {
                crate::rt::spawn(async move {
                    let _ = points::refresh_balance(&shop_of).await;
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn open_twitch(&self) {
        crate::rt::open_url(&format!("https://www.twitch.tv/popout/{}/chat", self.channel.info().login));
    }

    fn render_connect(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let say = |text: String, color: u32| div().text_size(px(12.5)).text_color(c(color)).child(text);
        let body = div().flex().flex_col().gap_2().p_1();
        match points::login() {
            Login::Code { code, url } => {
                let copy = code.clone();
                body.child(say("Approve this code on Twitch. It names Twitch's TV app.".into(), p.text_dim))
                    .child(
                        div()
                            .id("points-code")
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap_2()
                            .py_2()
                            .rounded(px(6.))
                            .bg(c(p.bg))
                            .cursor_pointer()
                            .text_size(px(20.))
                            .font_weight(FontWeight::BOLD)
                            .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Copy".into()), cx))
                            .on_click(move |_, _, cx| cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(copy.clone())))
                            .child(code)
                            .child(icon("copy", 13., p.faint)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("points-open", "Open Twitch", true).on_click(move |_, _, _| {
                                crate::rt::open_url(&url);
                            }))
                            .child(button("points-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| {
                                points::cancel_login();
                                cx.notify();
                            }))),
                    )
            }
            Login::Starting => body.child(say("Getting a code…".into(), p.muted)),
            login => body
                .child(say("Twitch has no way for other apps to use channel points, so this signs in as Twitch's TV app. Twitch doesn't support that, and the sign-in can do more than spend points.".into(), p.text_dim))
                .when_some(if let Login::Failed(why) = login { Some(why) } else { None }, |d, why| d.child(say(why, p.danger)))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(button("points-connect", "Connect", true).on_click(cx.listener(|_, _, _, cx| {
                            points::start_login();
                            cx.notify();
                        })))
                        .child(button("points-twitch", "Use Twitch's page", false).on_click(cx.listener(|this, _, _, _| this.open_twitch()))),
                ),
        }
        .into_any_element()
    }

    fn render_picture(r: &Reward, size: f32) -> AnyElement {
        div()
            .flex_none()
            .size(px(size))
            .rounded(px(7.))
            .bg(c(r.color))
            .flex()
            .items_center()
            .justify_center()
            // Room for the price.
            .when(size >= TILE, |d| d.pb(px(16.)))
            .child(match &r.image {
                Some(url) => crate::images::remote_image(url.clone(), size * 0.5, size * 0.5, 0.).into_any_element(),
                None => icon("gift", size * 0.4, 0xFFFFFFFF).into_any_element(),
            })
            .into_any_element()
    }

    fn render_rewards(&self, shop: &Shop, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        if shop.rewards.is_empty() {
            return div().p_1().text_size(px(12.5)).text_color(c(p.muted)).child("No rewards here").into_any_element();
        }
        div()
            .id("points-rewards")
            .flex()
            .flex_wrap()
            .gap(px(8.))
            .max_h(px(360.))
            .overflow_y_scroll()
            .children(shop.rewards.iter().enumerate().map(|(i, r)| {
                let closed = self.closed(r);
                let elsewhere = r.kind == Kind::Elsewhere;
                let tip = match &closed {
                    Some(why) => format!("{}\n{why}", r.title),
                    None if elsewhere => format!("{}\nOn Twitch's page", r.title),
                    None => r.title.clone(),
                };
                let pick = r.clone();
                div()
                    .id(("points-reward", i))
                    .w(px(TILE))
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(closed.is_some(), |d| d.opacity(0.4))
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.85))
                    .tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(tip.clone().into()), cx))
                    .on_click(cx.listener(move |this, _, window, cx| if elsewhere { this.open_twitch() } else { this.pick(Some(pick.clone()), window, cx) }))
                    .child(
                        div().relative().child(Self::render_picture(r, TILE)).child(
                            div().absolute().bottom(px(5.)).left_0().right_0().flex().justify_center().child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .px(px(6.))
                                    .py(px(1.))
                                    .rounded_full()
                                    .bg(c(0x000000B0))
                                    .text_color(c(0xFFFFFFFF))
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(compact_number(r.cost))
                                    .when(elsewhere, |d| d.child(icon("external-link", 10., 0xFFFFFFFF))),
                            ),
                        ),
                    )
                    .child(div().text_size(px(11.5)).line_height(px(14.)).text_center().text_color(c(p.text_dim)).line_clamp(2).child(r.title.clone()))
            }))
            .into_any_element()
    }

    fn render_picked(&self, r: &Reward, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let stopped = self.stopped(r, cx);
        let label = if self.redeeming { "Redeeming…".to_string() } else { format!("Redeem for {}", grouped(r.cost)) };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(Self::render_picture(r, 48.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(r.title.clone()))
                            .when(!r.prompt.is_empty(), |d| d.child(div().text_size(px(12.)).text_color(c(p.muted)).line_clamp(6).child(r.prompt.clone()))),
                    ),
            )
            .when(r.needs_text, |d| d.child(Input::new(&self.text)))
            .when_some(self.error.clone(), |d, why| d.child(div().text_size(px(12.)).text_color(c(p.danger)).child(why)))
            .child(
                button("points-redeem", label, true)
                    .justify_center()
                    .when(stopped.is_some() || self.redeeming, |d| d.opacity(0.45))
                    .when_some(stopped, |d, why| d.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(why.clone().into()), cx)))
                    .on_click(cx.listener(|this, _, _, cx| this.redeem(cx))),
            )
            .into_any_element()
    }
}

impl Render for PointsPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let connected = points::connected();
        if connected != self.asked {
            self.asked = connected;
            self.state = State::Loading;
            self.picked = None;
            if connected {
                self.load(cx);
            }
        }
        let shop = if let State::Loaded(shop) = &self.state { Some(shop) } else { None };
        let name = self.channel.info().display_name;
        let mut head = div().flex().items_center().gap_2();
        head = match &self.picked {
            Some(_) => head.child(icon_button("points-back", "arrow-left", 15.).on_click(cx.listener(|this, _, window, cx| this.pick(None, window, cx)))),
            None => head.child(match shop.and_then(|s| s.icon.clone()) {
                Some(url) => crate::images::remote_image(url, 18., 18., 0.).into_any_element(),
                None => icon("coins", 16., p.accent).into_any_element(),
            }),
        };
        head = head.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(14.))
                .font_weight(FontWeight::BOLD)
                .child(match self.balance().filter(|_| connected) {
                    Some(n) => format!("{} {}", grouped(n), shop.and_then(|s| s.name.clone()).unwrap_or_else(|| "points".into())),
                    None => format!("{name}'s channel points"),
                }),
        );
        if connected {
            head = head
                .child(icon_button("points-site", "external-link", 14.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Redeem on Twitch".into()), cx)).on_click(cx.listener(|this, _, _, _| this.open_twitch())))
                .child(icon_button("points-off", "unplug", 14.).tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Disconnect channel points".into()), cx)).on_click(cx.listener(|_, _, _, cx| {
                    if let Some(a) = crate::config::account(Platform::Twitch) {
                        points::disconnect(&a.user_id);
                    }
                    cx.notify();
                })));
        }
        let body = match (&self.state, &self.picked) {
            _ if !connected => self.render_connect(cx),
            (_, Some(r)) => self.render_picked(&r.clone(), cx),
            (State::Loading, _) => div().p_1().text_size(px(12.5)).text_color(c(p.muted)).child("…").into_any_element(),
            (State::Failed(why), _) => div().p_1().text_size(px(12.5)).text_color(c(p.danger)).child(why.clone()).into_any_element(),
            (State::Loaded(shop), _) => self.render_rewards(shop, cx),
        };
        div()
            .id("points-panel")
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
            .child(body)
    }
}

#[test]
fn groups_digits() {
    assert_eq!([grouped(5), grouped(1000), grouped(689258), grouped(1234567)], ["5", "1,000", "689,258", "1,234,567"]);
}
