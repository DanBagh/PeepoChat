//! Polls, predictions and pinned messages between a chat's header and its messages: one line each, opened with a click.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::Arc;

use chrono::Utc;
use gpui_kit::{AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, div, prelude::*, px, relative};

use crate::banners::{Pin, State, Vote};
use crate::channel::ChannelState;
use crate::model::{Platform, Segment};
use crate::ui::compact_number;
use crate::ui::theme::*;
use crate::ui::widgets::{icon, icon_button, platform_glyph};

thread_local! {
    /// The ones opened, and the ones closed with their x.
    static OPENED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
    static CLOSED: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// The banners of a chat's channels, and whether one of them counts down.
pub fn render(channels: &[Arc<ChannelState>]) -> (Vec<AnyElement>, bool) {
    let now = Utc::now();
    let multi = channels.len() > 1;
    let closed = |id: &str| CLOSED.with(|s| s.borrow().contains(id));
    let mut out = Vec::new();
    let mut ticking = false;
    for ch in channels {
        let b = ch.banners.read();
        let glyph = || multi.then(|| platform_glyph(ch.key.platform, 12.).into_any_element());
        for vote in [&b.prediction, &b.poll].into_iter().flatten().filter(|v| v.shown(now) && !closed(&v.id)) {
            // One that's over still has to go away.
            ticking |= vote.state != State::Locked;
            out.push(render_vote(vote, ch, glyph()));
        }
        if let Some(pin) = b.pin.as_ref().filter(|p| p.shown(now) && !closed(&p.id)) {
            out.push(render_pin(pin, glyph()));
        }
    }
    (out, ticking)
}

/// The line that's always there, and what a click opens below it.
fn banner(id: &str, icon_name: &str, accent: bool, glyph: Option<AnyElement>, line: AnyElement, right: Option<AnyElement>, more: impl FnOnce() -> AnyElement) -> AnyElement {
    let p = pal();
    let open = OPENED.with(|s| s.borrow().contains(id));
    let (toggle, close) = (id.to_string(), id.to_string());
    div()
        .flex()
        .flex_none()
        .flex_col()
        .w_full()
        .bg(c(p.panel))
        .border_b_1()
        .border_color(c(p.border_soft))
        .text_size(px(lay().ui_font_size - 0.5))
        .child(
            div()
                .id(SharedString::from(format!("banner-{id}")))
                .flex()
                .items_center()
                .gap_2()
                .h(px(30.))
                .pl_3()
                .pr_1()
                .cursor_pointer()
                .hover(|s| s.bg(c(p.hover)))
                .on_click(move |_, window, _| {
                    OPENED.with(|s| {
                        let mut s = s.borrow_mut();
                        if !s.remove(&toggle) {
                            s.insert(toggle.clone());
                        }
                    });
                    window.refresh();
                })
                .children(glyph)
                .child(icon(icon_name, 13., if accent { p.accent } else { p.muted }))
                .child(div().flex_1().min_w_0().child(line))
                .children(right)
                .child(icon(if open { "chevron-up" } else { "chevron-down" }, 12., p.faint))
                .child(icon_button(SharedString::from(format!("banner-x-{id}")), "x", 12.).on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    CLOSED.with(|s| s.borrow_mut().insert(close.clone()));
                    window.refresh();
                })),
        )
        .when(open, |d| d.child(div().px_3().pb_2().child(more())))
        .into_any_element()
}

fn percent(part: u64, total: u64) -> f32 {
    if total == 0 { 0. } else { part as f32 / total as f32 }
}

