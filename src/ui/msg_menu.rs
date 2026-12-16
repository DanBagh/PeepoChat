//! Right-click menu of a chat message: copy, reply, user card, moderation.

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, ClipboardItem, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored,
    div, prelude::*, px,
};

use crate::config;
use crate::model::{ChatMessage, Platform};
use crate::platforms::users::{ModAction, short_duration};
use crate::ui::room::Room;
use crate::ui::theme::*;
use crate::ui::widgets::icon;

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
