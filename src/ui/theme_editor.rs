//! Theme editor: change a copy of the current theme with a live preview next
//! to it. Nothing in the app changes until the theme is saved.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::{Context, Entity, EventEmitter, FontWeight, Hsla, IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Window, div, prelude::*, px};

use crate::config;
use crate::ui::theme::{self, Theme, c};
use crate::ui::widgets::{button, icon, pill};

pub enum ThemeEditorEvent {
    /// Back to the theme list (saved or not).
    Done,
}

/// Every colour, in groups, with a label: (group, [(key, label)]).
const GROUPS: &[(&str, &[(&str, &str)])] = &[
    ("Surfaces", &[("bg", "Chat background"), ("panel", "Sidebar and title bar"), ("elevated", "Cards and popups"), ("elevated_2", "Raised controls"), ("border", "Borders"), ("border_soft", "Soft borders"), ("hover", "Hover")]),
    ("Text", &[("text", "Text"), ("text_dim", "Secondary text"), ("muted", "Muted text"), ("faint", "Faint text"), ("timestamp", "Timestamps"), ("link", "Links")]),
    ("Accent", &[("accent", "Accent"), ("accent_soft", "Accent background"), ("on_accent", "Text on accent")]),
    ("Chat rows", &[("row_alt", "Alternate rows"), ("row_separator", "Row separators"), ("mention_bg", "Mention background"), ("mention_bar", "Mention bar"), ("mention_text", "Mention chip text"), ("first_msg_bg", "First message background"), ("first_msg_bar", "First message bar"), ("chip_bg", "Chip background"), ("chip_border", "Chip border")]),
    ("Status", &[("live", "Live"), ("live_text", "Viewer count"), ("success", "Success"), ("warning", "Warning"), ("danger", "Danger")]),
];

fn get_color(t: &Theme, key: &str) -> u32 {
    let v = serde_json::to_value(t.colors).unwrap_or_default();
    v.get(key).and_then(|s| s.as_str()).and_then(theme::hex::parse).unwrap_or(0)
}

fn set_color(t: &mut Theme, key: &str, hex: &str) -> bool {
    let Some(_) = theme::hex::parse(hex) else { return false };
    let mut v = serde_json::to_value(t.colors).unwrap_or_default();
    v[key] = serde_json::Value::String(hex.trim().to_string());
    match serde_json::from_value(v) {
        Ok(colors) => {
            t.colors = colors;
            true
        }
        Err(_) => false,
    }
}

fn hex_of(v: u32) -> String {
    if v & 0xFF == 0xFF { format!("#{:06X}", v >> 8) } else { format!("#{v:08X}") }
}