fn render_vote(vote: &Vote, ch: &ChannelState, glyph: Option<AnyElement>) -> AnyElement {
    let p = pal();
    let total = vote.total();
    let leader = vote.leader();
    let over = matches!(vote.state, State::Ended | State::Cancelled);
    let left = vote.closes.map(|t| (t - Utc::now()).num_seconds()).filter(|s| *s > 0 && vote.state == State::Open);
    let right = match (left, vote.state) {
        (Some(s), _) => div().flex_none().text_color(c(p.muted)).child(format!("{}:{:02}", s / 60, s % 60)).into_any_element(),
        (_, State::Cancelled) => div().flex_none().text_color(c(p.muted)).child("Cancelled").into_any_element(),
        (_, State::Ended) => icon("check", 12., p.accent).into_any_element(),
        _ => icon("lock", 12., p.muted).into_any_element(),
    };
    // Over: what won says more than the question.
    let won = vote.winner.filter(|_| over).and_then(|i| vote.choices.get(i));
    let line = div()
        .flex()
        .gap_2()
        .min_w_0()
        .child(div().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_color(c(p.text)).child(vote.title.clone()))
        .when_some(won, |d, w| d.child(div().flex_none().max_w(relative(0.5)).truncate().text_color(c(p.accent)).child(w.title.clone())))
        .into_any_element();
    // Neither platform lets other apps vote, only its own pages.
    let login = ch.info.read().login.clone();
    let page = match ch.key.platform {
        _ if vote.state != State::Open => None,
        Platform::Twitch => Some(format!("https://www.twitch.tv/popout/{login}/chat")),
        Platform::Kick => Some(format!("https://kick.com/popout/{login}/chat")),
        _ => None,
    };
    let more = || {
        let rows = vote.choices.iter().enumerate().map(|(i, choice)| {
            let share = percent(choice.amount, total);
            let lead = leader == Some(i);
            div()
                .id(SharedString::from(format!("vote-{}-{i}", vote.id)))
                .when_some(page.clone(), |d, url| {
                    d.cursor_pointer().hover(|s| s.opacity(0.85)).on_click(move |_, _, _| {
                        crate::rt::open_url(&url);
                    })
                })
                .relative()
                .flex()
                .items_center()
                .gap_2()
                .min_h(px(26.))
                .px_2()
                .rounded(px(5.))
                .overflow_hidden()
                .bg(c(p.elevated))
                .child(div().absolute().left_0().top_0().bottom_0().w(relative(share)).bg(c(if lead { p.accent_soft } else { p.elevated_2 })))
                .child(div().relative().flex_1().min_w_0().text_color(c(p.text)).when(lead, |d| d.font_weight(FontWeight::SEMIBOLD)).child(choice.title.clone()))
                .when(vote.prediction, |d| {
                    d.child(div().relative().flex().flex_none().items_center().gap_1().text_size(px(11.5)).text_color(c(p.muted)).child(icon("users", 11., p.faint)).child(compact_number(choice.people)))
                })
                .child(div().relative().flex_none().text_size(px(11.5)).text_color(c(p.muted)).child(compact_number(choice.amount)))
                .child(div().relative().flex_none().w(px(34.)).text_right().font_weight(FontWeight::MEDIUM).text_color(c(p.text_dim)).child(format!("{:.0}%", share * 100.)))
        });
        // The line above cuts a long question short.
        div().flex().flex_col().gap_1().when(vote.title.chars().count() > 30, |d| d.child(div().pb_1().text_color(c(p.text_dim)).child(vote.title.clone()))).children(rows).when_some(page.clone(), |d, url| {
            d.child(div().flex().pt_1().child(
                crate::ui::widgets::button(SharedString::from(format!("vote-{}", vote.id)), format!("Vote on {}", ch.key.platform.label()), false).on_click(move |_, _, _| {
                    crate::rt::open_url(&url);
                }),
            ))
        }).into_any_element()
    };
    banner(&vote.id, if vote.prediction { "trophy" } else { "chart-bar" }, !over, glyph, line, Some(right), more)
}

fn render_pin(pin: &Pin, glyph: Option<AnyElement>) -> AnyElement {
    let p = pal();
    let color = pin.color.map(|c| gpui_kit::Hsla::from(name_color(c))).unwrap_or(c(p.text));
    let name = || div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(color).child(format!("{}:", pin.author));
    let line = div().flex().gap_1p5().min_w_0().child(name()).child(div().flex_1().min_w_0().truncate().text_color(c(p.text_dim)).child(pin.text.clone())).into_any_element();
    let more = || {
        let settings = crate::config::config().read().settings.clone();
        let mut row = div().flex().flex_wrap().items_center().gap_1().text_color(c(p.text));
        for (i, seg) in crate::tokenize::plain(&pin.text).iter().enumerate() {
            row = match seg {
                Segment::Link(url) => row.child(crate::ui::embed::render_link(url, 9_000_000 + i, &settings)),
                Segment::Text(t) | Segment::Mention(t) => row.children(t.split(' ').map(|w| div().child(w.to_string()))),
                _ => row,
            };
        }
        row.into_any_element()
    };
    banner(&pin.id, "pin", false, glyph, line, None, more)
}
