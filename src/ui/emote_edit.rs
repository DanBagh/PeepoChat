//! The small pop-up that asks for an emote's name before adding it to, or renaming it in, the channel's 7TV set.

use gpui_kit::component::Sizable;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{App, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement, ParentElement, Render, StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*, px};

use crate::emotes::edit::Edit;
use crate::ui::room::EmoteChange;
use crate::ui::theme::*;
use crate::ui::widgets::button;

pub struct EmoteEdit {
    room: gpui_kit::WeakEntity<crate::ui::room::Room>,
    change: EmoteChange,
    name: Entity<InputState>,
    _sub: Subscription,
}

impl EmoteEdit {
    pub fn open(room: gpui_kit::WeakEntity<crate::ui::room::Room>, change: EmoteChange, window: &mut Window, cx: &mut App) -> Entity<EmoteEdit> {
        cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx).default_value(change.name.clone()));
            let sub = cx.subscribe(&name, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::PressEnter { .. }) {
                    this.save(cx);
                }
            });
            Self { room, change, name, _sub: sub }
        })
    }

    pub fn focus(&self, cx: &App) -> FocusHandle {
        self.name.read(cx).focus_handle(cx)
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let typed = self.name.read(cx).value().trim().to_string();
        if typed.is_empty() || typed.contains(' ') {
            return;
        }
        let mut change = self.change.clone();
        change.edit = match change.edit {
            Edit::Rename(_) if typed == change.name => None,
            Edit::Rename(_) => Some(Edit::Rename(typed)),
            _ => Some(Edit::Add((typed != change.name).then_some(typed))),
        }
        .unwrap_or(Edit::Rename(change.name.clone()));
        if change.edit != Edit::Rename(change.name.clone()) {
            let _ = self.room.update(cx, |r, cx| r.edit_emote(change, cx));
        }
        crate::ui::popup::close_all(cx);
    }
}

impl Render for EmoteEdit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let renaming = matches!(self.change.edit, Edit::Rename(_));
        div()
            .id("emote-edit")
            .occlude()
            .w(px(250.))
            .flex()
            .items_center()
            .gap_2()
            .p_2()
            .bg(c(p.elevated))
            .border_1()
            .border_color(c(p.border))
            .rounded(px(lay().radius + 2.))
            .shadow_lg()
            .child(crate::images::remote_image(self.change.url.clone(), 26., 26., 0.))
            .child(div().flex_1().min_w_0().child(Input::new(&self.name).small()))
            .child(button("emote-edit-save", if renaming { "Rename" } else { "Add" }, true).on_click(cx.listener(|this, _, _, cx| this.save(cx))))
    }
}
