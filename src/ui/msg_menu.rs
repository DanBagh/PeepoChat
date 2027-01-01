//! Right-click menu of a chat message: copy, reply, user card, moderation,
//! and the emote under the pointer (open its images or page, copy its name).

use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, ClipboardItem, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Pixels, Point, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, anchored,
    div, prelude::*, px,
};

use crate::model::{ChatMessage, Emote, EmoteProvider};
use crate::platforms::users::{ModAction, short_duration};
use crate::emotes::edit::Edit;
use crate::ui::room::{EmoteChange, Room};
use crate::ui::theme::*;
use crate::ui::widgets::icon;

thread_local! {
    /// Emotes right-clicked in this click, set before the message row opens
    /// the menu (the emote's handler runs first).
    static PENDING: std::cell::RefCell<Vec<Arc<Emote>>> = const { std::cell::RefCell::new(Vec::new()) };
    /// Emotes the open menu is about.
    static CURRENT: std::cell::RefCell<Vec<Arc<Emote>>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The submenu open in the menu, as (message id, submenu id).
    static OPEN_SUB: std::cell::RefCell<Option<(String, String)>> = const { std::cell::RefCell::new(None) };
}

/// Open the menu for `msg` at `at` in `window`, in a pop-up that can reach past the window. `after_reply` is as in `RowCtx::on_reply`.
pub fn open(msg: Arc<ChatMessage>, at: Point<Pixels>, room: WeakEntity<Room>, after_reply: Option<Rc<dyn Fn(&mut App)>>, window: &mut Window, cx: &mut App) {
    let close: Rc<dyn Fn(&mut App)> = Rc::new(crate::ui::popup::close_all);
    let selected = crate::ui::select::text();
    crate::ui::popup::open(window, at, cx, move |place, window, cx| render(msg.clone(), selected.clone(), place.anchor, window.viewport_size().width, room.clone(), after_reply.clone(), close.clone(), cx));
}

fn open_sub(msg: &ChatMessage) -> Option<String> {
    OPEN_SUB.with(|o| o.borrow().as_ref().filter(|(m, _)| *m == msg.id).map(|(_, s)| s.clone()))
}

fn set_open_sub(msg: &str, sub: Option<String>, window: &mut Window) {
    let changed = OPEN_SUB.with(|o| {
        let new = sub.map(|s| (msg.to_string(), s));
        let mut o = o.borrow_mut();
        let changed = *o != new;
        *o = new;
        changed
    });
    if changed {
        window.refresh();
    }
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
    OPEN_SUB.with(|o| *o.borrow_mut() = None);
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
pub fn row(id: &str, icon_name: &str, label: impl Into<SharedString>, danger: bool, close: Rc<dyn Fn(&mut App)>, act: impl Fn(&mut Window, &mut App) + 'static) -> AnyElement {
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

/// Where submenus go.
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Right,
    Left,
    /// No room beside the menu: the submenu replaces the menu's rows.
    Inside,
}

/// A row that opens a submenu to its side on hover (or click), like Chatterino's Open ▸ / Copy ▸ / Moderate ▸.
/// With `Side::Inside` it only marks the submenu open; the menu shows it.
fn sub_row(msg_id: &str, id: &str, icon_name: &str, label: impl Into<SharedString>, open: bool, side: Side, items: Vec<AnyElement>) -> AnyElement {
    let p = pal();
    let l = lay();
    let (m1, m2, s1, s2) = (msg_id.to_string(), msg_id.to_string(), id.to_string(), id.to_string());
    let mut el = div()
        .id(SharedString::from(id.to_string()))
        .relative()
        .flex()
        .items_center()
        .gap_2()
        .h(px(26.))
        .px(px(8.))
        .rounded(px(l.radius - 3.))
        .cursor_pointer()
        .text_size(px(l.ui_font_size - 0.5))
        .when(open, |d| d.bg(c(p.hover)))
        .hover(|s| s.bg(c(p.hover)))
        .on_hover(move |h, window, _| {
            // Swapping the whole menu on hover would jump under the pointer.
            if *h && side != Side::Inside {
                set_open_sub(&m1, Some(s1.clone()), window);
            }
        })
        .on_click(move |_, window, _| set_open_sub(&m2, Some(s2.clone()), window))
        .child(icon(icon_name, 13., p.muted))
        .child(div().flex_1().child(label.into()))
        .child(icon("chevron-right", 12., p.faint));
    let left = side == Side::Left;
    if open && side != Side::Inside {
        let panel = div()
            .id(SharedString::from(format!("{id}-panel")))
            .occlude()
            .when(!left, |d| d.ml(px(10.)))
            .when(left, |d| d.mr(px(10.)))
            .mt(px(-5.))
            .flex()
            .flex_col()
            .p(px(4.))
            .min_w(px(170.))
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(l.radius))
            .shadow_lg()
            .text_color(c(p.text))
            .children(items);
        // Beside the menu: off the row's right edge, or off its left edge when there's no room on the right, never over the menu itself.
        el = if left {
            el.child(div().absolute().top_0().left(px(-4.)).size_0().child(anchored().anchor(gpui_kit::Anchor::TopRight).child(panel)))
        } else {
            el.child(div().absolute().top_0().right(px(-4.)).size_0().child(anchored().child(panel)))
        };
    }
    el.into_any_element()
}

