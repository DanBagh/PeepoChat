//! Small shared building blocks: icons, platform glyphs, tooltips, buttons.

use std::sync::Arc;

use gpui_kit::{
    AnyElement, App, Context, Div, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, prelude::*, px, svg,
};

use crate::model::{Badge, Emote, EmoteScope, Paint, Platform};
use crate::ui::message::streamer_name;
use crate::ui::theme::*;

/// A Lucide icon from the bundled asset set.
pub fn icon(name: &str, size: f32, color: u32) -> impl IntoElement {
    svg().path(SharedString::from(format!("icons/{name}.svg"))).size(px(size)).flex_none().text_color(c(color))
}

/// Tiny coloured platform marker shown next to chatters in merged rooms.
/// Brand logos are Simple Icons (CC0), drawn in the platform's brand colour.
pub fn platform_glyph(platform: Platform, size: f32) -> Div {
    let path = match platform {
        Platform::Twitch => "brand/twitch.svg",
        Platform::Kick => "brand/kick.svg",
        Platform::YouTube => "brand/youtube.svg",
        Platform::TikTok => "brand/tiktok.svg",
    };
    div().flex_none().size(px(size)).flex().items_center().justify_center().child(
        svg()
            .path(path)
            .size(px(size * 0.92))
            .flex_none()
            .text_color(gpui_kit::Hsla::from(platform.color())),
    )
}

/// Built-in badge icons (Kick / YouTube roles) for `builtin:` badge URLs.
pub fn builtin_badge(url: &str, size: f32) -> Option<AnyElement> {
    let kind = url.strip_prefix("builtin:")?;
    let (icon_name, bg) = match kind.rsplit('/').next().unwrap_or("") {
        "broadcaster" | "owner" => ("radio", 0xE91916FF),
        "moderator" => ("sword", 0x00AD03FF),
        "vip" => ("gem", 0xE005B9FF),
        "og" => ("star", 0x1B8BFFFF),
        "founder" => ("crown", 0xD9A000FF),
        "verified" => ("badge-check", 0x1D9BF0FF),
        "staff" => ("wrench", 0x8B5CF6FF),
        "sub_gifter" | "gifter" => ("gift", 0x2CA58DFF),
        "member" | "subscriber" => ("star", 0x2BA640FF),
        _ => ("star", 0x5B5F69FF),
    };
    Some(
        div()
            .flex_none()
            .size(px(size))
            .rounded(px(3.))
            .bg(c(bg))
            .flex()
            .items_center()
            .justify_center()
            .child(icon(icon_name, size * 0.7, 0xFFFFFFFF))
            .into_any_element(),
    )
}

/// What a tooltip shows.
pub enum TooltipContent {
    Text(SharedString),
    Emotes(Vec<Arc<Emote>>),
    Badge(Arc<Badge>),
    Link(Arc<crate::embeds::LinkPreview>),
    Image { url: String, caption: SharedString },
    /// A heading, and rows with an icon and an optional right-aligned value.
    Rich(RichTip),
}

#[derive(Clone)]
pub enum TipIcon {
    /// A Lucide icon name and colour.
    Icon(&'static str, u32),
    Platform(Platform),
    /// A small status dot of this colour.
    Dot(u32),
}

#[derive(Clone)]
pub struct TipRow {
    pub icon: Option<TipIcon>,
    pub label: SharedString,
    pub value: Option<SharedString>,
    /// Drawn in the muted colour (secondary details).
    pub muted: bool,
    pub stats: Stats,
    /// The 7TV paint of the streamer the row names.
    pub paint: Option<Arc<Paint>>,
}

/// How a live channel is doing: viewers and time live, drawn as icons with numbers.
#[derive(Clone, Default)]
pub struct Stats {
    pub viewers: Option<u64>,
    pub uptime: Option<String>,
    /// The viewers of every channel in the chat together.
    pub total: bool,
}

impl Stats {
    fn render(&self) -> Option<gpui_kit::Div> {
        let p = pal();
        let part = |name: &'static str, text: String| div().flex().items_center().gap(px(3.)).child(icon(name, 12., p.muted)).child(text);
        (self.viewers.is_some() || self.uptime.is_some()).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_2()
                .pl_3()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c(p.text))
                .children(self.viewers.map(|v| part("users", if self.total { format!("{} total", crate::ui::compact_number(v)) } else { crate::ui::compact_number(v) })))
                .children(self.uptime.clone().map(|u| part("clock", u)))
        })
    }
}

