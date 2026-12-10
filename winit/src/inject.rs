//! Dispatch synthetic pointer events to the first window. Positions are interpolated between input samples.

use crate::core::{Point, mouse};

use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// A synthetic pointer event.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pointer {
    /// In the window's layout units.
    MovedTo(Point),
    /// A button pressed (true) or released.
    Button(mouse::Button, bool),
}

struct Glide {
    target: Point,
    middle: Point,
    shown: Point,
    /// Last position delivered to the window.
    applied: Option<Point>,
    /// Hide the system cursor while the synthetic pointer is active.
    active: bool,
    stepped: Instant,
    pushed: Instant,
    /// Seconds between moves, following the longer gaps quickly and the shorter ones slowly.
    pace: f32,
}

impl Glide {
    fn new(at: Point, now: Instant) -> Self {
        Self {
            target: at,
            middle: at,
            shown: at,
            applied: None,
            active: true,
            stepped: now,
            pushed: now,
            pace: 0.008,
        }
    }

    fn settled(&self) -> bool {
        self.shown == self.target && self.middle == self.target
    }

    /// Advance the two-stage filter to the sample time before updating its target.
    fn step(&mut self, now: Instant) {
        let dt = now.saturating_duration_since(self.stepped).as_secs_f32();
        self.stepped = now;
        let tau = (self.pace * 0.5).clamp(0.002, 0.008);
        let decay = (-dt / tau).exp();
        let lead = dt / tau;
        let (t, m, s) = (self.target, self.middle, self.shown);
        self.shown = Point::new(
            t.x + ((s.x - t.x) + (m.x - t.x) * lead) * decay,
            t.y + ((s.y - t.y) + (m.y - t.y) * lead) * decay,
        );
        self.middle =
            Point::new(t.x + (m.x - t.x) * decay, t.y + (m.y - t.y) * decay);
        if self.shown.distance(t) < 0.05 && self.middle.distance(t) < 0.05 {
            self.middle = t;
            self.shown = t;
        }
    }

    fn head_to(&mut self, at: Point, now: Instant) {
        let gap = now.saturating_duration_since(self.pushed).as_secs_f32();
        if self.settled() {
            self.stepped = now;
        } else {
            self.step(now);
        }
        if at != self.target && gap < 0.06 {
            self.pace +=
                (gap - self.pace) * if gap > self.pace { 0.5 } else { 0.05 };
        }
        self.target = at;
        self.pushed = now;
    }
}

static GLIDE: Mutex<Option<Glide>> = Mutex::new(None);
static QUEUE: Mutex<Vec<Pointer>> = Mutex::new(Vec::new());
static WINDOW: Mutex<Option<Weak<winit::window::Window>>> = Mutex::new(None);
static REAL_AT: Mutex<Option<Point>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether synthetic input currently controls the pointer.
pub fn active() -> bool {
    lock(&GLIDE).as_ref().is_some_and(|g| g.active)
}

/// Return pointer control to the system cursor.
pub fn release() {
    if let Some(g) = lock(&GLIDE).as_mut() {
        g.active = false;
    }
}

/// The latest target position, falling back to the last system cursor position.
pub fn target() -> Option<Point> {
    let target = lock(&GLIDE).as_ref().map(|g| g.target);
    target.or(*lock(&REAL_AT))
}

/// Queue a pointer event and wake the first window. May be called from any thread.
pub fn push(pointer: Pointer) {
    match pointer {
        Pointer::MovedTo(at) => {
            let now = Instant::now();
            let mut glide = lock(&GLIDE);
            match glide.as_mut() {
                Some(g) => {
                    g.head_to(at, now);
                    g.active = true;
                }
                None => *glide = Some(Glide::new(at, now)),
            }
        }
        Pointer::Button(_, pressed) => {
            // A release on its own, sent when the window lost focus, does not bring the pointer back.
            if pressed {
                if let Some(g) = lock(&GLIDE).as_mut() {
                    g.active = true;
                }
            }
            lock(&QUEUE).push(pointer);
        }
    }
    let window = lock(&WINDOW).as_ref().and_then(Weak::upgrade);
    if let Some(window) = window {
        window.request_redraw();
    }
}

/// Estimated interval between pointer samples.
pub fn pace() -> Duration {
    lock(&GLIDE)
        .as_ref()
        .map_or(Duration::ZERO, |g| Duration::from_secs_f32(g.pace))
}

/// Ignore repeated physical positions during synthetic input. A physical movement takes over.
pub(crate) fn real_moved(at: Point) -> bool {
    let repeat = lock(&REAL_AT).replace(at) == Some(at);
    let mut glide = lock(&GLIDE);
    if let Some(g) = glide.as_mut() {
        if g.active && repeat {
            return false;
        }
        g.active = false;
        g.target = at;
        g.middle = at;
        g.shown = at;
        g.applied = Some(at);
    }
    true
}

