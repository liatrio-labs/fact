//! An injected clock. Code under test takes a [`Clock`] instead of calling `SystemTime::now`,
//! so deadlines and cooldowns are the same on every run.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use millwright_adapters::http::{BoxFuture, Clock as AdapterClock, Sleeper};

/// A source of the current time.
pub trait Clock {
    /// The current time.
    fn now(&self) -> SystemTime;
}

/// A `Send + Sync` clock and sleeper that records sleep durations for async adapter tests.
#[derive(Debug, Clone)]
pub struct SyncClock {
    now: Arc<Mutex<SystemTime>>,
    sleeps: Arc<Mutex<Vec<Duration>>>,
}

impl SyncClock {
    /// Create a thread-safe fixed clock starting at `now`.
    #[must_use]
    pub fn new(now: SystemTime) -> Self {
        Self {
            now: Arc::new(Mutex::new(now)),
            sleeps: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Advance the clock by `by`.
    pub fn advance(&self, by: Duration) {
        if let Ok(mut guard) = self.now.lock() {
            *guard += by;
        }
    }

    /// All durations slept against this clock/sleeper in order.
    #[must_use]
    pub fn sleeps(&self) -> Vec<Duration> {
        self.sleeps
            .lock()
            .map_or_else(|_| Vec::new(), |guard| guard.clone())
    }
}

impl AdapterClock for SyncClock {
    fn now(&self) -> SystemTime {
        self.now
            .lock()
            .map_or(SystemTime::UNIX_EPOCH, |guard| *guard)
    }
}

impl Sleeper for SyncClock {
    fn sleep(&self, duration: Duration) -> BoxFuture<'_, ()> {
        if let Ok(mut guard) = self.sleeps.lock() {
            guard.push(duration);
        }
        self.advance(duration);
        Box::pin(async {})
    }
}

/// A clock that stands still until a test moves it.
#[derive(Debug, Clone)]
pub struct FixedClock {
    now: Cell<SystemTime>,
}

impl FixedClock {
    /// A clock that reads `now` until it is moved.
    #[must_use]
    pub fn new(now: SystemTime) -> Self {
        Self {
            now: Cell::new(now),
        }
    }

    /// Moves the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        self.now.set(self.now.get() + by);
    }

    /// Sets the clock to `now`.
    pub fn set(&self, now: SystemTime) {
        self.now.set(now);
    }
}

impl Clock for FixedClock {
    fn now(&self) -> SystemTime {
        self.now.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stands_still_until_moved() {
        let start = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let clock = FixedClock::new(start);
        assert_eq!(clock.now(), start);
        assert_eq!(clock.now(), start);
    }

    #[test]
    fn advance_and_set_move_the_clock() {
        let start = SystemTime::UNIX_EPOCH;
        let clock = FixedClock::new(start);
        clock.advance(Duration::from_secs(90));
        assert_eq!(clock.now(), start + Duration::from_secs(90));
        clock.set(start);
        assert_eq!(clock.now(), start);
    }
}
