//! Browser stand-in for the rows of uploads above a message box: there never are any.

use gpui_kit::{App, ClipboardItem, Context, Entity, EventEmitter, IntoElement, Render, Window, div};

pub struct Uploaded(pub String);

#[derive(Default)]
pub struct Uploads;

impl EventEmitter<Uploaded> for Uploads {}

impl Uploads {
    pub fn is_empty(&self) -> bool {
        true
    }
}

impl Render for Uploads {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub fn take(_: &Entity<Uploads>, _: &ClipboardItem, _: &mut App) -> bool {
    false
}
