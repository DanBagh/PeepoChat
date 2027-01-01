//! "Add channel" dialog with cross-platform sister-channel detection.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{
    Context, Entity, EventEmitter, Focusable, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task,
    WeakEntity, Window, div, prelude::*, px,
};

use crate::model::{ChannelInfo, Platform};
use crate::platforms;
use crate::platforms::followed::{self, Followed};
use crate::sister::{SisterCandidate, SisterSource};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{button, icon, pill, platform_glyph};

pub enum AddChannelEvent {
    Cancel,
    /// `others` are the detected channels left unticked (offered later), or
    /// `None` if detection had not finished and should continue in the background.
    Open { channels: Vec<ChannelInfo>, others: Option<Vec<SisterCandidate>>, merge_into: Option<WeakEntity<Room>>, live_alert: bool },
}

enum Phase {
    Idle,
    Searching,
    Error(String),
    Found { main: ChannelInfo, sisters: Vec<(SisterCandidate, bool)>, detecting: bool },
}

pub struct AddChannel {
    input: Entity<InputState>,
    /// `None` = detect from URL, default Twitch.
    platform: Option<Platform>,
    phase: Phase,
    merge_into: Option<WeakEntity<Room>>,
    merge_name: Option<String>,
    /// Notify when the channel goes live.
    live_alert: bool,
    /// Channels you follow on Twitch; Err says why there are none.
    followed: Option<Result<Vec<Followed>, String>>,
    _follows: Task<()>,
    _sub: Subscription,
    _task: Option<Task<()>>,
}

impl EventEmitter<AddChannelEvent> for AddChannel {}

impl AddChannel {
    /// The name box, which takes the keyboard when the dialog opens.
    pub fn input_focus(&self, cx: &gpui_kit::App) -> gpui_kit::FocusHandle {
        self.input.focus_handle(cx)
    }

    pub fn new(merge_into: Option<WeakEntity<Room>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Channel name, @handle or link — e.g. xqc, kick.com/xqc"));
        let sub = cx.subscribe_in(&input, window, |this, _, ev: &InputEvent, _, cx| {
            if let InputEvent::PressEnter { .. } = ev {
                match &this.phase {
                    Phase::Found { .. } => this.confirm(cx),
                    _ => this.search(cx),
                }
            } else if matches!((ev, &this.phase), (InputEvent::Change, Phase::Idle | Phase::Error(_))) {
                // What's typed narrows down the followed channels.
                this.phase = Phase::Idle;
                cx.notify();
            }
        });
        input.focus_handle(cx).focus(window, cx);
        let merge_name = merge_into.as_ref().and_then(|w| w.upgrade()).map(|r| r.read(cx).name.clone());
        let follows = cx.spawn(async move |this, cx| {
            let list = crate::rt::run(followed::load()).await;
            let _ = this.update(cx, |this, cx| {
                this.followed = Some(list.map_err(|e| format!("{e:#}")));
                cx.notify();
            });
        });
        Self { input, platform: None, phase: Phase::Idle, merge_into, merge_name, live_alert: true, followed: followed::cached().map(Ok), _follows: follows, _sub: sub, _task: None }
    }