impl TipRow {
    pub fn new(icon: Option<TipIcon>, label: impl Into<SharedString>) -> Self {
        Self { icon, label: label.into(), value: None, muted: false, stats: Stats::default(), paint: None }
    }
    pub fn value(mut self, v: impl Into<SharedString>) -> Self {
        self.value = Some(v.into());
        self
    }
    pub fn muted(mut self) -> Self {
        self.muted = true;
        self
    }
    pub fn paint(mut self, paint: Option<Arc<Paint>>) -> Self {
        self.paint = paint;
        self
    }
    pub fn stats(mut self, viewers: Option<u64>, uptime: Option<String>) -> Self {
        self.stats = Stats { viewers, uptime, total: false };
        self
    }
}

#[derive(Clone, Default)]
pub struct RichTip {
    /// A 16:9 picture above everything else (stream thumbnails).
    pub image: Option<String>,
    pub title: Option<(Option<TipIcon>, SharedString)>,
    /// The 7TV paint of the streamer in the title.
    pub paint: Option<Arc<Paint>>,
    /// Beside the title.
    pub stats: Stats,
    pub rows: Vec<TipRow>,
}

impl RichTip {
    pub fn titled(icon: Option<TipIcon>, title: impl Into<SharedString>) -> Self {
        Self { title: Some((icon, title.into())), ..Default::default() }
    }
    pub fn row(mut self, row: TipRow) -> Self {
        self.rows.push(row);
        self
    }
    pub fn image(mut self, url: Option<String>) -> Self {
        self.image = url;
        self
    }
    pub fn paint(mut self, paint: Option<Arc<Paint>>) -> Self {
        self.paint = paint;
        self
    }
    /// Viewers of all the chat's channels, beside the title.
    pub fn total(mut self, viewers: u64) -> Self {
        self.stats = Stats { viewers: (viewers > 0).then_some(viewers), uptime: None, total: true };
        self
    }
}

fn tip_icon(i: &TipIcon) -> AnyElement {
    match i {
        TipIcon::Icon(name, col) => icon(name, 13., *col).into_any_element(),
        TipIcon::Platform(p) => platform_glyph(*p, 13.).into_any_element(),
        TipIcon::Dot(col) => div().size(px(13.)).flex().items_center().justify_center().child(div().size(px(7.)).rounded_full().bg(c(*col))).into_any_element(),
    }
}

pub struct TooltipView {
    content: TooltipContent,
}

impl TooltipView {
    pub fn build(content: TooltipContent, cx: &mut App) -> gpui_kit::AnyView {
        cx.new(|_| TooltipView { content }).into()
    }
}

fn scope_label(e: &Emote) -> String {
    let scope = match e.scope {
        EmoteScope::Global => "Global",
        EmoteScope::Channel => "Channel",
        EmoteScope::Personal => "Personal",
        EmoteScope::Native => "",
    };
    let zw = if e.zero_width { " · Zero-width" } else { "" };
    if scope.is_empty() {
        format!("{} Emote{zw}", e.provider.label())
    } else {
        format!("{} {} Emote{zw}", e.provider.label(), scope)
    }
}