pub struct ThemeEditor {
    draft: Theme,
    name: Entity<InputState>,
    fields: Vec<(&'static str, Entity<InputState>)>,
    note: Option<(bool, String)>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<ThemeEditorEvent> for ThemeEditor {}

impl ThemeEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut draft = (*theme::th()).clone();
        let builtin = theme::builtin().iter().any(|b| b.name == draft.name) || draft.name == theme::SYSTEM_THEME;
        if builtin {
            draft.name = theme::unique_name(&format!("{} (custom)", draft.name));
            draft.author = String::new();
        }
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Theme name").default_value(draft.name.clone()));
        let mut subs = vec![cx.subscribe(&name, |this, input, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                this.draft.name = input.read(cx).value().trim().to_string();
                cx.notify();
            }
        })];
        let mut fields = Vec::new();
        for (_, items) in GROUPS {
            for (key, _) in *items {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("#RRGGBB").default_value(hex_of(get_color(&draft, key))));
                let k: &'static str = key;
                subs.push(cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
                    if let InputEvent::Change = ev {
                        let text = input.read(cx).value().to_string();
                        if set_color(&mut this.draft, k, &text) {
                            cx.notify();
                        }
                    }
                }));
                fields.push((k, input));
            }
        }
        Self { draft, name, fields, note: None, _subs: subs }
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.draft.name.trim().to_string();
        if name.is_empty() {
            self.note = Some((false, "Give the theme a name first.".into()));
            cx.notify();
            return;
        }
        if theme::builtin().iter().any(|b| b.name == name) || name == theme::SYSTEM_THEME {
            self.note = Some((false, format!("\"{name}\" is a built-in theme. Pick another name.")));
            cx.notify();
            return;
        }
        match theme::write_theme(&self.draft) {
            Ok(_) => {
                theme::apply(&name);
                config::save();
                theme::sync_kit(cx);
                cx.refresh_windows();
                cx.emit(ThemeEditorEvent::Done);
            }
            Err(e) => {
                self.note = Some((false, format!("Could not save the theme: {e:#}")));
                cx.notify();
            }
        }
    }

    fn stepper(&self, id: &'static str, label: &'static str, value: f32, step: f32, min: f32, max: f32, set: fn(&mut Theme, f32), cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::pal();
        let btn = |sid: String, glyph: &'static str| {
            div().id(SharedString::from(sid)).size(px(22.)).flex().items_center().justify_center().rounded(px(5.)).bg(c(p.elevated_2)).cursor_pointer().hover(|s| s.bg(c(p.hover))).child(icon(glyph, 12., p.text_dim))
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .py(px(3.))
            .child(div().flex_1().text_size(px(12.5)).child(label))
            .child(btn(format!("{id}-dec"), "minus").on_click(cx.listener(move |this, _, _, cx| {
                set(&mut this.draft, ((value - step).clamp(min, max) * 100.).round() / 100.);
                cx.notify();
            })))
            .child(div().w(px(44.)).text_center().text_size(px(12.5)).child(if step < 1. { format!("{value:.2}") } else { format!("{value:.0}") }))
            .child(btn(format!("{id}-inc"), "plus").on_click(cx.listener(move |this, _, _, cx| {
                set(&mut this.draft, ((value + step).clamp(min, max) * 100.).round() / 100.);
                cx.notify();
            })))
    }

    fn check(&self, id: &'static str, label: &'static str, value: bool, set: fn(&mut Theme, bool), cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::pal();
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .py(px(3.))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| {
                set(&mut this.draft, !value);
                cx.notify();
            }))
            .child(
                div()
                    .size(px(16.))
                    .rounded(px(4.))
                    .border_1()
                    .border_color(c(if value { p.accent } else { p.border }))
                    .when(value, |d| d.bg(c(p.accent)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(value, |d| d.child(icon("check", 11., p.on_accent))),
            )
            .child(div().text_size(px(12.5)).child(label))
    }
}

