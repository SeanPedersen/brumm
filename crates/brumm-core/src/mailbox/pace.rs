//! How fast events go to the relays (pure, times in ms). Relays limit events per connection
//! with a token bucket. Common implementations restart their refill clock on every attempt,
//! refused ones included, and credit whole seconds only: a client that retries sooner than one
//! token's interval stays refused forever, and parallel posts would keep resetting each other.
//!
//! So every post of one mailbox client shares one pace: a refusal for rate doubles the gap
//! between events (until it covers one token's interval), and each accepted event shrinks it a
//! little, back to full speed once the relay stops refusing.

/// The first gap after a refusal. Doubling reaches 1 s, one token at 60 events a minute, soon.
const MIN_GAP_MS: u64 = 125;
/// The widest gap: one token at a rate of one event a minute.
const MAX_GAP_MS: u64 = 60_000;
/// Each accepted event shrinks the gap by this share of itself.
const SHRINK_DIVISOR: u64 = 16;

/// The shared pace: the gap between two events and when the next may go.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Pace {
    gap_ms: u64,
    next_ms: u64,
}

impl Pace {
    /// Takes the next slot at or after `now_ms`; returns how long to wait for it.
    pub fn reserve(&mut self, now_ms: u64) -> u64 {
        let at = now_ms.max(self.next_ms);
        self.next_ms = at + self.gap_ms;
        at - now_ms
    }

    /// A relay refused an event for its rate: slow down.
    pub fn limited(&mut self) {
        self.gap_ms = (self.gap_ms * 2).clamp(MIN_GAP_MS, MAX_GAP_MS);
    }

    /// An event was accepted: speed up a little (full speed below the smallest gap).
    pub fn accepted(&mut self) {
        self.gap_ms -= self.gap_ms / SHRINK_DIVISOR;
        if self.gap_ms < MIN_GAP_MS {
            self.gap_ms = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_speed_until_a_relay_refuses() {
        let mut pace = Pace::default();
        assert_eq!(
            [pace.reserve(0), pace.reserve(0), pace.reserve(0)],
            [0, 0, 0]
        );
    }

    #[test]
    fn refusals_widen_the_gap_until_it_covers_a_token() {
        let mut pace = Pace::default();
        let gaps: Vec<u64> = (0..12)
            .map(|_| {
                pace.limited();
                pace.gap_ms
            })
            .collect();
        assert_eq!(
            gaps,
            [
                125, 250, 500, 1000, 2000, 4000, 8000, 16000, 32000, 60000, 60000, 60000
            ]
        );
    }

    #[test]
    fn parallel_posts_share_the_gap() {
        let mut pace = Pace::default();
        for _ in 0..4 {
            pace.limited();
        }
        let waits: Vec<u64> = (0..3).map(|_| pace.reserve(10_000)).collect();
        assert_eq!(waits, [0, 1000, 2000], "each waits for its own slot");
    }

    #[test]
    fn accepted_events_speed_up_again() {
        let mut pace = Pace::default();
        for _ in 0..4 {
            pace.limited();
        }
        let mut accepted = 0;
        while pace.gap_ms > 0 {
            pace.accepted();
            accepted += 1;
        }
        assert!(accepted > 10, "slowly: {accepted} events");
    }
}