pub(crate) fn remember(window: &Arc<winit::window::Window>) {
    let mut kept = lock(&WINDOW);
    if kept
        .as_ref()
        .is_none_or(|w| !std::ptr::eq(w.as_ptr(), Arc::as_ptr(window)))
    {
        *kept = Some(Arc::downgrade(window));
    }
}

pub(crate) fn is_target(window: &Arc<winit::window::Window>) -> bool {
    lock(&WINDOW)
        .as_ref()
        .is_some_and(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(window)))
}

pub(crate) fn take_buttons() -> Vec<Pointer> {
    std::mem::take(&mut *lock(&QUEUE))
}

/// Return the next interpolated position and whether another redraw is needed.
pub(crate) fn glide() -> Option<(Point, bool)> {
    let mut glide = lock(&GLIDE);
    let g = glide.as_mut().filter(|g| g.active)?;
    if !g.settled() {
        g.step(Instant::now());
    }
    let moving = !g.settled();
    (g.applied != Some(g.shown)).then(|| {
        g.applied = Some(g.shown);
        (g.shown, moving)
    })
}

pub(crate) fn window_event(
    pointer: Pointer,
    scale_factor: f32,
) -> winit::event::WindowEvent {
    let device_id = winit::event::DeviceId::dummy();
    match pointer {
        Pointer::MovedTo(at) => winit::event::WindowEvent::CursorMoved {
            device_id,
            position: winit::dpi::PhysicalPosition::new(
                f64::from(at.x * scale_factor),
                f64::from(at.y * scale_factor),
            ),
        },
        Pointer::Button(button, pressed) => {
            winit::event::WindowEvent::MouseInput {
                device_id,
                state: if pressed {
                    winit::event::ElementState::Pressed
                } else {
                    winit::event::ElementState::Released
                },
                button: match button {
                    mouse::Button::Right => winit::event::MouseButton::Right,
                    mouse::Button::Middle => winit::event::MouseButton::Middle,
                    _ => winit::event::MouseButton::Left,
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_glide_lands_on_its_target_without_overshooting() {
        let start = Instant::now();
        let mut g = Glide::new(Point::ORIGIN, start);
        g.target = Point::new(100.0, 0.0);
        let mut last = 0.0;
        for frame in 1..=20 {
            g.step(start + Duration::from_millis(frame * 7));
            assert!(
                g.shown.x >= last && g.shown.x <= 100.0,
                "frame {frame} at {}",
                g.shown.x
            );
            last = g.shown.x;
        }
        assert!(g.settled(), "settled at {:?}", g.shown);
    }

    /// Measure the range of frame-to-frame movement for regular input samples.
    fn frame_steps(gap_ms: u64, frame_us: u64) -> (f32, f32) {
        let start = Instant::now();
        let mut g = Glide::new(Point::ORIGIN, start);
        let (mut last, mut steps) = (0.0, Vec::new());
        let mut next_frame = frame_us;
        for us in (100..=600_000u64).step_by(100) {
            let now = start + Duration::from_micros(us);
            if us % (gap_ms * 1000) == 0 {
                g.head_to(Point::new(us as f32 / 1000.0, 0.0), now);
            }
            if us >= next_frame {
                next_frame += frame_us;
                g.step(now);
                if us > 200_000 {
                    steps.push((g.shown.x - last) / (frame_us as f32 / 1000.0));
                }
                last = g.shown.x;
            }
        }
        steps
            .iter()
            .fold((f32::MAX, f32::MIN), |(lo, hi), s| (lo.min(*s), hi.max(*s)))
    }

    #[test]
    fn bursts_of_moves_come_out_as_an_even_glide() {
        for (gap, frame, off) in [
            (4, 6_900, 0.05),
            (8, 6_900, 0.05),
            (8, 16_600, 0.05),
            (16, 16_600, 0.05),
            (16, 6_900, 0.2),
        ] {
            let (lo, hi) = frame_steps(gap, frame);
            assert!(
                lo > 1.0 - off && hi < 1.0 + off,
                "moves every {gap} ms, frames every {frame} us: steps {lo}..{hi}"
            );
        }
    }

    #[test]
    fn only_a_real_mouse_that_moves_takes_the_pointer_back() {
        let mouse = Point::new(10.0, 10.0);
        assert!(real_moved(mouse));
        assert_eq!(target(), Some(mouse), "the pad starts where the mouse is");
        push(Pointer::MovedTo(Point::new(30.0, 10.0)));
        assert!(active());
        assert!(
            !real_moved(mouse),
            "a repeat of the mouse's last spot is skipped"
        );
        assert!(active());
        assert!(real_moved(Point::new(12.0, 10.0)));
        assert!(!active());
        assert_eq!(target(), Some(Point::new(12.0, 10.0)));
        assert_eq!(
            glide(),
            None,
            "nothing to give the window: it has the mouse's spot"
        );
        push(Pointer::MovedTo(Point::new(20.0, 10.0)));
        release();
        assert!(!active() && glide().is_none());
    }
}
