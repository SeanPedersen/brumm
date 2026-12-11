//! Exponential backoff for work that failed and is retried later (pure, times in Unix ms):
//! an envelope a device keeps refusing, relay posts that keep failing. The first retry waits
//! `base`, each further failure doubles the wait, up to `max`.

use std::time::Duration;

/// How long to wait after each failure.
#[derive(Debug, Clone, Copy)]
pub struct Backoff {
    pub base: Duration,
    pub max: Duration,
}

/// The state of something that failed: how often in a row, and when to try again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retry {
    pub failures: u32,
    pub due_ms: u64,
}

impl Backoff {
    /// The wait after the `failures`-th failure in a row (the first waits `base`).
    pub fn delay(&self, failures: u32) -> Duration {
        let doublings = failures.saturating_sub(1).min(u32::BITS - 1);
        self.base
            .checked_mul(1 << doublings)
            .map_or(self.max, |delay| delay.min(self.max))
    }

    /// One more failure at `now_ms` after `previous` (none: the first).
    pub fn after_failure(&self, previous: Option<Retry>, now_ms: u64) -> Retry {
        let failures = previous.map_or(0, |retry| retry.failures) + 1;
        Retry {
            failures,
            due_ms: now_ms.saturating_add(self.delay(failures).as_millis() as u64),
        }
    }
}

impl Retry {
    pub fn is_due(&self, now_ms: u64) -> bool {
        now_ms >= self.due_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BACKOFF: Backoff = Backoff {
        base: Duration::from_secs(30),
        max: Duration::from_secs(600),
    };

    #[test]
    fn the_wait_doubles_per_failure_up_to_the_cap() {
        let waits: Vec<u64> = (1..=7).map(|n| BACKOFF.delay(n).as_secs()).collect();
        assert_eq!(waits, [30, 60, 120, 240, 480, 600, 600]);
        assert_eq!(BACKOFF.delay(u32::MAX), BACKOFF.max, "no overflow");
    }

    #[test]
    fn a_retry_is_due_after_its_wait() {
        let first = BACKOFF.after_failure(None, 1_000);
        assert_eq!(
            first,
            Retry {
                failures: 1,
                due_ms: 31_000
            }
        );
        assert!(!first.is_due(30_999));
        assert!(first.is_due(31_000));
        let second = BACKOFF.after_failure(Some(first), 31_000);
        assert_eq!(
            second,
            Retry {
                failures: 2,
                due_ms: 91_000
            }
        );
    }
}