impl Render for TooltipView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The tooltip of an emote would cover the menu opened on it.
        if crate::ui::popup::covers(window) {
            return div();
        }
        // Tooltips are drawn outside the window's element tree, so they don't
        // inherit its font: without one, gpui asks for the system UI font,
        // which the browser build doesn't have.
        let panel = div()
            .font_family(SharedString::from(th().fonts.ui.clone()))
            .bg(c(pal().elevated))
            .border_1()
            .border_color(c(pal().border))
            .rounded(px(8.))
            .shadow_lg()
            .p_2()
            .text_size(px(12.))
            .text_color(c(pal().text));
        match &self.content {
            TooltipContent::Text(t) => panel.max_w(px(320.)).child(t.clone()),
            TooltipContent::Rich(tip) => {
                let p = pal();
                let mut col = div().flex().flex_col().gap(px(5.)).min_w(px(160.)).max_w(px(340.));
                if let Some(url) = tip.image.as_ref().filter(|_| !crate::streamer::active()) {
                    // Everything below wraps to the picture's width, so the tooltip is as wide as the picture.
                    col = col.w(px(320.)).max_w(px(320.));
                    col = col.child(div().w(px(320.)).h(px(180.)).mb(px(2.)).rounded(px(6.)).overflow_hidden().bg(c(p.elevated_2)).child(crate::images::remote_image(url.clone(), 320., 180., 6.)));
                }
                if let Some((ic, title)) = &tip.title {
                    col = col.child(div().flex().items_center().gap_1p5().font_weight(FontWeight::SEMIBOLD).children(ic.as_ref().map(tip_icon)).child(div().flex_1().min_w_0().child(streamer_name(title.clone(), p.text, tip.paint.clone()))).children(tip.stats.render()));
                }
                if !tip.rows.is_empty() {
                    col = col.child(div().flex().flex_col().gap(px(3.)).children(tip.rows.iter().map(|r| {
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_color(c(if r.muted { p.muted } else { p.text_dim }))
                            .children(r.icon.as_ref().map(tip_icon))
                            .child(div().flex_1().min_w_0().child(streamer_name(r.label.clone(), if r.muted { p.muted } else { p.text_dim }, r.paint.clone())))
                            .children(r.value.clone().map(|v| div().pl_3().flex_none().font_weight(FontWeight::SEMIBOLD).text_color(c(p.text)).child(v)))
                            .children(r.stats.render())
                    })));
                }
                panel.child(col)
            }
            TooltipContent::Emotes(emotes) => {
                // Stacked preview (like the chat) followed by one line per emote.
                let h = 84.0;
                let base_w = emotes
                    .iter()
                    .map(|e| crate::images::width_for(&e.preview_url, h, e.width / e.height.max(1.0)))
                    .fold(h, f32::max);
                let stack = div().relative().w(px(base_w)).h(px(h)).children(emotes.iter().map(|e| {
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .justify_center()
                        .child(crate::images::remote_image(
                            e.preview_url.clone(),
                            crate::images::width_for(&e.preview_url, h, e.width / e.height.max(1.0)),
                            h,
                            0.0,
                        ))
                }));
                panel.flex().flex_col().items_center().gap_2().max_w(px(360.)).child(stack).children(emotes.iter().map(|e| {
                    let mut lines = div().flex().flex_col().items_center().child(
                        div().font_weight(FontWeight::SEMIBOLD).child(e.name.clone()),
                    );
                    lines = lines.child(div().text_color(c(pal().muted)).text_size(px(11.)).child(scope_label(e)));
                    if let Some(owner) = &e.owner {
                        lines = lines.child(div().text_color(c(pal().faint)).text_size(px(11.)).child(format!("by {owner}")));
                    }
                    lines
                }))
            }
            TooltipContent::Badge(b) => panel
                .flex()
                .flex_col()
                .items_center()
                .gap_1()
                .child(crate::images::remote_image(b.preview_url.clone(), 54., 54., 4.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(b.title.clone()))
                .child(div().text_color(c(pal().muted)).text_size(px(11.)).child(format!("{} badge", b.provider.label()))),
            TooltipContent::Image { url, caption } => {
                let h = 220.0;
                let w = crate::images::width_for(url, h, 16.0 / 9.0).min(400.0);
                panel
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(crate::images::remote_image(url.clone(), w, h, 6.))
                    .child(div().text_color(c(pal().muted)).max_w(px(w)).truncate().child(caption.clone()))
            }
            TooltipContent::Link(p) => {
                // Full width only when there's a picture or a description to fill it; a bare title and address keep the card small.
                let roomy = p.thumbnail.is_some() || p.description.is_some();
                let mut col = panel.flex().flex_col().gap_1().when(roomy, |d| d.w(px(360.))).when(!roomy, |d| d.min_w(px(140.)).max_w(px(360.)));
                if let Some(thumb) = &p.thumbnail {
                    // Emotes keep their own shape at a smaller size; page images fill the card width.
                    let h = if p.site == "7TV" { 112. } else { 194. };
                    let w = crate::images::width_for(thumb, h, if p.site == "7TV" { 1. } else { 344. / 194. }).min(344.);
                    col = col.child(div().w_full().flex().justify_center().child(crate::images::remote_image(thumb.clone(), w, h, 6.)));
                }
                col = col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_color(c(pal().muted))
                        .text_size(px(11.))
                        .when_some(p.icon.clone().filter(|i| !crate::images::failed(i)), |d, i| d.child(crate::ui::embed::favicon_el(&i, 12.)))
                        .child(p.site.clone()),
                );
                if let Some(t) = &p.title {
                    col = col.child(div().font_weight(FontWeight::SEMIBOLD).line_clamp(3).child(t.clone()));
                }
                if let Some(a) = &p.author {
                    col = col.child(div().text_color(c(pal().text_dim)).child(a.clone()));
                }
                if let Some(d) = &p.description {
                    col = col.child(div().text_color(c(pal().text_dim)).line_clamp(4).child(d.clone()));
                }
                if !p.facts.is_empty() {
                    col = col.child(div().text_color(c(pal().muted)).child(p.facts.join(" · ")));
                }
                col.child(div().text_color(c(pal().faint)).text_size(px(11.)).truncate().child(p.url.clone()))
            }
        }
    }
}