/// Closes any open submenu when the pointer moves onto a plain row.
fn plain(msg_id: &str, id: &str, el: AnyElement) -> AnyElement {
    let m = msg_id.to_string();
    div()
        .id(SharedString::from(format!("plain-{id}")))
        .on_hover(move |h, window, _| {
            if *h {
                set_open_sub(&m, None, window);
            }
        })
        .child(el)
        .into_any_element()
}

/// Adding, removing and renaming an emote in the channel's 7TV set, where you may.
fn edit_rows(e: &Emote, ei: usize, msg: &ChatMessage, room: &WeakEntity<Room>, close: &Rc<dyn Fn(&mut App)>, cx: &App) -> Option<Vec<AnyElement>> {
    if e.provider != EmoteProvider::SevenTv {
        return None;
    }
    let state = room.upgrade()?.read(cx).channels.iter().find(|c| c.key == msg.channel)?.clone();
    let emotes = state.emotes.read();
    if !crate::emotes::edit::can_edit(emotes.seventv_set_id.as_deref()?) {
        return None;
    }
    let here = emotes.seventv.values().find(|x| x.id == e.id).map(|x| x.name.to_string());
    let change = |edit: Edit| EmoteChange { channel: msg.channel.clone(), id: e.id.clone(), name: here.clone().unwrap_or_else(|| e.name.to_string()), url: e.url.clone(), edit };
    let go = |id: &str, icon_name: &str, label: &str, danger: bool, ask: bool, change: EmoteChange| {
        let room = room.clone();
        row(&format!("mm-e{ei}-{id}"), icon_name, label.to_string(), danger, close.clone(), move |_, cx| {
            let change = change.clone();
            let _ = room.update(cx, |r, cx| {
                if ask {
                    r.pending_emote = Some(change);
                    cx.notify();
                } else {
                    r.edit_emote(change, cx);
                }
            });
        })
    };
    Some(match here {
        Some(_) => vec![go("rename", "pencil", "Rename", false, true, change(Edit::Rename(String::new()))), go("remove", "trash", "Remove", true, false, change(Edit::Remove))],
        None => vec![go("add", "plus", "Add", false, false, change(Edit::Add(None))), go("add-as", "pencil", "Add as…", false, true, change(Edit::Add(None)))],
    })
}

