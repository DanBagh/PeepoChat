//! What's being uploaded from a message box: a row for each pasted picture or video, from asking whether it may go out to its link.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use gpui_kit::{AnyElement, App, Context, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, RenderImage, StatefulInteractiveElement, Styled, StyledImage, Task, Window, div, prelude::*, px};

use crate::config;
use crate::ui::theme::*;
use crate::ui::widgets::{TooltipContent, TooltipView, button, icon, icon_button};
use crate::upload::{self, Pasted, Prepared};

/// A file is up: its link, for the message box.
pub struct Uploaded(pub String);

impl EventEmitter<Uploaded> for Uploads {}

enum State {
    /// Waiting for its turn, or for you to say it may go.
    Waiting,
    Sending,
    Done,
    Failed(String),
}

struct Item {
    id: u64,
    file: Pasted,
    ready: Option<Prepared>,
    thumb: Option<Arc<RenderImage>>,
    state: State,
    sent: Arc<AtomicU64>,
    /// Dropping it stops the work.
    task: Option<Task<()>>,
}

#[derive(Default)]
pub struct Uploads {
    items: Vec<Item>,
    next: u64,
}

/// Stops the upload when dropped.
struct Abort(tokio::task::AbortHandle);

impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Uploads {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn add(&mut self, files: Vec<Pasted>, cx: &mut Context<Self>) {
        for file in files {
            self.next += 1;
            self.items.push(Item { id: self.next, file, ready: None, thumb: None, state: State::Waiting, sent: Default::default(), task: None });
            self.prepare(self.next, cx);
        }
        cx.notify();
    }

    fn item(&mut self, id: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    fn prepare(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(item) = self.item(id) else { return };
        item.state = State::Waiting;
        let file = item.file.clone();
        item.task = Some(cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { upload::prepare(&file) }).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(item) = this.item(id) {
                    match res {
                        Ok(mut ready) => {
                            if let Some(small) = ready.thumb.take() {
                                item.thumb = Some(Arc::new(RenderImage::new(vec![image::Frame::new(small)])));
                            }
                            item.ready = Some(ready);
                        }
                        Err(err) => item.state = State::Failed(format!("{err:#}")),
                    }
                }
                this.pump(cx);
            });
        }));
    }

    /// Send the next one that's ready. They go one at a time, so their links keep the order they were pasted in.
    fn pump(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let to = config::config().read().settings.uploads.clone();
        if !to.is_agreed() || self.items.iter().any(|i| matches!(i.state, State::Sending)) {
            return;
        }
        let Some(item) = self.items.iter_mut().find(|i| matches!(i.state, State::Waiting)) else { return };
        let Some(ready) = item.ready.clone() else { return };
        item.state = State::Sending;
        item.sent = Default::default();
        let (id, sent) = (item.id, item.sent.clone());
        item.task = Some(cx.spawn(async move |this, cx| {
            let mut work = crate::rt::spawn(upload::send(ready, to, sent));
            let _abort = Abort(work.abort_handle());
            let res = loop {
                let tick = cx.background_executor().timer(Duration::from_millis(100));
                match futures::future::select(&mut work, tick).await {
                    futures::future::Either::Left((res, _)) => break res,
                    futures::future::Either::Right(_) => {
                        let _ = this.update(cx, |_, cx| cx.notify());
                    }
                }
            };
            let res = res.map_err(anyhow::Error::from).and_then(|r| r);
            let ok = res.is_ok();
            let _ = this.update(cx, |this, cx| {
                if let Some(item) = this.item(id) {
                    item.state = match &res {
                        Ok(_) => State::Done,
                        Err(err) => State::Failed(format!("{err:#}")),
                    };
                }
                if let Ok(link) = res {
                    cx.emit(Uploaded(link));
                }
                this.pump(cx);
            });
            if ok {
                cx.background_executor().timer(Duration::from_millis(1500)).await;
                let _ = this.update(cx, |this, cx| this.remove(id, cx));
            }
        }));
    }

    fn remove(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(at) = self.items.iter().position(|i| i.id == id) {
            let item = self.items.remove(at);
            if let Some(thumb) = item.thumb.clone() {
                cx.defer(move |cx| cx.drop_image(thumb, None));
            }
            // It may be this task that's asking, so it goes once this is over.
            cx.defer(move |_| drop(item));
        }
        self.pump(cx);
    }

    fn agree(&mut self, cx: &mut Context<Self>) {
        {
            let mut cfg = config::config().write();
            let site = cfg.settings.uploads.site();
            cfg.settings.uploads.agreed = site;
        }
        config::save();
        self.pump(cx);
    }

    fn render_item(&self, item: &Item, asking: bool, cx: &mut Context<Self>) -> AnyElement {
        let p = pal();
        let id = item.id;
        let size = item.ready.as_ref().map_or(0, |r| r.size);
        let done = (item.sent.load(Ordering::Relaxed) as f32 / size.max(1) as f32).min(1.);
        let (text, color) = match &item.state {
            State::Failed(err) => (err.clone(), p.danger),
            State::Done => ("Link added".into(), p.success),
            State::Sending if done >= 1. => ("Getting the link…".into(), p.muted),
            State::Sending => (format!("{} of {}", upload::size_text((size as f32 * done) as u64), upload::size_text(size)), p.muted),
            State::Waiting if item.ready.is_none() => ("Preparing…".into(), p.muted),
            State::Waiting if asking => (upload::size_text(size), p.muted),
            State::Waiting => (format!("{} · Waiting", upload::size_text(size)), p.muted),
        };
        let sending = matches!(item.state, State::Sending);
        let finished = matches!(item.state, State::Done);
        let picture = match &item.thumb {
            Some(t) => gpui_kit::img(t.clone()).size(px(36.)).rounded(px(5.)).object_fit(gpui_kit::ObjectFit::Cover).into_any_element(),
            None => icon(if item.file.is_video() { "film" } else { "image" }, 17., p.muted).into_any_element(),
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_none().size(px(36.)).rounded(px(5.)).overflow_hidden().bg(c(p.elevated_2)).flex().items_center().justify_center().child(picture))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().truncate().text_size(px(12.5)).child(item.file.name.clone()))
                    .child(div().id(("upload-state", id)).truncate().text_size(px(11.)).text_color(c(color)).when(matches!(item.state, State::Failed(_)), {
                        let text = text.clone();
                        move |d| d.tooltip(move |_, cx| TooltipView::build(TooltipContent::Text(text.clone().into()), cx))
                    }).child(text))
                    .when(sending, |d| d.child(div().h(px(3.)).w_full().rounded_full().bg(c(p.elevated_2)).child(div().h_full().rounded_full().bg(c(p.accent)).w(gpui_kit::relative(done))))),
            )
            .when(sending, |d| d.child(div().flex_none().text_size(px(12.)).text_color(c(p.text_dim)).child(format!("{}%", (done * 100.) as u32))))
            .when(matches!(item.state, State::Failed(_)), |d| {
                d.child(
                    icon_button(("upload-again", id), "rotate-cw", 14.)
                        .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Try again".into()), cx))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.prepare(id, cx);
                            cx.notify();
                        })),
                )
            })
            .child(if finished {
                div().flex_none().p_1().child(icon("check", 15., p.success)).into_any_element()
            } else {
                icon_button(("upload-stop", id), "x", 14.)
                    .tooltip(|_, cx| TooltipView::build(TooltipContent::Text("Cancel".into()), cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove(id, cx)))
                    .into_any_element()
            })
            .into_any_element()
    }
}

