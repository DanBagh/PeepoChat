//! Rendering of a single chat message row.

use std::sync::Arc;

use gpui_kit::{
    AnyElement, ClipboardItem, Div, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    MouseButton, ParentElement, SharedString, StatefulInteractiveElement, Styled, StyledText,
    WeakEntity, div, prelude::*, px,
};

use crate::config::Settings;
use crate::model::{Author, ChatMessage, MessageKind, Segment, fallback_name_color};
use crate::ui::embed::render_link;
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, builtin_badge, icon, platform_glyph};

pub struct RowCtx {
    pub room: WeakEntity<Room>,
    pub settings: Settings,
    pub multi_platform: bool,
    pub layout: Layout,
    pub chat_font: SharedString,
    /// Opens the right-click menu for a message at a window position.
    pub on_menu: Option<MenuHandler>,
    /// Message to highlight briefly (jumped to from the Mentions page).
    pub flash: Option<Arc<ChatMessage>>,
    /// Tint messages that mention you (off on the Mentions page, where all do).
    pub tint_mentions: bool,
    /// Collects the message's words, where its text can be selected.
    pub select: Option<std::rc::Rc<crate::ui::select::SelectRow>>,
    /// Runs after the reply buttons, where the chat they act on isn't on screen.
    pub on_reply: Option<std::rc::Rc<dyn Fn(&mut gpui_kit::App)>>,
}

pub type MenuHandler = std::rc::Rc<dyn Fn(Arc<ChatMessage>, gpui_kit::Point<gpui_kit::Pixels>, &mut gpui_kit::Window, &mut gpui_kit::App)>;

thread_local! {
    /// Covered messages and emotes that were clicked open, by message and place in it.
    static SHOWN: std::cell::RefCell<std::collections::HashSet<String>> = std::cell::RefCell::new(Default::default());
}

fn cover_key(msg: &ChatMessage, part: usize) -> String {
    let id = if msg.id.is_empty() { msg.received_at.timestamp_micros().to_string() } else { msg.id.clone() };
    format!("{id}#{part}")
}

/// The part number that stands for a whole message.
const WHOLE: usize = usize::MAX;

fn is_shown(msg: &ChatMessage, part: usize) -> bool {
    SHOWN.with(|s| s.borrow().contains(&cover_key(msg, part)))
}

/// Stands in for something covered until it's clicked.
fn cover(id: (&'static str, usize), key: String, w: f32, h: f32) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .w(px(w))
        .max_w_full()
        .h(px(h))
        .rounded(px(5.))
        .bg(c(pal().elevated_2))
        .cursor_pointer()
        .hover(|s| s.bg(c(pal().border)))
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            SHOWN.with(|s| s.borrow_mut().insert(key.clone()));
            window.refresh();
        })
        .child(icon("eye-off", 13., pal().faint))
        .into_any_element()
}