/// The menu for `msg`, anchored at `at` (window coordinates).
pub fn render(msg: Arc<ChatMessage>, selected: Option<String>, at: Point<Pixels>, viewport_w: Pixels, room: WeakEntity<Room>, after_reply: Option<Rc<dyn Fn(&mut App)>>, close: Rc<dyn Fn(&mut App)>, cx: &App) -> AnyElement {
    let p = pal();
    let l = lay();
    // On a page without a message box, where a command has nowhere to run.
    let elsewhere = after_reply.is_some();
    let sep = || div().my_1().h(px(1.)).bg(c(p.border_soft));
    let mut body = div().flex().flex_col().p(px(4.)).min_w(px(200.));
    let open = open_sub(&msg);
    // Submenus open on the right when the menu (about 240px, pushed in from the window edge) plus a submenu (about 210px) fit,
    // else on the left when there's room, else inside the menu.
    let vw = f32::from(viewport_w);
    let menu_x = f32::from(at.x).min(vw - 248.).max(8.);
    let side = if menu_x + 240. + 210. <= vw {
        Side::Right
    } else if menu_x - 210. >= 0. {
        Side::Left
    } else {
        Side::Inside
    };
    // With `Side::Inside`, the open submenu's rows, shown instead of the menu's.
    let mut inside: Option<(String, Vec<AnyElement>)> = None;
    let mut sub = |id: &str, icon_name: &str, label: &str, items: Vec<AnyElement>| {
        let open = open.as_deref() == Some(id);
        if open && side == Side::Inside {
            inside = Some((label.to_string(), items));
            return div().into_any_element();
        }
        sub_row(&msg.id, id, icon_name, label.to_string(), open, side, items)
    };
    let mid = msg.id.clone();
    // A plain row that also closes any open submenu when hovered.
    let item = |id: &str, icon_name: &str, label: String, danger: bool, act: Box<dyn Fn(&mut Window, &mut App)>| {
        plain(&mid, id, row(id, icon_name, label, danger, close.clone(), move |w, cx| act(w, cx)))
    };

    // The emote(s) under the pointer: a zero-width stack can hold several.
    let emotes = CURRENT.with(|c| c.borrow().clone());
    for (ei, e) in emotes.iter().enumerate() {
        let heading = format!("{} · {} {}", e.name, e.provider.label(), if e.zero_width { "overlay" } else { "emote" });
        body = body.child(div().flex().items_center().gap_1p5().px(px(8.)).pt(px(4.)).pb(px(2.)).child(crate::images::remote_image(e.url.clone(), 18., 18., 0.)).child(div().truncate().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child(heading)));
        let (sizes, page) = emote_links(e);
        let mut opens: Vec<AnyElement> = Vec::new();
        for (label, url) in sizes {
            let u = url.clone();
            opens.push(row(&format!("mm-e{ei}-open-{label}"), "image", format!("{label} image"), false, close.clone(), move |_, _| {
                crate::rt::open_url(&u);
            }));
        }
        let mut copies: Vec<AnyElement> = Vec::new();
        if let Some((site, url)) = page {
            let (u, u2) = (url.clone(), url);
            opens.push(row(&format!("mm-e{ei}-page"), "external-link", format!("Open on {site}"), false, close.clone(), move |_, _| {
                crate::rt::open_url(&u);
            }));
            copies.push(row(&format!("mm-e{ei}-copy-link"), "link", "Emote link".to_string(), false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(u2.clone()))));
        }
        let name = e.name.to_string();
        copies.push(row(&format!("mm-e{ei}-copy-name"), "copy", "Emote name".to_string(), false, close.clone(), move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone()))));
        let (o, cpy) = (format!("mm-e{ei}-open"), format!("mm-e{ei}-copy"));
        body = body.child(sub(&o, "image", "Open", opens));
        body = body.child(sub(&cpy, "copy", "Copy", copies));
        if let Some(items) = edit_rows(e, ei, &msg, &room, &close, cx) {
            body = body.child(sub(&format!("mm-e{ei}-7tv"), "sparkles", "7TV set", items));
        }
        let (name, on) = (e.name.to_string(), !crate::highlights::is_emote_blurred(&e.name));
        body = body.child(item(&format!("mm-e{ei}-blur"), if on { "eye-off" } else { "eye" }, if on { "Blur" } else { "Don't blur" }.into(), false, Box::new(move |_, cx| {
            crate::highlights::set_emote_blurred(&name, on);
            cx.refresh_windows();
        })));
        body = body.child(div().my_1().h(px(1.)).bg(c(p.border_soft)));
    }

    let commands: Vec<_> = crate::config::config().read().settings.commands.iter().filter(|c| c.menu && !c.trigger.is_empty() && !c.text.is_empty()).cloned().collect();
    let chosen = selected.clone().unwrap_or_else(|| msg.plain_text.clone());
    if let Some(text) = selected {
        body = body.child(item("mm-copy-selected", "text-cursor", "Copy selection".into(), false, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())))));
    }
    let plain_text = msg.plain_text.clone();
    body = body.child(item("mm-copy", "copy", "Copy message".into(), false, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(plain_text.to_string())))));
    let full = format!(
        "[{}] {}{}",
        crate::clock::time_with_seconds(&msg.received_at),
        msg.author.as_ref().map(|a| format!("{}: ", a.display_name)).unwrap_or_default(),
        msg.plain_text
    );
    body = body.child(item("mm-copy-full", "clipboard-list", "Copy full message".into(), false, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(full.clone())))));

    if !crate::translate::words(&msg).is_empty() {
        let shown = matches!(crate::translate::of(&msg), Some(t) if t != crate::translate::Translation::Failed);
        let m = msg.clone();
        body = body.child(item("mm-translate", "languages", if shown { "Hide translation" } else { "Translate with Microsoft" }.into(), false, Box::new(move |_, cx| {
            crate::translate::toggle(&m);
            cx.refresh_windows();
        })));
    }

    if let Some(author) = msg.author.clone() {
        let open_chat = room.upgrade().is_some();
        if !msg.id.is_empty() && open_chat {
            let (target, room) = (msg.clone(), room.clone());
            body = body.child(item("mm-reply", "reply", "Reply to message".into(), false, Box::new(move |_, cx| {
                let target = target.clone();
                let _ = room.update(cx, |r, cx| r.start_reply(target, cx));
                if let Some(after) = &after_reply {
                    after(cx);
                }
            })));
        }
        body = body.child(sep());
        {
            let (author, room) = (author.clone(), room.clone());
            body = body.child(item("mm-card", "user-round", format!("Open {}'s card", author.display_name), false, Box::new(move |window, cx| {
                crate::ui::usercard::open_user_card(room.clone(), author.clone(), window, window.mouse_position(), cx);
            })));
        }
        let name = author.display_name.to_string();
        body = body.child(item("mm-copy-name", "at-sign", "Copy username".into(), false, Box::new(move |_, cx| cx.write_to_clipboard(ClipboardItem::new_string(name.clone())))));

        if !commands.is_empty() && open_chat && !elsewhere {
            let rows = commands.into_iter().enumerate().map(|(i, command)| {
                let (room, msg, author, chosen) = (room.clone(), msg.clone(), author.clone(), chosen.clone());
                row(&format!("mm-cmd-{i}"), "terminal", command.trigger.clone(), false, close.clone(), move |_, cx| {
                    let _ = room.update(cx, |r, cx| {
                        let mut context = r.command_context();
                        context.set("user.name", author.login.clone());
                        context.set("msg.id", msg.id.clone());
                        context.set("msg.text", msg.plain_text.clone());
                        context.set("input.text", chosen.clone());
                        r.pending_command = Some(crate::commands::expand(&command.text, &chosen, &context));
                        cx.notify();
                    });
                })
            });
            let rows = rows.collect();
            body = body.child(sub("mm-commands", "terminal", "Commands", rows));
        }

        // Only when you moderate here, and them.
        let role = crate::platforms::users::Role::of(&author);
        let can_mod = room.upgrade().is_some_and(|r| r.read(cx).mod_access(&author, role) == crate::platforms::users::ModAccess::Allowed);
        if can_mod {
            let act = |action: ModAction| {
                let (room, author) = (room.clone(), author.clone());
                move |_: &mut Window, cx: &mut App| {
                    let action = action.clone();
                    let _ = room.update(cx, |r, cx| r.moderate(&author, action, cx).detach());
                }
            };
            let mut mods: Vec<AnyElement> = Vec::new();
            if !msg.id.is_empty() && !msg.is_deleted() {
                mods.push(row("mm-delete", "trash", "Delete message", false, close.clone(), act(ModAction::Delete(msg.id.clone()))));
            }
            for secs in [60u64, 600, 3600, 86_400] {
                mods.push(row(&format!("mm-to-{secs}"), "clock", format!("Time out for {}", short_duration(secs)), false, close.clone(), act(ModAction::Timeout(secs))));
            }
            mods.push(row("mm-ban", "ban", "Ban", true, close.clone(), act(ModAction::Ban)));
            body = body.child(sep()).child(sub("mm-mod", "shield", "Moderate", mods));
        }
    }

    if let Some((label, items)) = inside {
        let m = msg.id.clone();
        let back = div()
            .id("mm-back")
            .flex()
            .items_center()
            .gap_2()
            .h(px(26.))
            .px(px(8.))
            .rounded(px(l.radius - 3.))
            .cursor_pointer()
            .text_size(px(l.ui_font_size - 0.5))
            .font_weight(FontWeight::SEMIBOLD)
            .hover(|s| s.bg(c(p.hover)))
            .on_click(move |_, window, _| set_open_sub(&m, None, window))
            .child(icon("chevron-left", 13., p.muted))
            .child(label);
        body = div().flex().flex_col().p(px(4.)).min_w(px(200.)).child(back).child(sep()).children(items);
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