impl Render for Uploads {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal();
        let to = config::config().read().settings.uploads.clone();
        let asking = !to.is_agreed() && self.items.iter().any(|i| matches!(i.state, State::Waiting));
        let rows: Vec<AnyElement> = self.items.iter().map(|i| self.render_item(i, asking, cx)).collect();
        div()
            .id("uploads")
            .flex()
            .flex_col()
            .gap_2()
            .p_2()
            .rounded(px(lay().radius - 2.))
            .bg(c(p.elevated))
            .max_h(px(220.))
            .overflow_y_scroll()
            .children(rows)
            .when(asking, |d| {
                d.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().text_size(px(12.)).text_color(c(p.text_dim)).child(format!("Upload to {}? Anyone with the link can see it.", to.site())))
                        .child(button("upload-yes", "Upload", true).flex_none().on_click(cx.listener(|this, _, _, cx| this.agree(cx)))),
                )
            })
    }
}

/// Take a paste's pictures and videos, if there are any and uploading is on. False leaves it to the message box.
pub fn take(uploads: &gpui_kit::Entity<Uploads>, item: &gpui_kit::ClipboardItem, cx: &mut App) -> bool {
    if config::config().read().settings.uploads.site().is_empty() {
        return false;
    }
    let files = upload::pasted(item);
    if files.is_empty() {
        return false;
    }
    uploads.update(cx, |u, cx| u.add(files, cx));
    true
}
