//! Frame presentation and image cache diagnostics.
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
/// Milliseconds after START of the last presented frame, plus one; 0 before the first.
static LAST_PRESENT: AtomicU64 = AtomicU64::new(0);
pub(crate) static SVGS: AtomicUsize = AtomicUsize::new(0);
pub(crate) static IMAGES: AtomicUsize = AtomicUsize::new(0);
pub(crate) static UNDRAWN_DROPS: AtomicU64 = AtomicU64::new(0);

pub(crate) fn presented() {
    let _ = PRESENTED.fetch_add(1, Ordering::Relaxed);
    LAST_PRESENT
        .store(START.elapsed().as_millis() as u64 + 1, Ordering::Relaxed);
}

static WINDOW_FAILED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub(crate) fn window_failed(reason: String) {
    let _ = WINDOW_FAILED.set(reason);
}

/// The first window initialization error, if any.
pub fn window_failure() -> Option<&'static str> {
    WINDOW_FAILED.get().map(String::as_str)
}

pub(crate) fn failed() {
    let _ = FAILED.fetch_add(1, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Frames presented since start.
    pub presented: u64,
    /// Frames that never reached the screen (surface timeout, outdated, lost).
    pub failed: u64,
    pub since_present_secs: Option<u64>,
    pub svgs: usize,
    pub images: usize,
    /// Number of cache trims caused by layout between frames.
    pub undrawn_drops: u64,
}

pub fn stats() -> Stats {
    let last = LAST_PRESENT.load(Ordering::Relaxed);
    Stats {
        presented: PRESENTED.load(Ordering::Relaxed),
        failed: FAILED.load(Ordering::Relaxed),
        since_present_secs: (last > 0).then(|| {
            (START.elapsed().as_millis() as u64).saturating_sub(last - 1) / 1000
        }),
        svgs: SVGS.load(Ordering::Relaxed),
        images: IMAGES.load(Ordering::Relaxed),
        undrawn_drops: UNDRAWN_DROPS.load(Ordering::Relaxed),
    }
}
