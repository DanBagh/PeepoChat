//! Scrolling with the middle mouse button, in anything that scrolls: hold it and move away from where it was pressed, or click it once to keep going until the next click.
//!
//! What's under the press gets ordinary scroll events, so no list needs to know about it.

use std::cell::RefCell;
use std::time::Duration;

use gpui_kit::*;

use crate::ui::theme::*;
use crate::ui::widgets::icon;

/// How far the mouse can move before it scrolls.
const DEAD_ZONE: f32 = 8.;
/// Scrolled at least this much at a time. A list at its newest message goes back to it after less.
const STEP: f32 = 2.;

struct Active {
    window: WindowId,
    anchor: Point<Pixels>,
    mouse: Point<Pixels>,
    started: crate::rt::Instant,
    /// Started by a quick click: keeps scrolling until the next click.
    sticky: bool,
    /// Scrolling still to do.
    due: Point<f32>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Active>> = const { RefCell::new(None) };
}

/// Pixels per frame with the mouse this far from where it started: faster than the distance grows.
fn speed(distance: f32) -> f32 {
    (distance.abs() - DEAD_ZONE).max(0.).powf(1.35) * 0.12 * distance.signum()
}

/// Whether letting go of the button after this long, this far away, leaves it scrolling.
fn keeps_going(held: Duration, moved: f32) -> bool {
    held < Duration::from_millis(250) && moved < 6.
}

fn on_in(id: WindowId) -> bool {
    ACTIVE.with_borrow(|a| a.as_ref().is_some_and(|a| a.window == id))
}

fn stop(window: &mut Window) {
    ACTIVE.take();
    window.refresh();
}

fn start(at: Point<Pixels>, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let started = crate::rt::Instant::now();
    ACTIVE.set(Some(Active { window: id, anchor: at, mouse: at, started, sticky: false, due: point(0., 0.) }));
    window.refresh();
    window
        .spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(16)).await;
                let on = cx.update(|window, cx| {
                    let step = ACTIVE.with_borrow_mut(|a| {
                        let a = a.as_mut().filter(|a| a.started == started)?;
                        let away = a.mouse - a.anchor;
                        a.due.x += speed(away.x.into());
                        a.due.y += speed(away.y.into());
                        let go = a.due.x.abs() >= STEP || a.due.y.abs() >= STEP;
                        Some((a.anchor, go.then(|| std::mem::take(&mut a.due))))
                    });
                    let Some((position, due)) = step else { return false };
                    if let Some(due) = due {
                        let delta = ScrollDelta::Pixels(point(px(-due.x), px(-due.y)));
                        window.dispatch_event(PlatformInput::Scroll(ScrollEvent { position, delta, ..Default::default() }), cx);
                    }
                    true
                });
                if !on.unwrap_or(false) {
                    break;
                }
            }
            // The window closed.
            if ACTIVE.with_borrow(|a| a.as_ref().is_some_and(|a| a.started == started)) {
                ACTIVE.take();
            }
        })
        .detach();
}

/// Goes in each window, before everything else in it: whatever has its own use for a middle click then gets it first.
pub fn watch(window: &Window) -> impl IntoElement {
    let id = window.window_handle().window_id();
    let anchor = ACTIVE.with_borrow(|a| a.as_ref().filter(|a| a.window == id).map(|a| a.anchor));
    let events = canvas(
        |_, _, _| (),
        move |_, _, window, _| {
            window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && on_in(id) {
                    // The click that ends it does nothing else.
                    cx.stop_propagation();
                    stop(window);
                } else if phase == DispatchPhase::Bubble && ev.button == MouseButton::Middle {
                    start(ev.position, window, cx);
                }
            });
            window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, _| {
                if phase == DispatchPhase::Capture && on_in(id) {
                    ACTIVE.with_borrow_mut(|a| {
                        if let Some(a) = a {
                            a.mouse = ev.position;
                        }
                    });
                }
            });
            window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, _| {
                if phase != DispatchPhase::Capture || ev.button != MouseButton::Middle || !on_in(id) {
                    return;
                }
                let done = ACTIVE.with_borrow_mut(|a| {
                    let Some(a) = a else { return false };
                    let away = ev.position - a.anchor;
                    a.sticky = !a.sticky && keeps_going(a.started.elapsed(), f32::from(away.x).abs().max(f32::from(away.y).abs()));
                    !a.sticky
                });
                if done {
                    stop(window);
                }
            });
        },
    )
    .absolute()
    .size_0();
    let marker = anchor.map(|at| {
        let p = pal();
        let circle = div().size(px(22.)).rounded_full().bg(c(p.elevated)).border_1().border_color(c(p.border)).flex().items_center().justify_center().child(icon("chevrons-up-down", 13., p.text_dim));
        deferred(anchored().position(at - point(px(11.), px(11.))).child(circle)).with_priority(4)
    });
    div().absolute().size_0().child(events).children(marker)
}

#[cfg(test)]
mod tests {
    use super::{DEAD_ZONE, Duration, keeps_going, speed};

    #[test]
    fn scrolls_faster_further_away() {
        assert_eq!(speed(0.), 0.);
        assert_eq!(speed(-DEAD_ZONE), 0.);
        assert!(speed(20.) > 0. && speed(-20.) < 0.);
        assert!(speed(200.) > 10. * speed(28.));
        assert!(keeps_going(Duration::from_millis(100), 2.));
        assert!(!keeps_going(Duration::from_millis(400), 2.) && !keeps_going(Duration::from_millis(100), 40.));
    }
}
