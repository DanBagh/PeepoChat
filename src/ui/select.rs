//! Selecting text in a chat message with the mouse.
//!
//! A message is drawn as a row of separate words and emotes, so the selection runs over those pieces: each row keeps a list of what it drew ([`SelectRow`]) and works out from it what lies between where the mouse went down and where it is now. One selection exists at a time, within one message.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui_kit::{
    AnyElement, App, Bounds, DispatchPhase, HighlightStyle, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement, Pixels, Point, SharedString, Styled,
    StyledText, TextLayout, canvas, div, prelude::*,
};

use crate::ui::theme::*;

/// A place in a row: which piece, and how many bytes into its text.
type Place = (usize, usize);

struct Selection {
    row: String,
    from: Place,
    to: Place,
    dragging: bool,
    text: String,
}

thread_local! {
    static SELECTION: RefCell<Option<Selection>> = const { RefCell::new(None) };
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

/// One message's selectable pieces, collected as it is drawn.
pub struct SelectRow {
    key: String,
    pieces: RefCell<Vec<Piece>>,
}

/// The text from one place to another, pieces separated by spaces.
fn text_between(pieces: &[&str], a: Place, b: Place) -> String {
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
    pub fn new(key: String) -> Rc<Self> {
        Rc::new(Self { key, pieces: RefCell::new(Vec::new()) })
    }

    /// The part of piece `ix` that is selected.
    fn selected(&self, ix: usize, len: usize) -> Option<std::ops::Range<usize>> {
        SELECTION.with(|s| {
            let s = s.borrow();
            let s = s.as_ref().filter(|s| s.row == self.key)?;
            let (a, b) = if s.from <= s.to { (s.from, s.to) } else { (s.to, s.from) };
            if ix < a.0 || ix > b.0 {
                return None;
            }
            let from = if ix == a.0 { a.1 } else { 0 };
            let to = if ix == b.0 { b.1.min(len) } else { len };
            (from < to).then_some(from..to)
        })
    }

    /// Whether the selection goes on past piece `ix`.
    fn goes_on(&self, ix: usize) -> bool {
        SELECTION.with(|s| s.borrow().as_ref().is_some_and(|s| s.row == self.key && s.from.min(s.to).0 <= ix && s.from.max(s.to).0 > ix))
    }

    /// Mark the gap after a piece too, so the selection has no holes.
    fn bridge(&self, ix: usize) -> Option<AnyElement> {
        self.goes_on(ix).then(|| div().absolute().top_0().bottom_0().left_full().w(gpui_kit::px(lay().inline_gap)).bg(c(pal().accent_soft)).into_any_element())
    }

    /// Draw a word.
    pub fn word(&self, word: &str) -> AnyElement {
        let text = SharedString::from(word.to_string());
        let mut pieces = self.pieces.borrow_mut();
        let bridge = self.bridge(pieces.len());
        let marked = self.selected(pieces.len(), text.len());
        let el = StyledText::new(text.clone()).with_highlights(marked.map(|r| (r, HighlightStyle { background_color: Some(c(pal().accent_soft).into()), ..Default::default() })));
        pieces.push(Piece { text, shape: Shape::Word(el.layout().clone()) });
        div().relative().child(el).children(bridge).into_any_element()
    }

    /// Let `el` be selected as a whole, and copied as `text`.
    pub fn whole(&self, text: impl Into<SharedString>, el: AnyElement) -> AnyElement {
        let text = text.into();
        let mut pieces = self.pieces.borrow_mut();
        let bridge = self.bridge(pieces.len());
        let marked = self.selected(pieces.len(), text.len()).is_some();
        let bounds = Rc::new(Cell::new(Bounds::default()));
        let seen = bounds.clone();
        pieces.push(Piece { text, shape: Shape::Whole(bounds) });
        div()
            .relative()
            .when(marked, |d| d.bg(c(pal().accent_soft)))
            .child(canvas(move |b, _, _| seen.set(b), |_, _, _, _| {}).absolute().inset_0())
            .child(el)
            .children(bridge)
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

    fn select(&self, from: Place, to: Place, dragging: bool) {
        let pieces = self.pieces.borrow();
        let texts: Vec<&str> = pieces.iter().map(|p| p.text.as_ref()).collect();
        let text = text_between(&texts, from, to);
        SELECTION.with(|s| *s.borrow_mut() = Some(Selection { row: self.key.clone(), from, to, dragging, text }));
    }

    /// Wrap the finished row so the mouse selects in it. `redraw` runs when the selection changed.
    pub fn wrap(self: Rc<Self>, row: AnyElement, redraw: impl Fn(&mut App) + 'static) -> AnyElement {
        let redraw = Rc::new(redraw);
        let watch = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                // Only what isn't scrolled out of the list can be clicked.
                let shown = bounds.intersect(&window.content_mask().bounds);
                let (this, changed) = (self.clone(), redraw.clone());
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left || !shown.contains(&ev.position) {
                        return;
                    }
                    let Some(at) = this.place_at(ev.position) else { return };
                    let last = this.pieces.borrow().last().map_or(0, |p| p.text.len());
                    let count = this.pieces.borrow().len();
                    match ev.click_count {
                        1 => this.select(at, at, true),
                        // A word, then the whole message.
                        2 => {
                            let len = this.pieces.borrow()[at.0].text.len();
                            this.select((at.0, 0), (at.0, len), false);
                        }
                        _ => this.select((0, 0), (count - 1, last), false),
                    }
                    changed(cx);
                });
                let (this, changed) = (self.clone(), redraw.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let from = SELECTION.with(|s| s.borrow().as_ref().filter(|s| s.dragging && s.row == this.key).map(|s| (s.from, s.to)));
                    let Some((from, before)) = from else { return };
                    if ev.pressed_button != Some(MouseButton::Left) {
                        return;
                    }
                    if let Some(to) = this.place_at(ev.position).filter(|to| *to != before) {
                        this.select(from, to, true);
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
    fn copies_parts_of_words() {
        let row = ["hello", "Kappa", "wörld"];
        assert_eq!(text_between(&row, (0, 2), (0, 4)), "ll");
        assert_eq!(text_between(&row, (0, 3), (2, 3)), "lo Kappa wö");
        // Dragging backwards selects the same.
        assert_eq!(text_between(&row, (2, 3), (0, 3)), "lo Kappa wö");
        // Stopping between two words takes nothing from the next.
        assert_eq!(text_between(&row, (0, 0), (1, 0)), "hello");
        assert_eq!(text_between(&row, (1, 1), (1, 1)), "");
    }
}