    pub fn prefill_and_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.input.update(cx, |input, cx| input.set_value(query.to_string(), window, cx));
        self.search(cx);
    }

    /// Channels you follow whose name has what's typed in it, live ones first.
    fn render_followed(&self, cx: &mut Context<Self>) -> Option<gpui_kit::AnyElement> {
        let p = pal();
        if self.platform.is_some_and(|p| p != Platform::Twitch) || crate::config::account(Platform::Twitch).is_none() {
            return None;
        }
        let list = match self.followed.as_ref()? {
            Ok(list) => list,
            Err(err) => return Some(div().text_size(px(12.)).text_color(c(p.muted)).child(err.clone()).into_any_element()),
        };
        let typed = self.input.read(cx).value().trim().to_lowercase();
        let shown: Vec<Followed> = list.iter().filter(|f| f.login.contains(&typed) || f.name.to_lowercase().contains(&typed)).cloned().collect();
        if shown.is_empty() {
            return None;
        }
        let n = shown.len();
        let weak = cx.entity().downgrade();
        let rows = gpui_kit::uniform_list("followed", n, move |range, _, _| {
            range
                .map(|i| {
                    let f = &shown[i];
                    let (weak, login) = (weak.clone(), f.login.clone());
                    div()
                        .id(("followed-row", i))
                        .flex()
                        .items_center()
                        .gap_2()
                        .h(px(34.))
                        .px_2()
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(pal().hover)))
                        .on_click(move |_, window, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.platform = Some(Platform::Twitch);
                                this.prefill_and_search(&login, window, cx);
                            });
                        })
                        .child(crate::images::remote_image(f.avatar.clone().unwrap_or_default(), 24., 24., 12.))
                        .child(div().flex_none().max_w(px(150.)).truncate().text_size(px(13.)).text_color(c(if f.live.is_some() { pal().text } else { pal().muted })).child(f.name.clone()))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(c(pal().muted)).children(f.live.as_ref().map(|l| l.1.clone())))
                        .children(f.live.as_ref().map(|l| {
                            div()
                                .flex_none()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(px(12.))
                                .text_color(c(pal().live))
                                .child(div().size(px(6.)).rounded_full().bg(c(pal().live)))
                                .child(crate::ui::compact_number(l.0))
                        }))
                })
                .collect::<Vec<_>>()
        })
        .h(px((n as f32 * 34.).min(238.)))
        .w_full();
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(p.text_dim)).child("Following"))
                .child(rows)
                .into_any_element(),
        )
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let raw = self.input.read(cx).value().trim().to_string();
        if raw.is_empty() {
            return;
        }
        let (platform, query) = match platforms::parse_channel_url(&raw) {
            Some((p, q)) if self.platform.is_none() || self.platform == Some(p) => (p, q),
            _ => (self.platform.unwrap_or(Platform::Twitch), raw.clone()),
        };
        self.phase = Phase::Searching;
        cx.notify();
        self._task = Some(cx.spawn(async move |this, cx| {
            let q = query.clone();
            let found = crate::rt::run(async move { platforms::lookup(platform, &q).await }).await;
            let main = match found {
                Ok(info) => info,
                Err(err) => {
                    let _ = this.update(cx, |this, cx| {
                        this.phase = Phase::Error(format!("{err:#}"));
                        cx.notify();
                    });
                    return;
                }
            };
            let main2 = main.clone();
            let _ = this.update(cx, |this, cx| {
                this.phase = Phase::Found { main: main2, sisters: Vec::new(), detecting: true };
                cx.notify();
            });
            let main3 = main.clone();
            let sisters = crate::rt::spawn(async move { crate::sister::detect(&main3).await }).await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                if let Phase::Found { sisters: s, detecting, .. } = &mut this.phase {
                    *s = sisters.into_iter().map(|c| {
                        let on = c.source == SisterSource::SevenTvLinked;
                        (c, on)
                    }).collect();
                    *detecting = false;
                }
                cx.notify();
            });
        }));
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Phase::Found { main, sisters, detecting } = &self.phase {
            let mut channels = vec![main.clone()];
            channels.extend(sisters.iter().filter(|(_, on)| *on).map(|(c, _)| c.info.clone()));
            let others = (!detecting).then(|| sisters.iter().filter(|(_, on)| !*on).map(|(c, _)| c.clone()).collect());
            cx.emit(AddChannelEvent::Open { channels, others, merge_into: self.merge_into.clone(), live_alert: self.live_alert });
        }
    }

    fn channel_card(info: &ChannelInfo) -> gpui_kit::Div {
        let avatar = info.avatar_url.clone().unwrap_or_default();
        div()
            .flex()
            .items_center()
            .gap_3()
            .child(
                div().relative().size(px(40.)).flex_none().child(if avatar.is_empty() {
                    div().size_full().rounded_full().bg(c(pal().elevated_2)).into_any_element()
                } else {
                    crate::images::remote_image(avatar, 40., 40., 20.).into_any_element()
                }),
            )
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
                            .gap_1p5()
                            .child(platform_glyph(info.platform, 14.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text)).child(info.display_name.clone()))
                            .when(info.live.is_some(), |d| {
                                d.child(div().px_1().rounded(px(3.)).bg(c(pal().live)).text_size(px(10.)).font_weight(FontWeight::BOLD).child("LIVE"))
                            }),
                    )
                    .child(
                        div().truncate().text_size(px(12.)).text_color(c(pal().muted)).child(
                            info.live.as_ref().map(|l| l.title.clone()).unwrap_or_else(|| format!("{} · {}", info.platform.label(), info.login)),
                        ),
                    ),
            )
    }
}

pub fn tick_box(on: bool) -> gpui_kit::Div {
    div()
        .size(px(18.))
        .flex_none()
        .rounded(px(5.))
        .border_1()
        .border_color(if on { c(pal().accent) } else { c(pal().muted) })
        .bg(if on { c(pal().accent) } else { c(0x00000000) })
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| d.child(icon("check", 12., pal().on_accent)))
}