/// A compact pill-shaped toggle used in dialogs and settings.
pub fn pill(id: impl Into<gpui_kit::ElementId>, label: impl Into<SharedString>, active: bool) -> gpui_kit::Stateful<Div> {
    let label: SharedString = label.into();
    div()
        .id(id.into())
        .px_2p5()
        .py_1()
        .rounded_full()
        .text_size(px(12.))
        .cursor_pointer()
        .border_1()
        .when(active, |d| d.bg(c(pal().accent_soft)).border_color(c(pal().accent)).text_color(c(pal().text)))
        .when(!active, |d| d.bg(c(pal().elevated)).border_color(c(pal().border)).text_color(c(pal().text_dim)))
        .hover(|s| s.bg(c(pal().elevated_2)))
        // One with only a picture has no empty line of text.
        .when(!label.is_empty(), |d| d.child(label))
}

/// Primary / secondary buttons.
pub fn button(id: impl Into<gpui_kit::ElementId>, label: impl Into<SharedString>, primary: bool) -> gpui_kit::Stateful<Div> {
    div()
        .id(id.into())
        .px_3()
        .py(px(6.))
        .rounded(px(6.))
        .text_size(px(13.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_1p5()
        .when(primary, |d| d.bg(c(pal().accent)).text_color(c(pal().on_accent)).hover(|s| s.opacity(0.9)))
        .when(!primary, |d| {
            d.bg(c(pal().elevated_2)).text_color(c(pal().text)).border_1().border_color(c(pal().border)).hover(|s| s.bg(c(pal().border)))
        })
        .child(label.into())
}

pub fn icon_button(id: impl Into<gpui_kit::ElementId>, icon_name: &str, size: f32) -> gpui_kit::Stateful<Div> {
    div()
        .id(id.into())
        .flex_none()
        .p_1()
        .rounded(px(5.))
        .cursor_pointer()
        .hover(|s| s.bg(c(pal().hover)))
        .child(icon(icon_name, size, pal().muted))
}