pub fn render_message(msg: &Arc<ChatMessage>, ix: usize, ctx: &RowCtx) -> AnyElement {
    let l = &ctx.layout;
    let fs = l.chat_font_size;
    let emote_h = l.emote_height * ctx.settings.emote_scale;
    let deleted = msg.is_deleted();

    let words = |text: &SharedString| match &ctx.select {
        Some(s) => s.word(text),
        None => text.clone().into_any_element(),
    };
    // Events with no message of their own (gifts, plain subs): one line, not
    // a summary above an empty "name:" row.
    let empty_event = msg.segments.is_empty() && msg.system_text.is_some() && msg.author.is_some();
    // First, as text is selected in the order it's drawn here.
    let summary = msg.system_text.as_ref().filter(|_| !empty_event).map(|sys| div().font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text)).child(words(sys)));

    // --- inline content row ------------------------------------------------
    let mut row = div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(l.inline_gap))
        .gap_y(px(1.))
        .min_h(px(fs * l.line_height))
        // History loaded on open is faded, like Chatterino.
        .when(msg.historical && ctx.settings.dim_history, |d| d.opacity(0.6));

    if ctx.settings.show_timestamps {
        row = row.child(
            div()
                .flex_none()
                .text_size(px(fs * 0.78))
                .text_color(c(pal().timestamp))
                // A theme can set its own format; otherwise the clock setting decides.
                .child(match l.timestamp_format.as_deref() {
                    Some(f) => msg.received_at.format(f).to_string(),
                    None => crate::clock::time(&msg.received_at),
                }),
        );
    }
    if ctx.multi_platform && ctx.settings.show_platform_icons {
        row = row.child(platform_glyph(msg.channel.platform, fs * 0.95));
    }

    let names_author = empty_event
        && msg.author.as_ref().zip(msg.system_text.as_ref()).is_some_and(|(a, t)| {
            let t = t.trim_start_matches('@').to_lowercase();
            t.starts_with(&a.display_name.to_lowercase()) || t.starts_with(&a.login.to_lowercase())
        });
    let mut name_color = c(pal().text);
    if let Some(author) = &msg.author {
        for (bi, badge) in crate::emotes::badges::of(author).iter().enumerate() {
            row = row.child(render_badge(badge, ix, bi));
        }
        name_color = name_color_of(author).into();
        if !names_author {
            let action = msg.kind == MessageKind::Action;
            let name = render_name(author, ix, action, ctx);
            row = row.child(match &ctx.select {
                Some(s) => div().flex_none().child(s.name(format!("{}{}", author.display_name, if action { "" } else { ":" }), name)).into_any_element(),
                None => name,
            });
        }
        if empty_event {
            if let Some(sys) = &msg.system_text {
                row = row.child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(pal().text)).child(words(sys)));
            }
        } else if msg.kind != MessageKind::Action && l.colon_after_name {
            row = row.child(div().ml(px(-4.)).text_color(c(pal().text_dim)).child(":"));
        }
    }

    let text_color = match msg.kind {
        MessageKind::Action => name_color,
        MessageKind::System => c(pal().muted),
        _ => c(pal().text),
    };

    // Where text can be selected, emotes and links are picked up as a whole.
    let whole = |text: &str, el: AnyElement| match &ctx.select {
        Some(s) => s.whole(text.to_string(), el),
        None => el,
    };
    let covered = crate::highlights::blurred(msg) && !is_shown(msg, WHOLE);
    if covered {
        let w = (msg.plain_text.chars().count() as f32 * fs * 0.5).clamp(40., 220.);
        row = row.child(cover(("cover", ix), cover_key(msg, WHOLE), w, fs * 1.4));
    }
    for (si, seg) in msg.segments.iter().enumerate().filter(|_| !covered) {
        match seg {
            Segment::Text(t) => {
                for word in t.split(' ').filter(|w| !w.is_empty()) {
                    row = row.child(match &ctx.select {
                        // Japanese has no spaces to break at, so a whole sentence can be one word, wider than the chat.
                        Some(s) => div().max_w_full().text_color(text_color).child(s.word(word)),
                        None => div().max_w_full().text_color(text_color).child(SharedString::from(word.to_string())),
                    });
                }
            }
            Segment::Emote { base, overlays } if base.iter().chain(overlays).any(|e| crate::highlights::is_emote_blurred(&e.name)) && !is_shown(msg, si) => {
                let all: Vec<_> = base.iter().chain(overlays).cloned().collect();
                row = row.child(
                    div()
                        .flex_none()
                        .on_mouse_down(MouseButton::Right, move |_, _, _| crate::ui::msg_menu::emotes_clicked(all.clone()))
                        .child(cover(("cover-emote", ix * 1000 + si), cover_key(msg, si), emote_h * 1.2, emote_h)),
                );
            }
            Segment::Emote { base, overlays } => {
                let names: Vec<&str> = base.iter().chain(overlays.iter()).map(|e| e.name.as_ref()).collect();
                let names = names.join(" ");
                let stack = render_emote_stack(base.as_ref(), overlays, emote_h, ("emote", ix * 1000 + si));
                // A click adds it to your message, except on the Mentions page, which has no message box.
                let stack = match &ctx.on_reply {
                    Some(_) => stack,
                    None => {
                        let (room, names) = (ctx.room.clone(), names.clone());
                        div()
                            .id(("emote-add", ix * 1000 + si))
                            .flex_none()
                            .cursor_pointer()
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if !crate::ui::select::dragged() {
                                    let _ = room.update(cx, |r, cx| r.add_to_message(&names, cx));
                                }
                            })
                            .child(stack)
                            .into_any_element()
                    }
                };
                row = row.child(match &ctx.select {
                    Some(s) if ctx.on_reply.is_none() => div().flex_none().child(s.button(&names, stack)).into_any_element(),
                    _ => whole(&names, stack),
                });
            }
            Segment::Mention(name) => {
                let (room, name2, platform) = (ctx.room.clone(), name.clone(), msg.channel.platform);
                row = row.child(whole(
                    name,
                    div()
                        .id(("mention", ix * 1000 + si))
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .on_click(move |ev, window, cx| {
                            if crate::ui::select::dragged() {
                                return;
                            }
                            let author = room.upgrade().map(|r| r.read(cx).find_author(&name2, platform)).unwrap_or_else(|| Author::named(platform, &name2));
                            crate::ui::usercard::open_user_card(room.clone(), author, window, ev.position(), cx);
                        })
                        .px(px(3.))
                        .rounded(px(3.))
                        .bg(c(pal().accent_soft))
                        .text_color(c(pal().mention_text))
                        .font_weight(FontWeight::MEDIUM)
                        .child(name.clone())
                        .into_any_element(),
                ));
            }
            Segment::Link(url) => {
                row = row.child(whole(url, render_link(url, ix * 1000 + si, &ctx.settings).into_any_element()));
            }
            Segment::Cheer { emote, bits, color } => {
                row = row.child(whole(
                    &format!("{}{bits}", emote.name),
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(render_emote_stack(Some(emote), &[], emote_h, ("emote", ix * 1000 + si)))
                        .child(div().font_weight(FontWeight::BOLD).text_color(*color).child(bits.to_string()))
                        .into_any_element(),
                ));
            }
        }
    }
    if deleted {
        row = row.child(div().text_size(px(fs * 0.8)).text_color(c(pal().faint)).child("(deleted)"));
    }

    // --- container with reply header / event header -------------------------
    let mut col = div().flex().flex_col().gap(px(1.)).w_full();
    if let Some(reply) = &msg.reply {
        let (room, m, after) = (ctx.room.clone(), msg.clone(), ctx.on_reply.clone());
        let to_me = msg.mentions_me && crate::platforms::replies_to_me(&crate::platforms::my_logins(msg.channel.platform), &[reply.author.as_ref()]);
        col = col.child(
            div()
                .id(("reply-head", ix))
                .cursor_pointer()
                .hover(|s| s.text_color(c(pal().text_dim)))
                .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Show conversation".into()), cx))
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let _ = room.update(cx, |r, cx| {
                        r.pending_thread = Some(m.clone());
                        cx.notify();
                    });
                    if let Some(after) = &after {
                        after(cx);
                    }
                })
                .flex()
                .items_center()
                .gap_1()
                .pl(px(18.))
                .text_size(px(fs * 0.82))
                .text_color(c(pal().muted))
                .child(icon("reply", fs * 0.85, if to_me { pal().mention_bar } else { pal().faint }))
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(if to_me { pal().mention_bar } else { pal().text_dim })).child(format!("@{}", reply.author)))
                .child(div().truncate().max_w(px(520.)).child(reply.text.clone())),
        );
    }
    col = col.children(summary);
    let has_body = msg.author.is_some() || !msg.segments.is_empty();
    if has_body {
        col = col.child(row);
    }
    if let Some(t) = crate::translate::of(msg) {
        use crate::translate::Translation;
        let text: SharedString = match t {
            Translation::Working => "…".into(),
            Translation::Done(text) => text.into(),
            Translation::Same => "Already in your language".into(),
            Translation::Failed => "Couldn't translate".into(),
            Translation::Nothing => "".into(),
        };
        col = col.child(
            div().flex().items_start().gap_1p5().text_size(px(fs * 0.92)).text_color(c(pal().text_dim)).child(div().flex_none().pt(px(fs * 0.3)).child(icon("languages", fs * 0.9, pal().faint))).child(
                div().flex().flex_wrap().flex_1().min_w_0().gap_x(px(l.inline_gap)).children(text.split(' ').filter(|w| !w.is_empty()).map(|w| words(&SharedString::from(w.to_string())))),
            ),
        );
    }
    // A message AutoMod held: Allow / Deny until someone decides.
    if let Some(held) = msg.id.strip_prefix("automod:") {
        use crate::platforms::eventsub::{AutomodStatus, automod_action, automod_status};
        let p = pal();
        let status = automod_status(held).unwrap_or(AutomodStatus::Expired);
        let mut actions = div().flex().items_center().gap_2().pt_1();
        match status {
            AutomodStatus::Pending => {
                let (a, d) = (held.to_string(), held.to_string());
                actions = actions
                    .child(crate::ui::widgets::button(("automod-allow", ix), "Allow", true).on_click(move |_, _, _| automod_action(a.clone(), true)))
                    .child(crate::ui::widgets::button(("automod-deny", ix), "Deny", false).on_click(move |_, _, _| automod_action(d.clone(), false)));
            }
            other => {
                let (text, color) = match other {
                    AutomodStatus::Allowed => ("Allowed: it was posted in chat", p.success),
                    AutomodStatus::Denied => ("Denied: nobody else saw it", p.danger),
                    AutomodStatus::Working => ("Sending…", p.muted),
                    _ => ("Expired: nobody decided in time", p.muted),
                };
                actions = actions.child(div().text_size(px(fs * 0.85)).text_color(c(color)).child(text));
            }
        }
        col = col.child(actions);
    }

    let plain = msg.plain_text.clone();
    let reply_target = msg.clone();
    let room = ctx.room.clone();
    let room2 = ctx.room.clone();
    let after_reply = ctx.on_reply.clone();
    let can_reply = msg.author.is_some() && !msg.id.is_empty();

    let mut outer = div()
        .id(("msg-row", ix))
        .group("msg")
        .relative()
        .w_full()
        .px(px(l.row_padding_x))
        .py(px(l.row_padding_y))
        .text_size(px(fs))
        .line_height(px(fs * l.line_height))
        .font_family(ctx.chat_font.clone())
        .border_l_2()
        .border_color(gpui_kit::transparent_black())
        .hover(|s| s.bg(c(pal().hover)))
        .on_mouse_down(MouseButton::Right, {
            let (menu, msg) = (ctx.on_menu.clone(), msg.clone());
            move |ev, window, cx| match &menu {
                Some(open) => {
                    cx.stop_propagation();
                    crate::ui::msg_menu::arm();
                    open(msg.clone(), ev.position, window, cx);
                }
                None => {
                    crate::ui::msg_menu::arm();
                    cx.write_to_clipboard(ClipboardItem::new_string(crate::ui::select::text().unwrap_or_else(|| plain.clone())))
                }
            }
        })
        // Over the row's own colour, under its text.
        .children(ctx.select.as_ref().and_then(|s| s.marks()))
        .child(col);

    let about_me = msg.mentions_me && ctx.tint_mentions && !crate::highlights::is_quiet(msg);
    let hit = if about_me { None } else { crate::highlights::check(msg) };
    outer = match &msg.kind {
        MessageKind::FirstMessage if !about_me && hit.is_none() => outer.bg(c(pal().first_msg_bg)).border_color(c(pal().first_msg_bar)),
        MessageKind::Event { accent } if hit.is_none() => {
            let mut bg = *accent;
            bg.a = 0.10;
            outer.bg(gpui_kit::Hsla::from(bg)).border_color(gpui_kit::Hsla::from(*accent)).py(px(5.))
        }
        _ if ctx.flash.as_ref().is_some_and(|f| Arc::ptr_eq(f, msg)) => outer.bg(c(pal().accent_soft)).border_color(c(pal().accent)),
        _ if about_me => outer.bg(c(pal().mention_bg)).border_color(c(pal().mention_bar)),
        _ if let Some(hit) = hit => match hit.color {
            Some(rgba) => outer.bg(c((rgba & 0xFFFFFF00) | 0x4D)).border_color(c(rgba)),
            None => outer.bg(c(pal().mention_bg)).border_color(c(pal().mention_bar)),
        },
        _ if l.alternate_rows && ix % 2 == 1 => outer.bg(c(pal().row_alt)),
        _ => outer,
    };
    if l.row_separators {
        outer = outer.border_b_1().border_color(c(pal().row_separator));
    }
    if deleted {
        outer = outer.opacity(0.45);
    }

    // Hover actions (reply, copy).
    if can_reply {
        let plain2 = msg.plain_text.clone();
        outer = outer.child(
            div()
                .absolute()
                .top(px(-10.))
                .right(px(10.))
                .flex()
                .gap(px(2.))
                .p(px(2.))
                .rounded(px(6.))
                .bg(c(pal().elevated))
                .border_1()
                .border_color(c(pal().border))
                .shadow_md()
                .opacity(0.)
                .group_hover("msg", |s| s.opacity(1.))
                // Not a click on the text below.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .id(("reply", ix))
                        .p(px(3.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(pal().hover)))
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Reply".into()), cx))
                        .on_click(move |_, _, cx| {
                            let target = reply_target.clone();
                            let _ = room.update(cx, |room, cx| {
                                room.start_reply(target, cx);
                            });
                            if let Some(after) = &after_reply {
                                after(cx);
                            }
                        })
                        .child(icon("reply", 14., pal().text_dim)),
                )
                .child(
                    div()
                        .id(("copy", ix))
                        .p(px(3.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .hover(|s| s.bg(c(pal().hover)))
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Copy".into()), cx))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(plain2.clone()));
                            let _ = room2.update(cx, |_, _| {});
                        })
                        .child(icon("copy", 14., pal().text_dim)),
                ),
        );
    }

    outer.into_any_element()
}