impl Render for AddChannel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title: SharedString = match &self.merge_name {
            Some(n) => format!("Merge a channel into {n}").into(),
            None => "Add a channel".into(),
        };

        let mut platform_row = div().flex().flex_wrap().gap_1p5().child(
            pill("p-auto", "Auto", self.platform.is_none()).on_click(cx.listener(|this, _, _, cx| {
                this.platform = None;
                cx.notify();
            })),
        );
        for p in Platform::ALL {
            platform_row = platform_row.child(
                pill(SharedString::from(format!("p-{}", p.label())), p.label(), self.platform == Some(p)).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.platform = Some(p);
                        cx.notify();
                    },
                )),
            );
        }

        let mut body = div().flex().flex_col().gap_3();
        match &self.phase {
            Phase::Idle => {
                body = body.children(self.render_followed(cx));
                body = body.child(div().text_size(px(12.5)).text_color(c(pal().muted)).child(
                    "Their channels on other platforms are found for you.",
                ));
            }
            Phase::Searching => {
                body = body.child(div().flex().items_center().gap_2().text_color(c(pal().muted)).child(icon("loader-circle", 16., pal().muted)).child("Looking up channel…"));
            }
            Phase::Error(e) => {
                body = body.child(div().flex().items_center().gap_2().text_size(px(13.)).text_color(c(pal().danger)).child(icon("circle-alert", 16., pal().danger)).child(e.clone()));
            }
            Phase::Found { main, sisters, detecting } => {
                body = body.child(div().p_3().rounded(px(10.)).bg(c(pal().elevated_2)).child(Self::channel_card(main)));
                body = body.child(div().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text_dim)).child("Also streams on"));
                if *detecting {
                    body = body.child(div().flex().items_center().gap_2().text_size(px(12.5)).text_color(c(pal().muted)).child(icon("loader-circle", 14., pal().muted)).child("Searching other platforms…"));
                } else if sisters.is_empty() {
                    body = body.child(div().text_size(px(12.5)).text_color(c(pal().faint)).child("Nothing found on other platforms."));
                } else {
                    for (i, (cand, on)) in sisters.iter().enumerate() {
                        let (label, color) = match cand.source {
                            SisterSource::SevenTvLinked => ("Linked on 7TV", pal().success),
                            SisterSource::SameName => ("Same name — verify", pal().warning),
                        };
                        let on = *on;
                        body = body.child(
                            div()
                                .id(("sister", i))
                                .flex()
                                .items_center()
                                .gap_3()
                                .p_2()
                                .rounded(px(10.))
                                .border_1()
                                .border_color(if on { c(pal().accent) } else { c(pal().border) })
                                .bg(if on { c(pal().accent_soft) } else { c(pal().elevated) })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if let Phase::Found { sisters, .. } = &mut this.phase {
                                        if let Some(s) = sisters.get_mut(i) {
                                            s.1 = !s.1;
                                        }
                                    }
                                    cx.notify();
                                }))
                                .child(tick_box(on))
                                .child(div().flex_1().min_w_0().child(Self::channel_card(&cand.info)))
                                .child(div().flex_none().text_size(px(11.)).text_color(c(color)).child(label)),
                        );
                    }
                }
                if self.merge_into.is_none() && crate::config::config().read().settings.live_notifications {
                    body = body.child(
                        div()
                            .id("add-live-alert")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.live_alert = !this.live_alert;
                                cx.notify();
                            }))
                            .child(tick_box(self.live_alert))
                            .child(div().text_size(px(13.)).text_color(c(pal().text)).child("Notify when live")),
                    );
                }
            }
        }

        let selected = match &self.phase {
            Phase::Found { sisters, .. } => 1 + sisters.iter().filter(|(_, on)| *on).count(),
            _ => 0,
        };
        let primary_label: SharedString = match (&self.phase, selected) {
            (Phase::Found { .. }, n) if n > 1 => format!("Open merged chat ({n})").into(),
            (Phase::Found { .. }, _) if self.merge_into.is_some() => "Merge".into(),
            (Phase::Found { .. }, _) => "Open chat".into(),
            _ => "Search".into(),
        };
        let found = matches!(self.phase, Phase::Found { .. });

        div()
            .id("add-channel")
            // Clicks inside stay here instead of closing the pop-up behind.
            .occlude()
            .w_full()
            .max_w(px(500.))
            .bg(c(pal().panel))
            .border_1()
            .border_color(c(pal().border))
            .rounded(px(14.))
            .shadow_lg()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(AddChannelEvent::Cancel)))
            // Esc cancels; Enter outside the text box (the box handles its own) does the main button.
            .on_key_down(cx.listener(move |this, ev: &gpui_kit::KeyDownEvent, window, cx| {
                if ev.keystroke.modifiers.modified() {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        cx.emit(AddChannelEvent::Cancel);
                    }
                    "enter" if !this.input.focus_handle(cx).is_focused(window) => {
                        cx.stop_propagation();
                        if matches!(this.phase, Phase::Found { .. }) { this.confirm(cx) } else { this.search(cx) }
                    }
                    _ => {}
                }
            }))
            .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).text_color(c(pal().text)).child(title))
            .child(platform_row)
            .child(Input::new(&self.input))
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(button("add-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| cx.emit(AddChannelEvent::Cancel))))
                    .child(button("add-primary", primary_label, true).on_click(cx.listener(move |this, _, _, cx| {
                        if found { this.confirm(cx) } else { this.search(cx) }
                    }))),
            )
    }
}
