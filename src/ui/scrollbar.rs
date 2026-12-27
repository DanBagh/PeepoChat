//! A thin draggable scrollbar for virtualized chat lists (`ListState`).

use gpui_kit::{
    Bounds, DispatchPhase, IntoElement, ListState, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Styled, canvas, fill, point, px, size,
};

use crate::ui::theme::*;

/// Grab offset (px from the thumb's top) of the scrollbar being dragged, by id.
fn drags() -> &'static parking_lot::Mutex<std::collections::HashMap<String, f32>> {
    static DRAGS: std::sync::OnceLock<parking_lot::Mutex<std::collections::HashMap<String, f32>>> = std::sync::OnceLock::new();
    DRAGS.get_or_init(Default::default)
}

/// Scrollbar laid over the right edge of a list. Hidden when everything fits.
/// Click the track to jump, drag the thumb to scroll.
pub fn list_scrollbar(id: impl Into<String>, state: &ListState) -> impl IntoElement {
    marked_scrollbar(id, state, Vec::new())
}

/// A scrollbar with marks on its track, each at a fraction of the way down.
pub fn marked_scrollbar(id: impl Into<String>, state: &ListState, marks: Vec<f32>) -> impl IntoElement {
    let state = state.clone();
    let id: String = id.into();
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<gpui_kit::Pixels>, _, window, _| {
            let vh = state.viewport_bounds().size.height;
            let max = state.max_offset_for_scrollbar().y;
            if max <= px(1.) || vh <= px(0.) {
                return;
            }
            let offset = (-state.scroll_px_offset_for_scrollbar().y).max(px(0.)).min(max);
            let track = bounds.size.height;
            let thumb_h = (track * (vh / (vh + max))).max(px(28.)).min(track);
            for at in &marks {
                let mark = Bounds::new(point(bounds.right() - px(8.), bounds.top() + (track - px(3.)) * *at), size(px(8.), px(3.)));
                window.paint_quad(fill(mark, c(pal().mention_bar)));
            }
            let travel = (track - thumb_h).max(px(1.));
            let thumb_top = bounds.top() + travel * (offset / max);
            let dragging = drags().lock().contains_key(&id);
            let hovered = bounds.contains(&window.mouse_position());
            let w = if dragging || hovered { px(7.) } else { px(4.) };
            let thumb = Bounds::new(point(bounds.right() - w - px(2.), thumb_top), size(w, thumb_h));
            let mut color = c(pal().text);
            color.a = if dragging { 0.45 } else if hovered { 0.32 } else { 0.16 };
            window.paint_quad(fill(thumb, color).corner_radii(px(3.5)));

            let view = window.current_view();
            let scroll_to = {
                let state = state.clone();
                move |y: gpui_kit::Pixels, grab: f32| {
                    let top = (y - bounds.top() - px(grab)).max(px(0.)).min(travel);
                    state.set_offset_from_scrollbar(point(px(0.), -(max * (top / travel))));
                }
            };
            {
                let (state, scroll_to, id) = (state.clone(), scroll_to.clone(), id.clone());
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, _, cx| {
                    if phase != DispatchPhase::Capture || ev.button != MouseButton::Left || !bounds.contains(&ev.position) {
                        return;
                    }
                    let grab = if thumb.contains(&ev.position) { f32::from(ev.position.y - thumb.top()) } else { f32::from(thumb_h) / 2. };
                    drags().lock().insert(id.clone(), grab);
                    state.scrollbar_drag_started();
                    scroll_to(ev.position.y, grab);
                    cx.stop_propagation();
                    cx.notify(view);
                });
            }
            {
                let id = id.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let grab = drags().lock().get(&id).copied();
                    match grab {
                        Some(grab) if ev.pressed_button == Some(MouseButton::Left) => {
                            scroll_to(ev.position.y, grab);
                            cx.notify(view);
                        }
                        // Widen on hover.
                        _ if bounds.contains(&ev.position) != hovered => cx.notify(view),
                        _ => {}
                    }
                });
            }
            let state = state.clone();
            window.on_mouse_event(move |ev: &MouseUpEvent, _, _, cx| {
                if ev.button == MouseButton::Left && drags().lock().remove(&id).is_some() {
                    state.scrollbar_drag_ended();
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .top_0()
    .bottom_0()
    .right_0()
    .w(px(12.))
}
