//! An injected ID source. Dispatch keys and run IDs come from here in tests, so a test
//! that records an ID can assert its exact value.

use std::cell::Cell;

/// A source of unique IDs.
pub trait IdSource {
    /// The next ID.
    fn next_id(&self) -> String;
}

/// IDs `<prefix>-0001`, `<prefix>-0002`, and so on.
#[derive(Debug, Clone)]
pub struct SequentialIds {
    prefix: String,
    next: Cell<u64>,
}

impl SequentialIds {
    /// A source that counts from 1 under `prefix`.
    #[must_use]
    pub fn new(prefix: impl Into<String>) -> Self {
        Self {
            prefix: prefix.into(),
            next: Cell::new(1),
        }
    }
}

impl IdSource for SequentialIds {
    fn next_id(&self) -> String {
        let number = self.next.get();
        self.next.set(number + 1);
        format!("{}-{number:04}", self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_from_one_under_the_prefix() {
        let ids = SequentialIds::new("run");
        assert_eq!(ids.next_id(), "run-0001");
        assert_eq!(ids.next_id(), "run-0002");
    }

    #[test]
    fn two_sources_count_independently() {
        let first = SequentialIds::new("a");
        let second = SequentialIds::new("b");
        assert_eq!(first.next_id(), "a-0001");
        assert_eq!(second.next_id(), "b-0001");
        assert_eq!(first.next_id(), "a-0002");
    }
}