fn render_badge(badge: &Arc<crate::model::Badge>, ix: usize, bi: usize) -> AnyElement {
    badge_image(badge, ("badge", ix * 64 + bi), lay().badge_size)
}

/// A badge's picture, with its name on hover.
pub fn badge_image(badge: &Arc<crate::model::Badge>, id: impl Into<gpui_kit::ElementId>, size: f32) -> AnyElement {
    let b = badge.clone();
    let inner: AnyElement = builtin_badge(&badge.url, size).unwrap_or_else(|| crate::images::remote_image(badge.url.clone(), size, size, 2.).into_any_element());
    div()
        .id(id)
        .flex_none()
        .when_some(crate::emotes::badges::background(badge), |d, bg| d.bg(c(bg)).rounded(px(2.)))
        .child(inner)
        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Badge(b.clone()), cx))
        .into_any_element()
}

/// A message in a list, with a line naming the day above it when that changed since the message before. `before` gives the earlier messages, nearest first. Its text can be selected if `ctx` says so; `redraw` runs when the selection changed.
pub fn render_dated<'a>(msg: &Arc<ChatMessage>, before: impl Iterator<Item = &'a Arc<ChatMessage>>, ix: usize, ctx: &RowCtx, redraw: impl Fn(&mut gpui_kit::App) + 'static) -> AnyElement {
    let mut row = render_message(msg, ix, ctx);
    if let Some(sel) = &ctx.select {
        row = sel.clone().wrap(row, redraw);
    }
    // PeepoChat's own notes carry the time they were added, not a place in the chat.
    if msg.kind == MessageKind::System {
        return row;
    }
    let prev = before.take(50).find(|m| m.kind != MessageKind::System).map(|m| m.received_at.date_naive());
    let Some(day) = crate::clock::new_day(prev, msg.received_at.date_naive(), chrono::Local::now().date_naive()) else { return row };
    let line = || div().flex_1().h(px(1.)).bg(c(pal().border_soft));
    div()
        .w_full()
        .flex()
        .flex_col()
        .child(div().flex().items_center().gap_2().px(px(ctx.layout.row_padding_x)).py_1().text_size(px(11.)).text_color(c(pal().faint)).child(line()).child(day).child(line()))
        .child(row)
        .into_any_element()
}