impl Render for ThemeEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = theme::pal();
        let mut controls = div().flex().flex_col().gap_3();
        controls = controls.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(div().text_size(px(12.)).text_color(c(p.text_dim)).child("Name"))
                .child(Input::new(&self.name)),
        );
        let mut ix = 0;
        for (group, items) in GROUPS {
            let mut g = div().flex().flex_col().gap(px(4.)).child(div().pt_1().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child(group.to_uppercase()));
            for (key, label) in *items {
                let (_, input) = &self.fields[ix];
                ix += 1;
                let col = get_color(&self.draft, key);
                g = g.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        // A checkerboard-free swatch: the colour over the draft background.
                        .child(div().flex_none().size(px(22.)).rounded(px(5.)).border_1().border_color(c(p.border)).bg(c(self.draft.colors.bg)).child(div().size_full().rounded(px(4.)).bg(c(col))))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).child(*label))
                        .child(div().w(px(104.)).flex_none().child(Input::new(input))),
                );
            }
            controls = controls.child(g);
        }
        // Where the sidebar goes is your setting, not the theme's; it's here too so you can see each edge in the preview.
        let edge = config::config().read().settings.sidebar_side;
        let mut sides = div().flex().flex_wrap().gap_1();
        for (i, s) in config::SidebarSide::ALL.into_iter().enumerate() {
            sides = sides.child(pill(("te-side", i), s.label(), s == edge).on_click(cx.listener(move |_, _, _, cx| {
                config::config().write().settings.sidebar_side = s;
                config::save();
                cx.refresh_windows();
            })));
        }
        // Spacing presets: the default sizes, or Classic Compact's denser ones.
        let compact = theme::builtin().into_iter().find(|t| t.name == "Classic Compact").map(|t| t.layout).unwrap_or_default();
        let same = |a: &theme::Layout, b: &theme::Layout| serde_json::to_value(a).ok() == serde_json::to_value(b).ok();
        let presets = [("Normal", theme::Layout::default()), ("Compact", compact)];
        let mut spacing = div().flex().flex_wrap().gap_1();
        for (i, (name, layout)) in presets.into_iter().enumerate() {
            let selected = same(&self.draft.layout, &layout);
            spacing = spacing.child(pill(("te-spacing", i), name, selected).on_click(cx.listener(move |this, _, _, cx| {
                let format = this.draft.layout.timestamp_format.take();
                this.draft.layout = theme::Layout { timestamp_format: format, ..layout.clone() };
                cx.notify();
            })));
        }
        let label = |s: &'static str| div().text_size(px(12.5)).child(s);
        controls = controls.child(
            div()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(div().pt_1().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child("LAYOUT"))
                .child(label("Sidebar position"))
                .child(sides)
                .child(label("Spacing"))
                .child(spacing),
        );
        let l = &self.draft.layout;
        controls = controls.child(
            div()
                .flex()
                .flex_col()
                .child(div().pt_1().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child("TEXT AND SPACING"))
                .child(self.stepper("chat-size", "Chat text size", l.chat_font_size, 1., 9., 28., |t, v| t.layout.chat_font_size = v, cx))
                .child(self.stepper("ui-size", "Interface text size", l.ui_font_size, 1., 9., 22., |t, v| t.layout.ui_font_size = v, cx))
                .child(self.stepper("line-height", "Line height", l.line_height, 0.05, 1.0, 2.2, |t, v| t.layout.line_height = v, cx))
                .child(self.stepper("side-pad", "Space at the sides", l.row_padding_x, 1., 0., 32., |t, v| t.layout.row_padding_x = v, cx))
                .child(self.stepper("row-pad", "Space between messages", l.row_padding_y, 0.5, 0., 12., |t, v| t.layout.row_padding_y = v, cx))
                .child(self.stepper("emote-h", "Emote height", l.emote_height, 2., 16., 64., |t, v| t.layout.emote_height = v, cx))
                .child(self.stepper("radius", "Corner radius", l.radius, 1., 0., 16., |t, v| t.layout.radius = v, cx))
                .child(self.stepper("bar-size", "Sidebar size", l.sidebar_compact_width, 2., 40., 72., |t, v| t.layout.sidebar_compact_width = v, cx))
                .child(self.stepper("header-h", "Chat header height", l.header_height, 2., 24., 48., |t, v| t.layout.header_height = v, cx))
                .child(self.check("alt-rows", "Alternate row backgrounds", l.alternate_rows, |t, v| t.layout.alternate_rows = v, cx))
                .child(self.check("separators", "Lines between messages", l.row_separators, |t, v| t.layout.row_separators = v, cx))
                .child(self.check("bold-names", "Bold names", l.bold_names, |t, v| t.layout.bold_names = v, cx))
                .child(self.check("colon", "Colon after names", l.colon_after_name, |t, v| t.layout.colon_after_name = v, cx))
                .child(self.check("light", "Light theme (darkens bright name colours)", self.draft.light, |t, v| t.light = v, cx)),
        );

        let note = self.note.clone();
        let footer = div()
            .flex()
            .items_center()
            .gap_2()
            .pt_3()
            .border_t_1()
            .border_color(c(p.border_soft))
            .when_some(note, |d, (ok, text)| d.child(div().flex_1().text_size(px(12.)).text_color(c(if ok { p.muted } else { p.danger })).child(text)))
            .child(div().flex_1())
            .child(button("te-cancel", "Cancel", false).on_click(cx.listener(|_, _, _, cx| cx.emit(ThemeEditorEvent::Done))))
            .child(button("te-save", "Save and use", true).on_click(cx.listener(|this, _, _, cx| this.save(cx))));

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            // Enter saves, Esc cancels, as the footer buttons do.
            .on_key_down(cx.listener(|this, ev: &gpui_kit::KeyDownEvent, _, cx| {
                if ev.keystroke.modifiers.modified() {
                    return;
                }
                match ev.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        cx.emit(ThemeEditorEvent::Done);
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.save(cx);
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .gap_4()
                    .child(div().id("te-controls").w(px(330.)).flex_none().h_full().overflow_y_scroll().pr_2().child(controls))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .child(div().text_size(px(11.)).font_weight(FontWeight::BOLD).text_color(c(p.muted)).child("PREVIEW"))
                            .child(preview(&self.draft))
                            .child(div().text_size(px(11.5)).text_color(c(p.faint)).child("Save to use it.")),
                    ),
            )
            .child(footer)
    }
}

