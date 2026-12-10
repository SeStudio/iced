//! Keyboard focus, activation and focus rings for interactive widgets.
use crate::core::keyboard;
use crate::core::renderer;
use crate::core::widget::operation::Focusable;
use crate::core::{Border, Color, Event, Rectangle, Shadow};

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static VISIBLE: AtomicBool = AtomicBool::new(false);
static HIDDEN: AtomicBool = AtomicBool::new(false);
static MOUSE_IS_FINGER: AtomicBool = AtomicBool::new(false);

/// Enable touch-style drag cancellation for compositors that deliver touches as mouse events.
pub fn set_mouse_is_finger(finger: bool) {
    MOUSE_IS_FINGER.store(finger, Ordering::Relaxed);
}

pub(crate) fn mouse_is_finger() -> bool {
    MOUSE_IS_FINGER.load(Ordering::Relaxed)
}
static RING: AtomicU32 = AtomicU32::new(0x4C8DFFFF);

/// Show the focus ring after keyboard or controller input.
pub fn set_visible(visible: bool) {
    VISIBLE.store(visible, Ordering::Relaxed);
}

/// Whether a focused widget draws its ring now.
pub fn visible() -> bool {
    VISIBLE.load(Ordering::Relaxed) && !HIDDEN.load(Ordering::Relaxed)
}

/// Temporarily suppress focus rings behind a modal.
pub fn hide_rings(hidden: bool) {
    HIDDEN.store(hidden, Ordering::Relaxed);
}

/// Set the focus ring color.
pub fn set_ring_color(color: Color) {
    let [r, g, b, a] = color.into_rgba8();
    RING.store(u32::from_be_bytes([r, g, b, a]), Ordering::Relaxed);
}

fn ring_color() -> Color {
    let [r, g, b, a] = RING.load(Ordering::Relaxed).to_be_bytes();
    Color::from_rgba8(r, g, b, f32::from(a) / 255.0)
}

static ACTIVATE: AtomicU64 = AtomicU64::new(0);
static CANCEL: AtomicU64 = AtomicU64::new(0);
/// Discard activation requests after this interval.
const REQUEST_MS: u64 = 400;

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn take(request: &AtomicU64) -> bool {
    let at = request.swap(0, Ordering::Relaxed);
    at != 0 && now_ms().saturating_sub(at) <= REQUEST_MS
}

/// Activate the focused control on its next event.
pub fn request_activation() {
    ACTIVATE.store(now_ms(), Ordering::Relaxed);
}

/// Request cancellation on the next event.
pub fn request_cancel() {
    CANCEL.store(now_ms(), Ordering::Relaxed);
}

/// Consume a pending cancellation left unhandled by a widget.
pub fn cancel_unclaimed() -> bool {
    take(&CANCEL)
}

pub(crate) fn take_cancel() -> bool {
    take(&CANCEL)
}

/// Enter or Space, the keys that press the focused control.
pub(crate) fn is_activation(event: &Event) -> bool {
    if take(&ACTIVATE) {
        return true;
    }
    matches!(
        event,
        Event::Keyboard(keyboard::Event::KeyPressed {
            key: keyboard::Key::Named(
                keyboard::key::Named::Enter | keyboard::key::Named::Space
            ),
            ..
        })
    )
}

/// A press anywhere ends keyboard focus on the widget, as clicking away does in a browser.
pub(crate) fn is_pointer_press(event: &Event) -> bool {
    matches!(
        event,
        Event::Mouse(crate::core::mouse::Event::ButtonPressed(_))
            | Event::Touch(crate::core::touch::Event::FingerPressed { .. })
    )
}

/// Clipped to `viewport`: a layer ignores the scroll area's own clip, so a half-scrolled control's
/// ring would paint over whatever sits outside the list.
pub fn draw_ring<Renderer: renderer::Renderer>(
    renderer: &mut Renderer,
    bounds: Rectangle,
    radius: f32,
    viewport: &Rectangle,
) {
    const GAP: f32 = 3.0;
    let ring = ring_color();
    // A second line in the opposite shade hugs the ring's inside, so it shows on a control or a
    // background of the ring's own colour.
    let light = 0.299 * ring.r + 0.587 * ring.g + 0.114 * ring.b > 0.5;
    let under = if light {
        Color {
            a: 0.85,
            ..Color::BLACK
        }
    } else {
        Color {
            a: 0.85,
            ..Color::WHITE
        }
    };
    let outer = bounds.expand(GAP);
    let Some(clip) = outer.expand(2.0).intersection(viewport) else {
        return;
    };
    renderer.with_layer(clip, |renderer| {
        for (bounds, color, width, radius) in [
            (bounds.expand(GAP - 1.5), under, 1.5, radius + GAP - 1.5),
            (outer, ring, 2.0, radius + GAP),
        ] {
            renderer.fill_quad(
                renderer::Quad {
                    bounds,
                    border: Border {
                        color,
                        width,
                        radius: radius.into(),
                    },
                    shadow: Shadow::default(),
                    snap: true,
                },
                Color::TRANSPARENT,
            );
        }
    });
}

/// Touch hit padding in layout units.
pub(crate) const TOUCH_REACH: f32 = 6.0;

/// Use extra hit padding for touch events.
pub(crate) fn hit_area(event: &Event, bounds: Rectangle) -> Rectangle {
    match event {
        Event::Touch(_) => bounds.expand(TOUCH_REACH),
        _ => bounds,
    }
}

/// Focus state stored in a widget tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Flag(pub bool);

impl Focusable for Flag {
    fn is_focused(&self) -> bool {
        self.0
    }

    fn focus(&mut self) {
        self.0 = true;
    }

    fn unfocus(&mut self) {
        self.0 = false;
    }
}
