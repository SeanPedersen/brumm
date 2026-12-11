//! Disappearing messages (SPEC.md §6.8): how long a chat keeps its messages. Pure.
//!
//! A setting belongs to the whole chat. In a 1:1 chat (and Notes) either side changes it with a
//! [`crate::wire::Body::Retention`] message, last write wins by `(sent_at_ms, message id)`; in a
//! group an admin changes it with an op ([`crate::group::OpKind::SetRetention`]). A chat without a
//! setting keeps its messages for [`Retention::DEFAULT`], Notes forever.

use std::{collections::HashMap, num::NonZeroU16};

use serde::{Deserialize, Serialize};

use crate::conversation::ConversationId;

const MS_PER_DAY: u64 = 24 * 60 * 60 * 1000;
const DAYS_PER_WEEK: u16 = 7;
const DAYS_PER_MONTH: u16 = 30;
const DAYS_PER_YEAR: u16 = 365;
const DEFAULT_DAYS: u16 = 2 * DAYS_PER_WEEK;

/// Append-only (wire compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Retention {
    Forever,
    /// Messages older than this many days disappear.
    Days(NonZeroU16),
}

const fn days(count: u16) -> Retention {
    match NonZeroU16::new(count) {
        Some(count) => Retention::Days(count),
        None => Retention::Forever,
    }
}

impl Default for Retention {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl Retention {
    /// Chats without a setting (except Notes, which keep everything).
    pub const DEFAULT: Self = days(DEFAULT_DAYS);

    /// What the chat settings offer, shortest first.
    pub const PRESETS: [Self; 7] = [
        days(1),
        days(DAYS_PER_WEEK),
        days(DEFAULT_DAYS),
        days(DAYS_PER_MONTH),
        days(3 * DAYS_PER_MONTH),
        days(DAYS_PER_YEAR),
        Self::Forever,
    ];

    /// The setting of a chat that never chose one.
    pub fn default_for(is_notes: bool) -> Self {
        if is_notes {
            Self::Forever
        } else {
            Self::DEFAULT
        }
    }

    /// How long a message stays; `None` for forever.
    pub fn duration_ms(self) -> Option<u64> {
        match self {
            Self::Forever => None,
            Self::Days(count) => Some(u64::from(count.get()) * MS_PER_DAY),
        }
    }

    /// Messages sent before this instant are expired at `now_ms`; `None` keeps everything.
    pub fn cutoff_ms(self, now_ms: u64) -> Option<u64> {
        self.duration_ms()
            .map(|duration| now_ms.saturating_sub(duration))
    }

    /// "1 day", "2 weeks", "3 months", "1 year", "forever".
    pub fn label(self) -> String {
        let Self::Days(count) = self else {
            return "forever".to_owned();
        };
        let count = count.get();
        let (amount, unit) = if count % DAYS_PER_YEAR == 0 {
            (count / DAYS_PER_YEAR, "year")
        } else if count % DAYS_PER_MONTH == 0 {
            (count / DAYS_PER_MONTH, "month")
        } else if count % DAYS_PER_WEEK == 0 {
            (count / DAYS_PER_WEEK, "week")
        } else {
            (count, "day")
        };
        let plural = if amount == 1 { "" } else { "s" };
        format!("{amount} {unit}{plural}")
    }

    /// The chat line about a change. `author` is who made it ("You", a member's name), `None`
    /// when the line does not name anyone.
    pub fn change_line(self, author: Option<&str>) -> String {
        match (author, self) {
            (Some(author), Self::Forever) => format!("{author} set messages to be kept forever"),
            (Some(author), Self::Days(_)) => {
                format!("{author} set messages to disappear after {}", self.label())
            }
            (None, Self::Forever) => "Messages are now kept forever".to_owned(),
            (None, Self::Days(_)) => format!("Messages now disappear after {}", self.label()),
        }
    }
}

/// The setting of every chat: the stored ones, the default for the rest.
#[derive(Debug, Clone)]
pub struct Retentions {
    notes: ConversationId,
    chosen: HashMap<ConversationId, Retention>,
}

impl Retentions {
    pub fn new(notes: ConversationId, chosen: HashMap<ConversationId, Retention>) -> Self {
        Self { notes, chosen }
    }

    pub fn of(&self, chat: &ConversationId) -> Retention {
        self.chosen
            .get(chat)
            .copied()
            .unwrap_or_else(|| Retention::default_for(*chat == self.notes))
    }

    /// Whether a message sent at `sent_at_ms` is past its chat's retention at `now_ms`.
    pub fn expired(&self, chat: &ConversationId, sent_at_ms: u64, now_ms: u64) -> bool {
        self.of(chat)
            .cutoff_ms(now_ms)
            .is_some_and(|cutoff| sent_at_ms < cutoff)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_lines() {
        let labels: Vec<String> = Retention::PRESETS.iter().map(|r| r.label()).collect();
        assert_eq!(
            labels,
            ["1 day", "1 week", "2 weeks", "1 month", "3 months", "1 year", "forever"]
        );
        assert_eq!(days(10).label(), "10 days");
        assert_eq!(
            Retention::DEFAULT.change_line(Some("You")),
            "You set messages to disappear after 2 weeks"
        );
        assert_eq!(
            Retention::Forever.change_line(None),
            "Messages are now kept forever"
        );
    }

    #[test]
    fn defaults_and_expiry() {
        let notes = ConversationId::Direct([1; 32]);
        let bob = ConversationId::Direct([2; 32]);
        let carol = ConversationId::Direct([3; 32]);
        let retentions = Retentions::new(notes, HashMap::from([(carol, days(1))]));
        let now = 100 * MS_PER_DAY;
        assert!(!retentions.expired(&notes, 0, now));
        assert!(retentions.expired(&bob, now - 15 * MS_PER_DAY, now));
        assert!(!retentions.expired(&bob, now - 13 * MS_PER_DAY, now));
        assert!(retentions.expired(&carol, now - 2 * MS_PER_DAY, now));
        assert_eq!(Retention::Forever.cutoff_ms(now), None);
    }
}