/// A chatter's name colour as the chat shows it (for lists elsewhere).
pub fn name_color_for(author: &Author) -> gpui_kit::Rgba {
    name_color_of(author)
}

fn name_color_of(author: &Author) -> gpui_kit::Rgba {
    name_color(author.color.unwrap_or_else(|| fallback_name_color(&author.login)))
}

/// A name in its 7TV paint, or in `base_color` without one.
pub fn painted(name: SharedString, base_color: gpui_kit::Rgba, paint: Option<Arc<crate::model::Paint>>) -> AnyElement {
    // Image paints take their colours from the image once it has loaded.
    let image_stops = match paint.as_ref().map(|p| &p.kind) {
        Some(crate::model::PaintKind::Image { url }) if !url.is_empty() => crate::images::colour_stops(url),
        _ => None,
    };
    // Nothing to draw yet (an image paint still loading): the usual colour.
    let paint = paint.filter(|p| image_stops.as_ref().is_some_and(|s| !s.is_empty()) || !p.stops.is_empty() || p.color.is_some());
    match &paint {
        Some(paint) => {
            // Gradient text, approximated by colouring each glyph from the gradient.
            let stops: &[(f32, gpui_kit::Rgba)] = image_stops.as_deref().map(|v| v.as_slice()).unwrap_or(&paint.stops);
            let n = name.chars().count().max(1);
            // Names are roughly 0.55em per glyph wide and 1.2em tall.
            let aspect = n as f32 * 0.55 / 1.2;
            let mut highlights = Vec::with_capacity(n);
            let mut offset = 0;
            for (i, ch) in name.chars().enumerate() {
                let x = (i as f32 + 0.5) / n as f32;
                let color = name_color(paint.sample_stops(stops, paint.position(x, aspect)));
                let len = ch.len_utf8();
                highlights.push((offset..offset + len, HighlightStyle { color: Some(color.into()), ..Default::default() }));
                offset += len;
            }
            let main = StyledText::new(name.clone()).with_highlights(highlights);
            // 7TV paints carry drop shadows (often a coloured outline) that are part of the look. Sharp ones are drawn as offset copies of the name underneath; wide blurs are too soft to matter at this size.
            let shadows: Vec<_> = paint.shadows.iter().filter(|s| s.radius <= 1.5 && s.color.a > 0.05 && (s.x.abs() >= 0.25 || s.y.abs() >= 0.25 || s.radius > 0.)).collect();
            if shadows.is_empty() {
                main.into_any_element()
            } else {
                // No wrapping: an offset copy is a little narrower than the name's box and would push its last letter onto a new line.
                let mut wrap = div().relative().whitespace_nowrap();
                for sh in shadows {
                    // A small blur reads as a fainter shadow.
                    let color = gpui_kit::Rgba { a: sh.color.a * if sh.radius > 0. { 0.7 } else { 1.0 }, ..sh.color };
                    wrap = wrap.child(div().absolute().left(px(sh.x)).top(px(sh.y)).whitespace_nowrap().text_color(gpui_kit::Hsla::from(color)).child(name.clone()));
                }
                wrap.child(div().relative().child(main)).into_any_element()
            }
        }
        _ => div().text_color(gpui_kit::Hsla::from(base_color)).child(name.clone()).into_any_element(),
    }
}

