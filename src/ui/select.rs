//! Selecting text in chat messages with the mouse.
//!
//! A message is drawn as a row of separate words and emotes, so the selection runs over those pieces: each row keeps a list of what it drew ([`SelectRow`]) and works out from it what lies between where the mouse went down and where it is now. In a list of messages it can run over several of them. One selection exists at a time.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Bounds, ClipboardItem, DispatchPhase, Hsla, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, SharedString, Styled,
    StyledText, TextLayout, WindowId, HitboxBehavior, canvas, div,
};

use crate::model::ChatMessage;
use crate::ui::theme::*;

/// A place in a row: which piece, and how many bytes into its text.
type Place = (usize, usize);

/// Where a selection starts or ends.
#[derive(Clone)]
struct End {
    row: String,
    at: Place,
    /// What that row's pieces say.
    texts: Vec<SharedString>,
}

struct Selection {
    window: WindowId,
    /// The list it's in.
    scope: String,
    from: End,
    to: End,
    dragging: bool,
    /// Made by dragging, not by clicking twice.
    dragged: bool,
    text: String,
}

/// Which pieces of which rows are selected, first to last.
#[derive(Clone, Copy)]
struct Span {
    from: (isize, Place),
    to: (isize, Place),
}

/// For two rows of a list: whether the first comes first, and the text of each message between them.
pub type Between = Rc<dyn Fn(&str, &str, &App) -> Option<(bool, Vec<String>)>>;

/// A list of messages whose text can be selected across rows.
#[derive(Clone)]
pub struct SelectList {
    scope: String,
    span: Option<Span>,
    between: Between,
}

/// Tells a message apart from the others in its list.
fn key(m: &ChatMessage) -> String {
    if m.id.is_empty() { m.received_at.timestamp_micros().to_string() } else { m.id.clone() }
}

fn is(m: &ChatMessage, key: &str) -> bool {
    if m.id.is_empty() { m.received_at.timestamp_micros().to_string() == key } else { m.id == key }
}

/// A whole message as it's copied.
fn line(m: &ChatMessage) -> String {
    let system = m.system_text.as_ref().map(|s| s.to_string()).unwrap_or_default();
    let said = m.plain_text.strip_prefix(system.as_str()).unwrap_or(&m.plain_text).trim();
    let said = match &m.author {
        Some(a) if !said.is_empty() => format!("{}: {said}", a.display_name),
        _ => said.to_string(),
    };
    [system, said].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ")
}

/// The messages between two rows, for [`Between`].
pub fn between<'a>(messages: impl Iterator<Item = &'a std::sync::Arc<ChatMessage>>, a: &str, b: &str) -> Option<(bool, Vec<String>)> {
    let mut first = None;
    let mut out = Vec::new();
    for m in messages {
        let (is_a, is_b) = (is(m, a), is(m, b));
        match first {
            None if is_a || is_b => first = Some(is_a),
            None => {}
            Some(a_first) if (a_first && is_b) || (!a_first && is_a) => return Some((a_first, out)),
            Some(_) => out.push(line(m)),
        }
    }
    None
}

impl SelectList {
    pub fn new<'a>(scope: String, messages: impl Iterator<Item = &'a std::sync::Arc<ChatMessage>>, between: Between) -> Self {
        let span = SELECTION.with(|s| {
            let s = s.borrow();
            let s = s.as_ref().filter(|s| s.scope == scope && !s.text.is_empty())?;
            let (mut from, mut to) = (None, None);
            for (ix, m) in messages.enumerate() {
                if from.is_none() && is(m, &s.from.row) {
                    from = Some(ix as isize);
                }
                if to.is_none() && is(m, &s.to.row) {
                    to = Some(ix as isize);
                }
                if from.is_some() && to.is_some() {
                    break;
                }
            }
            if from.is_none() && to.is_none() {
                return None;
            }
            // A row that's gone was one of the oldest.
            let (a, b) = ((from.unwrap_or(-1), s.from.at), (to.unwrap_or(-1), s.to.at));
            Some(if a <= b { Span { from: a, to: b } } else { Span { from: b, to: a } })
        });
        Self { scope, span, between }
    }

    /// The row for message `ix`.
    pub fn row(&self, m: &ChatMessage, ix: usize) -> Rc<SelectRow> {
        Rc::new(SelectRow { scope: self.scope.clone(), key: key(m), ix: ix as isize, span: self.span, between: Some(self.between.clone()), head: Cell::new(0), pieces: Default::default() })
    }
}

