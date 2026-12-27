//! Compact link "embeds": links render as small chips with metadata instead
//! of bare blue text, audio links become inline players.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::{
    AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, div, prelude::*, px,
};

use crate::audio::{self, AudioState};
use crate::config::Settings;
use crate::embeds::{self, LinkKind, LinkPreview};
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, icon};

fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()))
        .unwrap_or_default()
}

fn file_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next().unwrap_or(path);
    url_decode(name)
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    format!("{}:{:02}", s / 60, s % 60)
}

/// Chips stay short so a message line can hold one; hovering shows everything.
const CHIP_MAX: f32 = 300.;

fn chip(id: (&'static str, usize)) -> gpui_kit::Stateful<gpui_kit::Div> {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .h(px(24.))
        .max_w(px(CHIP_MAX))
        .px(px(7.))
        .rounded(px(6.))
        .bg(c(pal().chip_bg))
        .border_1()
        .border_color(c(pal().chip_border))
        .text_size(px(12.5))
        .cursor_pointer()
        .hover(|s| s.bg(c(pal().elevated_2)).border_color(c(pal().border)))
}

pub fn render_link(url: &SharedString, id: usize, settings: &Settings) -> AnyElement {
    let kind = embeds::classify(url);
    if kind == LinkKind::Audio && settings.inline_audio {
        return render_audio(url, id);
    }
    let preview = embeds::preview(url);
    let open_url = url.to_string();

    let (icon_name, accent) = match preview.as_ref().map(|p| &p.kind).unwrap_or(&kind) {
        // One theme accent for every kind; the icon tells them apart.
        LinkKind::Video => ("tv", pal().accent),
        LinkKind::Image => ("image", pal().accent),
        LinkKind::Audio => ("music", pal().accent),
        LinkKind::VideoFile => ("film", pal().accent),
        LinkKind::Post => ("message-square-reply", pal().accent),
        _ => ("link", pal().accent),
    };

    let mut el = chip(("link", id)).on_click(move |_, _, _| {
        if !crate::ui::select::dragged() {
            crate::rt::open_url(&open_url);
        }
    });
    // Right-clicking a 7TV emote's link offers what right-clicking the emote does.
    if let Some(emote) = embeds::seventv_emote(url) {
        let emote = Arc::new(emote);
        el = el.on_mouse_down(gpui_kit::MouseButton::Right, move |_, _, _| crate::ui::msg_menu::emotes_clicked(vec![emote.clone()]));
    }

    // Leading visual: the picture itself for image links, else the site's favicon (its name shows on hover), else a kind icon.
    let favicon = preview.as_ref().and_then(|p| p.icon.clone()).filter(|i| !crate::images::failed(i));
    el = match (&kind, &favicon) {
        (LinkKind::Image, _) => {
            el.child(crate::images::remote_image(url.to_string(), crate::images::width_for(url, 16., 16. / 9.).min(30.), 16., 3.))
        }
        (_, Some(f)) => el.child(favicon_el(f, 14.)),
        _ => el.child(icon(icon_name, 13., accent)),
    };

    match preview.as_ref() {
        Some(p) => {
            if favicon.is_none() && kind != LinkKind::Image {
                el = el.child(div().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text_dim)).child(p.site.clone()));
            }
            let title = p
                .title
                .clone()
                .or_else(|| (kind != LinkKind::Page).then(|| file_name(url)))
                .unwrap_or_else(|| short_path(url));
            el = el.child(div().min_w_0().text_color(c(pal().text)).truncate().child(title));
            // One short fact (LIVE, a length, a size) still fits; the author and the rest are in the hover card.
            if let Some(fact) = p.facts.first() {
                el = el.child(
                    div().flex_none().px(px(4.)).rounded(px(3.)).bg(c(0xFFFFFF0D)).text_size(px(11.)).text_color(c(pal().text_dim)).child(fact.clone()),
                );
            }
            let p2: Arc<LinkPreview> = p.clone();
            let is_image = kind == LinkKind::Image;
            let url2 = url.to_string();
            el = el.tooltip(move |_, cx| {
                if is_image {
                    TooltipView::build(TooltipContent::Image { url: url2.clone(), caption: url2.clone().into() }, cx)
                } else {
                    TooltipView::build(TooltipContent::Link(p2.clone()), cx)
                }
            });
        }
        None => {
            el = el
                .child(div().flex_none().max_w(px(120.)).truncate().font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text_dim)).child(host_of(url)))
                .child(div().min_w_0().text_color(c(pal().link)).truncate().child(if kind == LinkKind::Page { short_path(url) } else { file_name(url) }));
            let u = url.clone();
            let is_image = kind == LinkKind::Image;
            el = el.tooltip(move |_, cx| {
                if is_image {
                    TooltipView::build(TooltipContent::Image { url: u.to_string(), caption: u.clone() }, cx)
                } else {
                    TooltipView::build(TooltipContent::Text(u.clone()), cx)
                }
            });
        }
    }
    el.into_any_element()
}