/// A streamer's name in their 7TV paint; without one it keeps the colour around it.
pub fn streamer_name(name: impl Into<SharedString>, color: u32, paint: Option<Arc<crate::model::Paint>>) -> AnyElement {
    let name = name.into();
    match paint {
        Some(paint) => painted(name, crate::model::rgba_u32(color), Some(paint)),
        None => name.into_any_element(),
    }
}

fn render_name(author: &Author, ix: usize, is_action: bool, ctx: &RowCtx) -> AnyElement {
    let name = author.display_name.clone();
    let base_color = name_color_of(author);
    // Looked up now rather than when the message arrived: a chatter's paint
    // usually comes in just after their first message.
    let paint = if ctx.settings.seventv_paints { crate::emotes::paint_for(author.platform, &author.id).or_else(|| author.paint.clone()) } else { None };
    let text = painted(name, base_color, paint);
    let room = ctx.room.clone();
    let author2 = author.clone();
    div()
        .id(("name", ix))
        .flex_none()
        // The box is exactly as wide as the name, so rounding could push its last letter onto a new line.
        .whitespace_nowrap()
        .font_weight(match (ctx.layout.bold_names, is_action) {
            (false, _) => FontWeight::NORMAL,
            (true, true) => FontWeight::BOLD,
            (true, false) => FontWeight::SEMIBOLD,
        })
        .cursor_pointer()
        .hover(|s| s.underline())
        .on_click(move |ev, window, cx| {
            if crate::ui::select::dragged() {
                return;
            }
            crate::ui::usercard::open_user_card(room.clone(), author2.clone(), window, ev.position(), cx);
        })
        .child(text)
        .into_any_element()
}

