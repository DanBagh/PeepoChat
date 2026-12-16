//! Right-click menu of a chat message: copy, reply, user card, moderation,
//! and the emote under the pointer (open its images or page, copy its name).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, ClipboardItem, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored,
    div, prelude::*, px,
};

use crate::config;
use crate::model::{ChatMessage, Emote, EmoteProvider, Platform};
use crate::platforms::users::{ModAction, short_duration};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::icon;

thread_local! {
    /// Emotes right-clicked in this click, set before the message row opens
    /// the menu (the emote's handler runs first).
    static PENDING: std::cell::RefCell<Vec<Arc<Emote>>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Emotes the open menu is about.
    static CURRENT: std::cell::RefCell<Vec<Arc<Emote>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Called by an emote on right mouse down.
pub fn emotes_clicked(emotes: Vec<Arc<Emote>>) {
    PENDING.with(|p| *p.borrow_mut() = emotes);
}

/// Called by the message row when it opens the menu: takes the emotes
/// clicked this time (none if the click wasn't on an emote).
pub fn arm() {
    let e = PENDING.with(|p| std::mem::take(&mut *p.borrow_mut()));
    CURRENT.with(|c| *c.borrow_mut() = e);
}

/// The image at each size the provider offers, and the emote's web page.
pub fn emote_links(e: &Emote) -> (Vec<(&'static str, String)>, Option<(&'static str, String)>) {
    let (dir, file) = e.url.rsplit_once('/').unwrap_or(("", ""));
    let ext = file.split_once('.').map(|(_, x)| x).unwrap_or("webp");
    let sizes: Vec<(&'static str, String)> = match e.provider {
        EmoteProvider::SevenTv => vec![("1x", format!("{dir}/1x.{ext}")), ("2x", format!("{dir}/2x.{ext}")), ("4x", format!("{dir}/4x.{ext}"))],
        EmoteProvider::Bttv => vec![("1x", format!("{dir}/1x.{ext}")), ("2x", format!("{dir}/2x.{ext}")), ("3x", format!("{dir}/3x.{ext}"))],
        EmoteProvider::Ffz if file.chars().all(|c| c.is_ascii_digit()) => vec![("1x", format!("{dir}/1")), ("2x", format!("{dir}/2")), ("4x", format!("{dir}/4"))],
        EmoteProvider::Twitch if file.ends_with(".0") => vec![("1x", format!("{dir}/1.0")), ("2x", format!("{dir}/2.0")), ("3x", format!("{dir}/3.0"))],
        _ => {
            let mut v = vec![("image", e.url.clone())];
            if e.preview_url != e.url {
                v.push(("large image", e.preview_url.clone()));
            }
            v
        }
    };
    let page = match e.provider {
        EmoteProvider::SevenTv => Some(("7TV", format!("https://7tv.app/emotes/{}", e.id))),
        EmoteProvider::Bttv => Some(("BetterTTV", format!("https://betterttv.com/emotes/{}", e.id))),
        EmoteProvider::Ffz => Some(("FrankerFaceZ", format!("https://www.frankerfacez.com/emoticon/{}", e.id))),
        _ => None,
    };
    (sizes, page)
}

/// A menu row; `act` runs and then the menu closes.
fn row(id: &str, icon_name: &str, label: impl Into<SharedString>, danger: bool, close: Rc<dyn Fn(&mut App)>, act: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
    let p = pal();
    let l = lay();
    div()
        .id(SharedString::from(id.to_string()))
        .flex()
        .items_center()
        .gap_2()
        .h(px(26.))
        .px(px(8.))
        .rounded(px(l.radius - 3.))
        .cursor_pointer()
        .text_size(px(l.ui_font_size - 0.5))
        .when(danger, |d| d.text_color(c(p.danger)))
        .hover(|s| s.bg(c(p.hover)))
        .on_click(move |_, window, cx| {
            act(window, cx);
            close(cx);
        })
        .child(icon(icon_name, 13., if danger { p.danger } else { p.muted }))
        .child(label.into())
        .into_any_element()
}

/// The menu for `msg`, anchored at `at` (window coordinates). Wrap it in `deferred`.
pub fn render(msg: Arc<ChatMessage>, at: Point<Pixels>, room: WeakEntity<Room>, close: Rc<dyn Fn(&mut App)>) -> AnyElement {
    let p = pal();
    let l = lay();
    let sep = || div().my_1().h(px(1.)).bg(c(p.border_soft));
    let mut body = div().flex().flex_col().p(px(4.)).min_w(px(200.));

    // The emote(s) under the pointer: a zero-width stack can hold several.
    let emotes = CURRENT.with(|c| c.borrow().clone());
    for (ei, e) in emotes.iter().enumerate() {
        let heading = format!("{} · {} {}", e.name, e.provider.label(), if e.zero_width { "overlay" } else { "emote" });
        body = body.child(div().flex().items_center().gap_1p5().px(px(8.)).pt(px(4.)).pb(px(2.)).child(crate::images::remote_image(e.url.clone(), 18., 18., 0.)).child(div().truncate().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child(heading)));
        let (sizes, page) = emote_links(e);
        for (label, url) in sizes {
            let u = url.clone();
            body = body.child(row(&format!("mm-e{ei}-open-{label}"), "image", format!("Open {label} image"), false, close.clone(), move |_, _| {
                let _ = open::that(&u);
            }));
        }
        if let Some((site, url)) = page {
            let (u, u2) = (url.clone(), url);
            body = body.child(row(&format!("mm-e{ei}-page"), "external-link", format!("Open on {site}"), false, close.clone(), move |_, _| {
                let _ = open::that(&u);
            }));
            body = body.child(row(&format!("mm-e{ei}-copy-link"), "link", "Copy emote link", false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(u2.clone()))));
        }
        let name = e.name.to_string();
        body = body.child(row(&format!("mm-e{ei}-copy-name"), "copy", "Copy emote name", false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))));
        body = body.child(div().my_1().h(px(1.)).bg(c(p.border_soft)));
    }

    let plain = msg.plain_text.clone();
    body = body.child(row("mm-copy", "copy", "Copy message", false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(plain.to_string()))));
    let full = format!(
        "[{}] {}{}",
        msg.received_at.format("%H:%M:%S"),
        msg.author.as_ref().map(|a| format!("{}: ", a.display_name)).unwrap_or_default(),
        msg.plain_text
    );
    body = body.child(row("mm-copy-full", "clipboard-list", "Copy full message", false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(full.clone()))));

    if let Some(author) = msg.author.clone() {
        if !msg.id.is_empty() {
            let (target, room) = (msg.clone(), room.clone());
            body = body.child(row("mm-reply", "reply", "Reply to message", false, close.clone(), move |_, cx| {
                let target = target.clone();
                let _ = room.update(cx, |r, cx| {
                    r.reply_to = Some(target);
                    cx.notify();
                });
            }));
        }
        body = body.child(sep());
        {
            let (author, room) = (author.clone(), room.clone());
            body = body.child(row("mm-card", "user-round", format!("Open {}'s card", author.display_name), false, close.clone(), move |window, cx| {
                let screen = window.bounds().origin + window.mouse_position();
                crate::ui::usercard::open_user_card(room.clone(), author.clone(), screen, cx);
            }));
        }
        let name = author.display_name.to_string();
        body = body.child(row("mm-copy-name", "at-sign", "Copy username", false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))));

        // Moderation needs an account on that platform; the API says if we aren't a mod.
        let can_mod = author.platform != Platform::YouTube && config::account(author.platform).is_some() && !author.id.is_empty();
        if can_mod {
            body = body.child(sep()).child(div().px(px(8.)).pt(px(4.)).pb(px(2.)).text_size(px(10.5)).font_weight(FontWeight::BOLD).text_color(c(p.faint)).child("MODERATE"));
            let act = |action: ModAction| {
                let (room, author) = (room.clone(), author.clone());
                move |_: &mut Window, cx: &mut App| {
                    let action = action.clone();
                    let _ = room.update(cx, |r, cx| r.moderate(&author, action, cx).detach());
                }
            };
            if !msg.id.is_empty() && !msg.is_deleted() {
                body = body.child(row("mm-delete", "trash", "Delete message", false, close.clone(), act(ModAction::Delete(msg.id.clone()))));
            }
            for secs in [60u64, 600, 3600, 86_400] {
                body = body.child(row(&format!("mm-to-{secs}"), "clock", format!("Time out for {}", short_duration(secs)), false, close.clone(), act(ModAction::Timeout(secs))));
            }
            body = body.child(row("mm-ban", "ban", "Ban", true, close.clone(), act(ModAction::Ban)));
        }
    }

    let panel = div()
        .id("msg-menu")
        .occlude()
        .bg(c(p.elevated))
        .border_1()
        .border_color(c(p.border))
        .rounded(px(l.radius))
        .shadow_lg()
        .text_color(c(p.text))
        .on_mouse_down_out(move |_, _, cx| close(cx))
        .child(body);
    anchored().position(at).snap_to_window_with_margin(px(8.)).child(panel).into_any_element()
}
