//! Main-loop watchdog: if the event loop stops beating for `[diagnostics] watchdog_secs`, the
//! process aborts, which releases the DRM master and returns the machine to the TTY instead of
//! a frozen screen.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

static START: OnceLock<Instant> = OnceLock::new();
static BEAT_MS: AtomicU64 = AtomicU64::new(0);
static SECS: AtomicU64 = AtomicU64::new(0);

fn now_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// Seconds without a beat before aborting; 0 turns the watchdog off. Takes effect at once.
pub fn set_secs(secs: u64) {
    SECS.store(secs, Ordering::Relaxed);
}

/// The event loop is alive. Called every dispatch cycle (the loop wakes at least once a second).
pub fn pet() {
    BEAT_MS.store(now_ms(), Ordering::Relaxed);
}

/// Whether a loop last seen at `beat_ms` has been silent too long at `now_ms`.
pub fn is_stalled(beat_ms: u64, now_ms: u64, secs: u64) -> bool {
    secs > 0 && now_ms.saturating_sub(beat_ms) > secs.saturating_mul(1000)
}

pub fn start() {
    pet();
    let spawned = std::thread::Builder::new().name("watchdog".into()).spawn(|| loop {
        std::thread::sleep(Duration::from_millis(500));
        let (beat, now, secs) = (BEAT_MS.load(Ordering::Relaxed), now_ms(), SECS.load(Ordering::Relaxed));
        if is_stalled(beat, now, secs) {
            tracing::error!("watchdog: main loop silent for {}ms (limit {secs}s); aborting to release the display", now - beat);
            std::process::abort();
        }
    });
    if let Err(e) = spawned {
        tracing::warn!("watchdog thread failed to start: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::is_stalled;

    #[test]
    fn stalls_only_past_the_limit_and_never_when_off() {
        assert!(!is_stalled(1000, 10_999, 10));
        assert!(is_stalled(1000, 11_001, 10));
        assert!(!is_stalled(0, u64::MAX, 0));
        assert!(!is_stalled(5000, 1000, 10));
    }
}