pub fn render_emote_stack(
    base: Option<&Arc<crate::model::Emote>>,
    overlays: &[Arc<crate::model::Emote>],
    h: f32,
    id: (&'static str, usize),
) -> AnyElement {
    let w_of = |e: &crate::model::Emote| crate::images::width_for(&e.url, h, e.width / e.height.max(1.0));
    let base_w = base.map(|b| w_of(b)).unwrap_or(0.0);
    let width = overlays.iter().map(|o| w_of(o)).fold(base_w, f32::max).max(h * 0.5);
    let mut all: Vec<Arc<crate::model::Emote>> = Vec::new();
    if let Some(b) = base {
        all.push(b.clone());
    }
    all.extend(overlays.iter().cloned());

    let mut el: Div = div().relative().flex_none().w(px(width)).h(px(h));
    if let Some(b) = base {
        el = el.child(
            div().absolute().inset_0().flex().justify_center().child(crate::images::remote_image(b.url.clone(), base_w, h, 0.)),
        );
    }
    for o in overlays {
        let ow = w_of(o);
        el = el.child(div().absolute().inset_0().flex().justify_center().child(crate::images::remote_image(o.url.clone(), ow, h, 0.)));
    }
    let clicked = all.clone();
    div()
        .id(id)
        .flex_none()
        .child(el)
        // Remembered for the message menu the row opens right after.
        .on_mouse_down(MouseButton::Right, move |_, _, _| crate::ui::msg_menu::emotes_clicked(clicked.clone()))
        .tooltip(move |_, cx| TooltipView::build(TooltipContent::Emotes(all.clone()), cx))
        .into_any_element()
}
