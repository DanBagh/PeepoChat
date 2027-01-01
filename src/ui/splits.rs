//! How splits share the window: columns beside each other, each with one or more chats stacked in it.
//!
//! The splits are one list, left to right and top to bottom; each says whether it starts a column or sits below the one before it.

use std::ops::Range;

use crate::ui::pane::DropSide;

/// A split's place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Slot {
    /// Width of its column, relative to the others. The column's first split has the say.
    pub width: f32,
    /// Height in its column, relative to the others there.
    pub height: f32,
    /// Below the split before it, in the same column.
    pub below: bool,
}

impl Default for Slot {
    fn default() -> Self {
        Self { width: 1., height: 1., below: false }
    }
}

/// The splits in each column.
pub fn columns(slots: &[Slot]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for (i, s) in slots.iter().enumerate() {
        match out.last_mut() {
            Some(c) if s.below => c.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

pub fn column_of(slots: &[Slot], ix: usize) -> Range<usize> {
    columns(slots).into_iter().find(|c| c.contains(&ix)).unwrap_or(ix..ix + 1)
}

/// Make room for a split on a side of `target`, and return where it goes.
pub fn insert(slots: &mut Vec<Slot>, target: usize, side: DropSide) -> usize {
    if slots.is_empty() {
        slots.push(Slot::default());
        return 0;
    }
    let target = target.min(slots.len() - 1);
    let column = column_of(slots, target);
    match side {
        DropSide::Top | DropSide::Bottom => {
            let height = slots[column.clone()].iter().map(|s| s.height).sum::<f32>() / column.len() as f32;
            let new = Slot { width: slots[column.start].width, height, below: true };
            let at = if side == DropSide::Top { target } else { target + 1 };
            slots.insert(at, new);
            if at == column.start {
                slots[at].below = false;
                slots[at + 1].below = true;
            }
            at
        }
        _ => {
            let all = columns(slots);
            let width = all.iter().map(|c| slots[c.start].width).sum::<f32>() / all.len() as f32;
            let at = if side == DropSide::Left { column.start } else { column.end };
            slots.insert(at, Slot { width, height: 1., below: false });
            at
        }
    }
}

/// Take a split out. The one below it takes over its column.
pub fn remove(slots: &mut Vec<Slot>, ix: usize) {
    let gone = slots.remove(ix);
    if let Some(next) = slots.get_mut(ix).filter(|n| n.below && !gone.below) {
        next.below = false;
        next.width = gone.width;
    }
}

/// Move the edge between two neighbours to `x`, out of `size` shared by all. Returns what the two get.
pub fn resize(shares: &[f32], i: usize, x: f32, size: f32, min: f32) -> Option<(f32, f32)> {
    if i + 1 >= shares.len() || size <= 0. {
        return None;
    }
    let total: f32 = shares.iter().sum();
    let start = shares[..i].iter().sum::<f32>() / total * size;
    let pair = (shares[i] + shares[i + 1]) / total * size;
    let min = min.min(pair / 2.);
    let first = (x - start).clamp(min, pair - min);
    Some((first / size * total, (pair - first) / size * total))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn below(slots: &[Slot]) -> Vec<bool> {
        slots.iter().map(|s| s.below).collect()
    }

    #[test]
    fn splits_go_where_they_are_dropped() {
        let mut s = Vec::new();
        assert_eq!(insert(&mut s, 0, DropSide::Right), 0);
        assert_eq!(insert(&mut s, 0, DropSide::Right), 1);
        // Below and above the first: one column of three, then the other.
        assert_eq!(insert(&mut s, 0, DropSide::Bottom), 1);
        assert_eq!(insert(&mut s, 0, DropSide::Top), 0);
        assert_eq!((below(&s), columns(&s)), (vec![false, true, true, false], vec![0..3, 3..4]));
        // Beside one in the stack is beside the whole stack.
        assert_eq!(insert(&mut s, 1, DropSide::Right), 3);
        assert_eq!(insert(&mut s, 2, DropSide::Left), 0);
        assert_eq!(columns(&s), vec![0..1, 1..4, 4..5, 5..6]);
    }

    #[test]
    fn closing_keeps_the_rest_together() {
        let mut s = vec![Slot { width: 3., ..Default::default() }, Slot { below: true, ..Default::default() }, Slot::default()];
        remove(&mut s, 0);
        assert_eq!((below(&s), s[0].width), (vec![false, false], 3.));
        let mut s = vec![Slot::default(), Slot { below: true, ..Default::default() }, Slot { below: true, ..Default::default() }];
        remove(&mut s, 1);
        assert_eq!(below(&s), vec![false, true]);
    }

    #[test]
    fn resizing_keeps_the_total() {
        assert_eq!(resize(&[1., 1.], 0, 300., 400., 100.), Some((1.5, 0.5)));
        assert_eq!(resize(&[1., 1.], 0, 390., 400., 100.), Some((1.5, 0.5)));
        assert_eq!(resize(&[1.], 0, 10., 400., 100.), None);
    }
}