/// A site icon; dark ones get a light tile so they show on the dark chip.
pub fn favicon_el(url: &str, size: f32) -> gpui_kit::Div {
    let img = crate::images::remote_image(url.to_string(), size, size, 2.);
    if crate::images::is_dark(url) {
        div().flex_none().p(px(1.)).rounded(px(3.)).bg(c(0xE8E8E8FF)).child(img)
    } else {
        div().flex_none().child(img)
    }
}

fn short_path(url: &str) -> String {
    let Ok(u) = url::Url::parse(url) else { return url.to_string() };
    let p = u.path().trim_end_matches('/');
    if p.is_empty() { u.host_str().unwrap_or(url).to_string() } else { url_decode(p) }
}

fn render_audio(url: &SharedString, id: usize) -> AnyElement {
    let state = audio::state(url);
    let (playing, position, duration, label_extra) = match &state {
        AudioState::Playing { position, duration } => (true, *position, *duration, None),
        AudioState::Paused { position, duration } => (false, *position, *duration, None),
        AudioState::Loading => (false, Duration::ZERO, None, Some("loading…".to_string())),
        AudioState::Error(e) => (false, Duration::ZERO, None, Some(e.clone())),
        AudioState::Idle => (false, Duration::ZERO, None, None),
    };
    if playing {
        // Keep the progress bar moving while playing.
        crate::rt::request_redraw();
    }
    let toggle_url = url.to_string();
    let seek_url = url.to_string();
    let open_url = url.to_string();
    let frac = duration.map(|d| (position.as_secs_f32() / d.as_secs_f32().max(0.001)).clamp(0., 1.)).unwrap_or(0.);
    let bar_w = 110.0;

    let play_btn = div()
        .id(("audio-toggle", id))
        .flex_none()
        .size(px(20.))
        .rounded_full()
        .bg(c(pal().accent))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.opacity(0.85))
        .on_click(move |_, _, _| audio::toggle(&toggle_url))
        .child(icon(if playing { "pause" } else { "play" }, 11., pal().on_accent));

    // Record the bar's bounds during paint so clicks can seek.
    let bar_bounds: std::rc::Rc<std::cell::Cell<Option<gpui_kit::Bounds<gpui_kit::Pixels>>>> = Default::default();
    let bounds_writer = bar_bounds.clone();
    let bar = div()
        .id(("audio-bar", id))
        .flex_none()
        .relative()
        .w(px(bar_w))
        .h(px(10.))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(gpui_kit::MouseButton::Left, move |ev, _, _| {
            if let Some(b) = bar_bounds.get() {
                let x: f32 = (ev.position.x - b.origin.x).into();
                let w: f32 = b.size.width.into();
                audio::seek(&seek_url, (x / w.max(1.0)).clamp(0.0, 1.0));
            }
        })
        .child(
            gpui_kit::canvas(move |b, _, _| bounds_writer.set(Some(b)), |_, _, _, _| {})
                .absolute()
                .inset_0(),
        )
        .child(
            div()
                .relative()
                .w_full()
                .h(px(4.))
                .rounded_full()
                .bg(c(0xFFFFFF1F))
                .child(div().absolute().left_0().top_0().h_full().w(px(bar_w * frac)).rounded_full().bg(c(pal().accent))),
        );

    let time = match duration {
        Some(d) => format!("{} / {}", fmt_time(position), fmt_time(d)),
        None if position > Duration::ZERO => fmt_time(position),
        None => String::new(),
    };

    div()
        .id(("audio", id))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(7.))
        .h(px(28.))
        .px(px(6.))
        .rounded(px(14.))
        .bg(c(pal().chip_bg))
        .border_1()
        .border_color(c(pal().chip_border))
        .text_size(px(12.))
        .child(play_btn)
        .child(
            div()
                .id(("audio-name", id))
                .max_w(px(200.))
                .truncate()
                .text_color(c(pal().text))
                .cursor_pointer()
                .hover(|s| s.underline())
                .on_click(move |_, _, _| {
                    crate::rt::open_url(&open_url);
                })
                // Sites like Vocaroo and Clyp have a title; files show their name.
                .child(embeds::preview(url).and_then(|p| p.title.clone()).unwrap_or_else(|| file_name(url))),
        )
        .child(bar)
        .when(!time.is_empty(), |d| d.child(div().flex_none().text_color(c(pal().muted)).text_size(px(11.)).child(time)))
        .when_some(label_extra, |d, extra| d.child(div().flex_none().text_color(c(pal().muted)).text_size(px(11.)).child(extra)))
        .into_any_element()
}