/// Darken bright name colours on light themes, as the chat does.
fn name_col(t: &Theme, v: u32) -> Hsla {
    let mut col = theme::rgba(v);
    if t.light {
        let lum = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
        if lum > 0.45 {
            let k = 0.45 / lum;
            col = gpui_kit::Rgba { r: col.r * k, g: col.g * k, b: col.b * k, a: col.a };
        }
    }
    col.into()
}

/// A small mock of the app drawn entirely with `t`, independent of the
/// active theme.
fn preview(t: &Theme) -> impl IntoElement {
    let k = &t.colors;
    let l = &t.layout;
    let font: SharedString = t.fonts.chat.clone().into();
    let ui_font: SharedString = t.fonts.ui.clone().into();
    let row = |ix: usize, time: &str, name: &str, name_color: u32, body: Vec<gpui_kit::AnyElement>| {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(l.inline_gap))
            .px(px(l.row_padding_x))
            .py(px(l.row_padding_y))
            .when(l.alternate_rows && ix % 2 == 1, |d| d.bg(c(k.row_alt)))
            .when(l.row_separators, |d| d.border_b_1().border_color(c(k.row_separator)))
            .child(div().text_size(px(l.chat_font_size * 0.8)).text_color(c(k.timestamp)).child(time.to_string()))
            .child(div().font_weight(if l.bold_names { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).text_color(name_col(t, name_color)).child(if l.colon_after_name { format!("{name}:") } else { name.to_string() }))
            .children(body)
    };
    let text = |s: &str| div().text_color(c(k.text)).child(s.to_string()).into_any_element();
    let emote = |col: u32| div().size(px(l.emote_height * 0.8)).rounded(px(6.)).bg(c(col)).into_any_element();
    let chip = |s: &str| div().px_1p5().rounded(px(l.radius.min(8.))).bg(c(k.chip_bg)).border_1().border_color(c(k.chip_border)).text_color(c(k.link)).child(s.to_string()).into_any_element();
    let mention = |s: &str| div().px_1().rounded(px(4.)).bg(c(k.accent_soft)).text_color(c(k.mention_text)).child(s.to_string()).into_any_element();

    // Rounded avatar with a live dot, a platform badge and, for the open chat, the accent bar beside it.
    let edge = config::config().read().settings.sidebar_side;
    let avatar = |col: u32, live: bool, open: bool, badge: u32| {
        let mark = div().absolute().bg(c(k.accent));
        let mark = match edge {
            config::SidebarSide::Left => mark.left_0().top(px(6.)).bottom(px(6.)).w(px(3.)).rounded_r(px(2.)),
            config::SidebarSide::Right => mark.right_0().top(px(6.)).bottom(px(6.)).w(px(3.)).rounded_l(px(2.)),
            config::SidebarSide::Top => mark.top(px(-6.)).left(px(6.)).right(px(6.)).h(px(3.)).rounded_b(px(2.)),
            config::SidebarSide::Bottom => mark.bottom(px(-6.)).left(px(6.)).right(px(6.)).h(px(3.)).rounded_t(px(2.)),
        };
        div()
            .relative()
            .flex_none()
            .flex()
            .justify_center()
            .when(!edge.horizontal(), |d| d.w_full())
            .when(edge.horizontal(), |d| d.px(px(4.)))
            .when(open, |d| d.child(mark))
            .child(
                div()
                    .relative()
                    .size(px(32.))
                    .child(div().size_full().rounded(px(l.radius + 4.)).bg(c(col)).when(open, |d| d.border_2().border_color(c(k.accent))))
                    .when(live, |d| d.child(div().absolute().top(px(-1.)).right(px(-1.)).size(px(9.)).rounded_full().bg(c(k.live)).border_2().border_color(c(k.panel))))
                    .child(div().absolute().bottom(px(-2.)).right(px(-2.)).size(px(12.)).rounded(px(3.)).bg(c(badge)).border_2().border_color(c(k.panel))),
            )
    };
    let edge = config::config().read().settings.sidebar_side;
    let across = edge.horizontal();
    let bar = (l.sidebar_compact_width - 4.).max(36.);
    let sidebar = div().flex_none().bg(c(k.panel)).border_color(c(k.border_soft)).flex().items_center().gap_2();
    let sidebar = match edge {
        config::SidebarSide::Left => sidebar.w(px(bar)).h_full().border_r_1(),
        config::SidebarSide::Right => sidebar.w(px(bar)).h_full().border_l_1(),
        config::SidebarSide::Top => sidebar.h(px(bar)).w_full().border_b_1(),
        config::SidebarSide::Bottom => sidebar.h(px(bar)).w_full().border_t_1(),
    };
    let sidebar = if across { sidebar.px_1p5() } else { sidebar.flex_col().pt_1p5().pb_2() };
    let tools = div().flex().gap(px(2.)).when(across, |d| d.flex_col()).child(icon("search", 12., k.muted)).child(icon("list-filter", 12., k.muted));
    let mentions = div().flex().justify_center().items_center().border_color(c(k.border_soft)).when(!across, |d| d.pt_1().w_full().border_t_1()).when(across, |d| d.pl_1p5().h_full().border_l_1()).child(icon("at-sign", 15., k.muted));
    let sidebar = sidebar
        .child(tools)
        .child(avatar(k.elevated_2, true, true, 0x9146FFFF))
        .child(avatar(k.elevated_2, true, false, 0x53FC18FF))
        .child(avatar(k.elevated_2, false, false, 0x9146FFFF))
        .child(div().flex_none().size(px(32.)).rounded_full().flex().items_center().justify_center().bg(c(k.elevated)).child(icon("plus", 15., k.accent)))
        .child(div().flex_1())
        .child(mentions);

    // The button that hides the sidebar, where the app shows it.
    let handle = |turn: f32| {
        div().flex_none().size(px(20.)).flex().items_center().justify_center().child(
            gpui_kit::svg().path("icons/chevrons-left.svg").size(px(13.)).text_color(c(k.text_dim)).with_transformation(gpui_kit::Transformation::rotate(gpui_kit::radians(turn * std::f32::consts::PI))),
        )
    };
    let header = div()
        .flex()
        .items_center()
        .gap_2()
        .h(px(l.header_height.min(44.)))
        .px_3()
        .when(edge == config::SidebarSide::Top, |d| d.pl_1p5().child(handle(0.5)))
        .border_b_2()
        .border_color(c(k.accent))
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(k.text)).child("peepo"))
        .child(div().size(px(10.)).rounded(px(2.)).bg(c(0x9146FFFF)))
        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(c(k.muted)).child("Just chatting with chat"))
        .child(icon("x", 13., k.muted));

    let messages = div()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_hidden()
        .font_family(font)
        .text_size(px(l.chat_font_size))
        .line_height(gpui_kit::relative(l.line_height))
        .child(row(0, "12:01", "forsen_fan", 0x5DADE2FF, vec![text("this theme looks clean"), emote(k.accent)]))
        .child(row(1, "12:01", "moonmoon", 0xF5B041FF, vec![text("check"), chip("7tv.app")]))
        .child(
            div()
                .relative()
                .bg(c(k.mention_bg))
                .child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(c(k.mention_bar)))
                .child(row(2, "12:02", "xqcL", 0xE74C3CFF, vec![mention("@you"), text("are you watching?")])),
        )
        .child(
            div()
                .relative()
                .bg(c(k.first_msg_bg))
                .child(div().absolute().left_0().top_0().bottom_0().w(px(2.)).bg(c(k.first_msg_bar)))
                .child(row(3, "12:02", "newviewer", 0x58D68DFF, vec![text("first time here, hi!")])),
        )
        .child(row(4, "12:03", "longnamedchatter", 0xBB8FCEFF, vec![div().text_color(c(k.link)).underline().child("https://example.com").into_any_element()]))
        .child(div().px(px(l.row_padding_x)).py(px(l.row_padding_y)).text_color(c(k.muted)).text_size(px(l.chat_font_size * 0.9)).child("peepo is now live!"))
        .child(row(5, "12:04", "pogchamp", 0xEC7063FF, vec![text("LETS GO"), emote(k.warning), emote(k.success)]));

    let popup = div()
        .absolute()
        .right(px(12.))
        .bottom(px(74.))
        .w(px(170.))
        .p_2()
        .rounded(px(l.radius + 2.))
        .bg(c(k.elevated))
        .border_1()
        .border_color(c(k.border))
        .shadow_lg()
        .flex()
        .flex_col()
        .gap_1()
        .text_size(px(11.5))
        .child(div().font_weight(FontWeight::SEMIBOLD).text_color(c(k.text)).child("12.4K watching"))
        .child(div().text_color(c(k.text_dim)).child("Twitch · 10.1K"))
        .child(div().px_1().rounded(px(4.)).bg(c(k.hover)).text_color(c(k.text_dim)).child("Kick · 2.3K (hovered)"))
        .child(div().text_color(c(k.faint)).child("Click to open the stream"));

    let latest = div()
        .absolute()
        .bottom(px(44.))
        .left_0()
        .right_0()
        .flex()
        .justify_center()
        .child(div().flex().items_center().gap_1().px_2p5().py_1().rounded_full().bg(c(k.accent)).text_size(px(11.5)).text_color(c(k.on_accent)).child(icon("arrow-down", 12., k.on_accent)).child("Latest"));

    let composer = div()
        .flex()
        .items_center()
        .gap_1p5()
        .px_1p5()
        .pb_1p5()
        .pt_1()
        .when(edge == config::SidebarSide::Left, |d| d.child(handle(0.)))
        .when(edge == config::SidebarSide::Bottom, |d| d.child(handle(-0.5)))
        .child(
            div()
                .flex_1()
                .h(px(32.))
                .px_2()
                .flex()
                .items_center()
                .rounded(px(l.radius))
                .bg(c(k.elevated))
                .border_1()
                .border_color(c(k.accent))
                .child(div().flex_1().truncate().text_size(px(12.)).text_color(c(k.faint)).child("Send message as you…"))
                .child(icon("face-slightly-smiling", 15., k.muted)),
        )
        .child(div().p(px(7.)).child(icon("send", 15., k.muted)))
        .when(edge == config::SidebarSide::Right, |d| d.child(handle(1.)));

    div()
        .flex_1()
        .min_h(px(380.))
        .flex()
        .flex_col()
        .rounded(px(10.))
        .overflow_hidden()
        .border_1()
        .border_color(c(k.border))
        .font_family(ui_font)
        .text_size(px(l.ui_font_size))
        .text_color(c(k.text))
        .child(div().h(px(28.)).flex_none().flex().items_center().px_2().gap_1p5().bg(c(k.panel)).border_b_1().border_color(c(k.border_soft)).child(div().size(px(10.)).rounded_full().bg(c(k.accent))).child(div().text_size(px(11.)).text_color(c(k.muted)).child("PeepoChat")))
        .child(
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .when(across, |d| d.flex_col())
                .map(|d| {
                    let chat = div().relative().flex_1().min_w_0().min_h_0().flex().flex_col().bg(c(k.bg)).child(header).child(messages).child(composer).child(latest).child(popup);
                    match edge {
                        config::SidebarSide::Left | config::SidebarSide::Top => d.child(sidebar).child(chat),
                        _ => d.child(chat).child(sidebar),
                    }
                }),
        )
        .child(
            div()
                .flex()
                .gap_3()
                .px_3()
                .py_1p5()
                .bg(c(k.panel))
                .text_size(px(11.))
                .child(div().text_color(c(k.success)).child("● Connected"))
                .child(div().text_color(c(k.warning)).child("● Reconnecting"))
                .child(div().text_color(c(k.danger)).child("● Error")),
        )
}
