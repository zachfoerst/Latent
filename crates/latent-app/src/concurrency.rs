//! Background task concurrency limit (spec §6 / P2-7).
//!
//! Active interactive work is not gated here — the Qt shell already serialises the
//! foreground detail render through a single `QFutureWatcher`. This gate is for
//! background imports, exports, sync and similar work that must not stampede the
//! machine. The desktop shell also mirrors the limit onto `QThreadPool`.

use std::sync::{Arc, Condvar, Mutex};

/// Default number of concurrent background tasks when the preference is unset.
pub const DEFAULT_BACKGROUND_CONCURRENCY: u32 = 2;

/// Minimum allowed concurrency (at least one background slot).
pub const MIN_BACKGROUND_CONCURRENCY: u32 = 1;

/// Maximum allowed concurrency (keeps the preference UI and CLI in a sane range).
pub const MAX_BACKGROUND_CONCURRENCY: u32 = 32;

/// Clamp a raw preference value into the supported range.
pub fn clamp_concurrency(n: u32) -> u32 {
    n.clamp(MIN_BACKGROUND_CONCURRENCY, MAX_BACKGROUND_CONCURRENCY)
}

/// A counting semaphore for background work.
#[derive(Debug)]
pub struct ConcurrencyLimit {
    inner: Mutex<Inner>,
    cv: Condvar,
}

#[derive(Debug)]
struct Inner {
    max: usize,
    active: usize,
}

impl ConcurrencyLimit {
    /// Create a limit with `max` concurrent permits.
    pub fn new(max: u32) -> Arc<Self> {
        Arc::new(ConcurrencyLimit {
            inner: Mutex::new(Inner {
                max: clamp_concurrency(max) as usize,
                active: 0,
            }),
            cv: Condvar::new(),
        })
    }

    /// Current maximum concurrency.
    pub fn max(&self) -> u32 {
        self.inner.lock().expect("concurrency lock").max as u32
    }

    /// Change the maximum; waiters are woken so they can proceed under the new limit.
    pub fn set_max(&self, max: u32) {
        let mut g = self.inner.lock().expect("concurrency lock");
        g.max = clamp_concurrency(max) as usize;
        self.cv.notify_all();
    }

    /// Run `f` while holding one permit. Blocks if all permits are in use.
    pub fn run<R>(&self, f: impl FnOnce() -> R) -> R {
        let _permit = self.acquire();
        f()
    }

    fn acquire(&self) -> Permit<'_> {
        let mut g = self.inner.lock().expect("concurrency lock");
        while g.active >= g.max {
            g = self.cv.wait(g).expect("concurrency wait");
        }
        g.active += 1;
        Permit { limit: self }
    }
}

struct Permit<'a> {
    limit: &'a ConcurrencyLimit,
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut g = self.limit.inner.lock().expect("concurrency lock");
        g.active = g.active.saturating_sub(1);
        self.limit.cv.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;
    use std::time::Duration;

    #[test]
    fn clamp_keeps_values_in_range() {
        assert_eq!(clamp_concurrency(0), 1);
        assert_eq!(clamp_concurrency(2), 2);
        assert_eq!(clamp_concurrency(100), MAX_BACKGROUND_CONCURRENCY);
    }

    #[test]
    fn limit_caps_concurrent_runners() {
        let gate = ConcurrencyLimit::new(2);
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::new();
        for _ in 0..8 {
            let gate = Arc::clone(&gate);
            let active = Arc::clone(&active);
            let peak = Arc::clone(&peak);
            handles.push(thread::spawn(move || {
                gate.run(|| {
                    let n = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(n, Ordering::SeqCst);
                    thread::sleep(Duration::from_millis(20));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert!(peak.load(Ordering::SeqCst) <= 2);
    }
}