thread_local! {
    static SELECTION: RefCell<Option<Selection>> = const { RefCell::new(None) };
}

/// Copies the selection with Ctrl+C, whatever has the keyboard.
pub fn init(cx: &mut App) {
    cx.intercept_keystrokes(|ev, window, cx| {
        let (key, m) = (ev.keystroke.key.as_str(), &ev.keystroke.modifiers);
        let here = SELECTION.with(|s| s.borrow().as_ref().filter(|s| s.window == window.window_handle().window_id() && !s.text.is_empty()).map(|s| s.text.clone()));
        let Some(text) = here else { return };
        if key == "c" && m.secondary(cx) && !m.shift && !m.alt {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            cx.stop_propagation();
        } else if (key == "a" && m.secondary(cx)) || (m.shift && matches!(key, "left" | "right" | "up" | "down" | "home" | "end")) {
            // Selecting in a text box takes over.
            clear();
            cx.refresh_windows();
        }
    })
    .detach();
}

/// Goes in each window with messages: any left click drops the selection, and one on a message then starts a new one.
pub fn watch() -> impl IntoElement {
    canvas(
        |_, _, _| (),
        |_, _, window, _| {
            window.on_mouse_event(|ev: &MouseDownEvent, phase, _, cx| {
                if phase == DispatchPhase::Capture && ev.button == MouseButton::Left && clear() {
                    cx.refresh_windows();
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Whether the mouse was just dragged over text, so letting go isn't a click on what's under it.
pub fn dragged() -> bool {
    SELECTION.with(|s| s.borrow().as_ref().is_some_and(|s| s.dragged && !s.text.is_empty()))
}

/// Whether text is being selected right now.
pub fn dragging() -> bool {
    SELECTION.with(|s| s.borrow().as_ref().is_some_and(|s| s.dragging && !s.text.is_empty()))
}

/// The colour behind selected text.
fn mark() -> Hsla {
    Hsla::from(c(pal().accent)).opacity(0.4)
}

/// The selected text, if there is any.
pub fn text() -> Option<String> {
    SELECTION.with(|s| s.borrow().as_ref().map(|s| s.text.clone())).filter(|t| !t.is_empty())
}

/// Drop the selection. Returns whether there was one.
pub fn clear() -> bool {
    SELECTION.with(|s| s.borrow_mut().take()).is_some()
}

enum Shape {
    Word(TextLayout),
    /// Selected as a whole: emotes, links, mentions.
    Whole(Rc<Cell<Bounds<Pixels>>>),
}

struct Piece {
    text: SharedString,
    shape: Shape,
    /// Clicking it does something each time, so clicks don't select.
    button: bool,
}

impl Piece {
    fn bounds(&self) -> Bounds<Pixels> {
        match &self.shape {
            Shape::Word(l) => l.bounds(),
            Shape::Whole(b) => b.get(),
        }
    }

    fn index_at(&self, at: Point<Pixels>) -> usize {
        match &self.shape {
            Shape::Word(l) => l.index_for_position(at).unwrap_or_else(|i| i).min(self.text.len()),
            Shape::Whole(b) => {
                if at.x < b.get().center().x { 0 } else { self.text.len() }
            }
        }
    }
}

impl Piece {
    /// Where part of it is: one box for each line it's on.
    fn parts(&self, range: std::ops::Range<usize>) -> Vec<Bounds<Pixels>> {
        let b = self.bounds();
        let Shape::Word(l) = &self.shape else { return vec![b] };
        let (Some(from), Some(to)) = (l.position_for_index(range.start), l.position_for_index(range.end)) else { return vec![b] };
        let height = l.line_height();
        let line = |left: Pixels, right: Pixels, top: Pixels| Bounds::from_corners(gpui_kit::point(left, top), gpui_kit::point(right, top + height));
        if to.y <= from.y {
            return vec![line(from.x, to.x, from.y)];
        }
        let mut out = vec![line(from.x, b.right(), from.y)];
        let mut y = from.y + height;
        while y + height / 2. < to.y {
            out.push(line(b.left(), b.right(), y));
            y += height;
        }
        out.push(line(b.left(), to.x, to.y));
        out
    }
}

/// Join boxes that follow each other into one per line, each line reaching down to the next.
fn lines_of(parts: Vec<Bounds<Pixels>>) -> Vec<Bounds<Pixels>> {
    let mut lines: Vec<Bounds<Pixels>> = Vec::new();
    for b in parts {
        let y = b.center().y;
        match lines.last_mut() {
            Some(l) if y > l.top() && y < l.bottom() && b.left() >= l.left() => *l = l.union(&b),
            _ => lines.push(b),
        }
    }
    for i in 1..lines.len() {
        let top = lines[i].top();
        let above = &mut lines[i - 1];
        if (top - above.bottom()).abs() < gpui_kit::px(16.) && top > above.top() {
            above.size.height = top - above.top();
        }
    }
    lines
}

/// One message's selectable pieces, collected as it is drawn.
pub struct SelectRow {
    scope: String,
    key: String,
    /// Its place in the list.
    ix: isize,
    span: Option<Span>,
    /// Set where the selection can go on into other rows.
    between: Option<Between>,
    /// How many pieces come before what was said.
    head: Cell<usize>,
    pieces: RefCell<Vec<Piece>>,
}

/// The text from one place to another, pieces separated by spaces.
fn text_between(pieces: &[SharedString], a: Place, b: Place) -> String {
    let (start, end) = if a <= b { (a, b) } else { (b, a) };
    let mut out = Vec::new();
    for (i, t) in pieces.iter().enumerate().take(end.0 + 1).skip(start.0) {
        let from = if i == start.0 { start.1 } else { 0 };
        let to = if i == end.0 { end.1 } else { t.len() };
        if let Some(part) = t.get(from..to).filter(|p| !p.is_empty()) {
            out.push(part);
        }
    }
    out.join(" ")
}

impl SelectRow {
    /// A row on its own.
    pub fn new(key: String) -> Rc<Self> {
        let span = SELECTION.with(|s| {
            let s = s.borrow();
            let s = s.as_ref().filter(|s| s.scope == key)?;
            let (a, b) = if s.from.at <= s.to.at { (s.from.at, s.to.at) } else { (s.to.at, s.from.at) };
            Some(Span { from: (0, a), to: (0, b) })
        });
        Rc::new(Self { scope: key.clone(), key, ix: 0, span, between: None, head: Cell::new(0), pieces: Default::default() })
    }

    /// The part of piece `ix` that is selected.
    fn selected(&self, ix: usize, len: usize) -> Option<std::ops::Range<usize>> {
        let Span { from, to } = self.span?;
        let (here, a, b) = ((self.ix, ix), (from.0, from.1.0), (to.0, to.1.0));
        if here < a || here > b {
            return None;
        }
        let start = if here == a { from.1.1 } else { 0 };
        let end = if here == b { to.1.1.min(len) } else { len };
        (start < end).then_some(start..end)
    }

    /// The mark behind what's selected, for under the row's text. Each line is one piece, so there are no seams between words.
    pub fn marks(self: &Rc<Self>) -> Option<AnyElement> {
        self.span?;
        let this = self.clone();
        let layer = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let parts = {
                    let pieces = this.pieces.borrow();
                    pieces.iter().enumerate().filter_map(|(ix, p)| Some(p.parts(this.selected(ix, p.text.len())?))).flatten().collect()
                };
                let scale = window.scale_factor();
                let snap = |v: Pixels| gpui_kit::px((f32::from(v) * scale).round() / scale);
                for b in lines_of(parts) {
                    let b = Bounds::from_corners(b.origin.map(snap), b.bottom_right().map(snap));
                    window.paint_quad(gpui_kit::fill(b, mark()));
                }
            },
        );
        Some(layer.absolute().size_0().into_any_element())
    }

    /// Draw a word.
    pub fn word(&self, word: &str) -> AnyElement {
        let text = SharedString::from(word.to_string());
        let mut pieces = self.pieces.borrow_mut();
        let el = StyledText::new(text.clone());
        pieces.push(Piece { text, shape: Shape::Word(el.layout().clone()), button: false });
        div().relative().child(el).into_any_element()
    }

    /// Like [`Self::whole`], for something that may be clicked many times in a row.
    pub fn button(&self, text: &str, el: AnyElement) -> AnyElement {
        let el = self.whole(text.to_string(), el);
        if let Some(p) = self.pieces.borrow_mut().last_mut() {
            p.button = true;
        }
        el
    }

    /// The author's name, before what they said.
    pub fn name(&self, text: String, el: AnyElement) -> AnyElement {
        let el = self.whole(text, el);
        self.head.set(self.pieces.borrow().len());
        el
    }

    /// Let `el` be selected as a whole, and copied as `text`.
    pub fn whole(&self, text: impl Into<SharedString>, el: AnyElement) -> AnyElement {
        let text = text.into();
        let mut pieces = self.pieces.borrow_mut();
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let seen = bounds.clone();
        pieces.push(Piece { text, shape: Shape::Whole(bounds), button: false });
        div()
            .relative()
            // A long link gives way instead of running off the edge.
            .max_w_full()
            .child(canvas(move |b, _, _| seen.set(b), |_, _, _, _| {}).absolute().inset_0())
            .child(el)
            .into_any_element()
    }

    /// The place nearest to `at`.
    fn place_at(&self, at: Point<Pixels>) -> Option<Place> {
        let pieces = self.pieces.borrow();
        // The line first, then the piece on it.
        let gap = |lo: Pixels, hi: Pixels, v: Pixels| if v < lo { f32::from(lo - v) } else if v > hi { f32::from(v - hi) } else { 0. };
        let (ix, piece) = pieces.iter().enumerate().min_by(|(_, a), (_, b)| {
            let rank = |p: &Piece| {
                let b = p.bounds();
                (gap(b.top(), b.bottom(), at.y), gap(b.left(), b.right(), at.x))
            };
            rank(a).partial_cmp(&rank(b)).unwrap_or(std::cmp::Ordering::Equal)
        })?;
        // Keep to the piece's own lines, so above or below still goes by the horizontal position.
        let b = piece.bounds();
        let y = at.y.clamp(b.top(), b.bottom() - gpui_kit::px(1.));
        Some((ix, piece.index_at(gpui_kit::point(at.x, y))))
    }

    fn end(&self, at: Place) -> End {
        End { row: self.key.clone(), at, texts: self.pieces.borrow().iter().map(|p| p.text.clone()).collect() }
    }

    fn select(&self, from: End, to: End, dragging: bool, window: WindowId, cx: &App) {
        let text = if from.row == to.row {
            text_between(&to.texts, from.at, to.at)
        } else {
            let Some((forward, between)) = self.between.as_ref().and_then(|f| f(&from.row, &to.row, cx)) else { return };
            let (a, b) = if forward { (&from, &to) } else { (&to, &from) };
            let last = (a.texts.len().saturating_sub(1), a.texts.last().map_or(0, |t| t.len()));
            let mut lines = vec![text_between(&a.texts, a.at, last)];
            lines.extend(between);
            lines.push(text_between(&b.texts, (0, 0), b.at));
            lines.retain(|l| !l.is_empty());
            lines.join("\n")
        };
        SELECTION.with(|s| *s.borrow_mut() = Some(Selection { window, scope: self.scope.clone(), from, to, dragging, dragged: dragging, text }));
    }

    /// Wrap the finished row so the mouse selects in it. `redraw` runs when the selection changed.
    pub fn wrap(self: Rc<Self>, row: AnyElement, redraw: impl Fn(&mut App) + 'static) -> AnyElement {
        let redraw = Rc::new(redraw);
        let watch = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |_, hitbox, window, _| {
                let (this, changed, hit) = (self.clone(), redraw.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left || !hit.is_hovered(window) {
                        return;
                    }
                    let Some(at) = this.place_at(ev.position) else { return };
                    let (count, len, last) = {
                        let pieces = this.pieces.borrow();
                        (pieces.len(), pieces[at.0].text.len(), pieces.last().map_or(0, |p| p.text.len()))
                    };
                    if ev.click_count > 1 && this.pieces.borrow()[at.0].button {
                        return;
                    }
                    let (from, to, dragging) = match ev.click_count {
                        1 => (at, at, true),
                        // A word, then the whole message.
                        2 => ((at.0, 0), (at.0, len), false),
                        _ => ((if this.head.get() < count { this.head.get() } else { 0 }, 0), (count - 1, last), false),
                    };
                    this.select(this.end(from), this.end(to), dragging, window.window_handle().window_id(), cx);
                    changed(cx);
                });
                let (this, changed) = (self.clone(), redraw.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.pressed_button != Some(MouseButton::Left) {
                        return;
                    }
                    // In a list, the row beside the mouse takes it, as far as it isn't scrolled out.
                    let shown = hitbox.bounds.intersect(&hitbox.content_mask.bounds);
                    if this.between.is_some() && (ev.position.y < shown.top() || ev.position.y >= shown.bottom()) {
                        return;
                    }
                    let from = SELECTION.with(|s| s.borrow().as_ref().filter(|s| s.dragging && s.scope == this.scope).map(|s| (s.from.clone(), s.to.row == this.key, s.to.at)));
                    let Some((from, same, before)) = from else { return };
                    if let Some(to) = this.place_at(ev.position).filter(|to| !same || *to != before) {
                        this.select(from, this.end(to), true, window.window_handle().window_id(), cx);
                        changed(cx);
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, _, _, _| {
                    SELECTION.with(|s| {
                        if let Some(s) = s.borrow_mut().as_mut() {
                            s.dragging = false;
                        }
                    });
                });
            },
        );
        div().relative().w_full().cursor_text().child(row).child(watch.absolute().inset_0()).into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_each_line_once() {
        let b = |x: f32, y: f32, w: f32, h: f32| Bounds { origin: gpui_kit::point(gpui_kit::px(x), gpui_kit::px(y)), size: gpui_kit::size(gpui_kit::px(w), gpui_kit::px(h)) };
        // Two words and a taller emote, then a word on the next line, a pixel lower.
        let lines = lines_of(vec![b(50., 10., 20., 18.), b(74., 10., 30., 18.), b(108., 5., 28., 28.), b(0., 34., 40., 18.)]);
        assert_eq!(lines, vec![b(50., 5., 86., 29.), b(0., 34., 40., 18.)]);
    }

    #[test]
    fn copies_parts_of_words() {
        let row = ["hello", "Kappa", "wörld"].map(SharedString::from);
        assert_eq!(text_between(&row, (0, 2), (0, 4)), "ll");
        assert_eq!(text_between(&row, (0, 3), (2, 3)), "lo Kappa wö");
        // Dragging backwards selects the same.
        assert_eq!(text_between(&row, (2, 3), (0, 3)), "lo Kappa wö");
        // Stopping between two words takes nothing from the next.
        assert_eq!(text_between(&row, (0, 0), (1, 0)), "hello");
        assert_eq!(text_between(&row, (1, 1), (1, 1)), "");
    }

    #[test]
    fn copies_the_messages_between_two_rows() {
        let channel = crate::model::ChannelKey { platform: crate::model::Platform::Twitch, id: "1".into() };
        let messages: Vec<_> = ["a", "b", "c", "d"]
            .map(|t| {
                let mut m = ChatMessage::system(channel.clone(), t);
                m.id = t.into();
                std::sync::Arc::new(m)
            })
            .into();
        assert_eq!(between(messages.iter(), "a", "d"), Some((true, vec!["b".into(), "c".into()])));
        assert_eq!(between(messages.iter(), "c", "b"), Some((false, vec![])));
        // One of them is no longer loaded.
        assert_eq!(between(messages.iter(), "x", "b"), None);
    }
}
