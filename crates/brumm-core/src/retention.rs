//! Disappearing messages (SPEC.md §6.8): how long a chat keeps its messages. Pure.
//!
//! In a 1:1 chat each side has a preference: its choice for this chat, or else its own default
//! ([`Retention::DEFAULT`] until the user picks another one). Both sides tell each other, and the
//! **shorter** one applies to the whole chat, so nobody keeps messages longer than the other side
//! wants. A contact that never said anything uses [`Retention::DEFAULT`]. Notes keep their own
//! choice (forever unless changed). In a group an admin decides with an op
//! ([`crate::group::OpKind::SetRetention`]).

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

    /// Whichever keeps messages for less time.
    pub fn shorter(self, other: Self) -> Self {
        if self.is_shorter_than(other) {
            self
        } else {
            other
        }
    }

    pub fn is_shorter_than(self, other: Self) -> bool {
        match (self.duration_ms(), other.duration_ms()) {
            (Some(mine), Some(theirs)) => mine < theirs,
            (Some(_), None) => true,
            (None, _) => false,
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

    /// The line a 1:1 chat shows when its retention changes, naming whose wish decided it.
    pub fn direct_line(self, by_them: bool) -> String {
        let whose = if by_them {
            "their choice"
        } else {
            "your choice"
        };
        format!("{} ({whose})", self.change_line(None))
    }
}

/// Both sides' wishes for one 1:1 chat. `mine: None` follows our default; `theirs: None` means
/// the contact never said anything, so it uses [`Retention::DEFAULT`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirectChoices {
    pub mine: Option<Retention>,
    pub theirs: Option<Retention>,
}

/// What a chat keeps its messages for, and whether the contact's wish decided it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub effective: Retention,
    pub by_them: bool,
}

impl DirectChoices {
    /// The preference we announce to the contact.
    pub fn my_preference(&self, default: Retention) -> Retention {
        self.mine.unwrap_or(default)
    }

    /// The shorter of both preferences; a tie counts as ours.
    pub fn decide(&self, default: Retention) -> Decision {
        let mine = self.my_preference(default);
        let theirs = self.theirs.unwrap_or(Retention::DEFAULT);
        Decision {
            effective: mine.shorter(theirs),
            by_them: theirs.is_shorter_than(mine),
        }
    }
}

/// Every chat's retention: our default, the stored choices of 1:1 chats, and groups' settings.
#[derive(Debug, Clone)]
pub struct Retentions {
    notes: ConversationId,
    default: Retention,
    direct: HashMap<ConversationId, DirectChoices>,
    groups: HashMap<ConversationId, Retention>,
}

impl Retentions {
    pub fn new(
        notes: ConversationId,
        default: Retention,
        direct: HashMap<ConversationId, DirectChoices>,
        groups: HashMap<ConversationId, Retention>,
    ) -> Self {
        Self {
            notes,
            default,
            direct,
            groups,
        }
    }

    pub fn decide(&self, chat: &ConversationId) -> Decision {
        let ours = |effective| Decision {
            effective,
            by_them: false,
        };
        if !chat.is_direct() {
            return ours(self.groups.get(chat).copied().unwrap_or_default());
        }
        let choices = self.direct.get(chat).copied().unwrap_or_default();
        if *chat == self.notes {
            return ours(choices.mine.unwrap_or(Retention::Forever));
        }
        choices.decide(self.default)
    }

    /// Both sides' wishes for a 1:1 chat (none stored: both follow their defaults).
    pub fn choices(&self, chat: &ConversationId) -> DirectChoices {
        self.direct.get(chat).copied().unwrap_or_default()
    }

    pub fn of(&self, chat: &ConversationId) -> Retention {
        self.decide(chat).effective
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
            [
                "1 day", "1 week", "2 weeks", "1 month", "3 months", "1 year", "forever"
            ]
        );
        assert_eq!(days(10).label(), "10 days");
        assert_eq!(
            Retention::DEFAULT.change_line(Some("You")),
            "You set messages to disappear after 2 weeks"
        );
        assert_eq!(
            days(DAYS_PER_WEEK).direct_line(true),
            "Messages now disappear after 1 week (their choice)"
        );
        assert_eq!(
            Retention::Forever.change_line(None),
            "Messages are now kept forever"
        );
    }

    #[test]
    fn the_shorter_wish_wins_and_says_whose_it_is() {
        let (month, week) = (days(DAYS_PER_MONTH), days(DAYS_PER_WEEK));
        let both = |mine, theirs| DirectChoices { mine, theirs };
        assert_eq!(
            both(Some(month), Some(week)).decide(Retention::DEFAULT),
            Decision {
                effective: week,
                by_them: true
            }
        );
        assert_eq!(
            both(None, Some(Retention::Forever)).decide(week),
            Decision {
                effective: week,
                by_them: false
            }
        );
        // A contact that never said anything is on the standard default.
        assert_eq!(
            both(Some(Retention::Forever), None).decide(week).effective,
            Retention::DEFAULT
        );
        // A tie is ours.
        assert!(!both(Some(week), Some(week)).decide(month).by_them);
        assert!(days(1).is_shorter_than(Retention::Forever));
        assert!(!Retention::Forever.is_shorter_than(Retention::Forever));
    }

    #[test]
    fn defaults_and_expiry() {
        let notes = ConversationId::Direct([1; 32]);
        let bob = ConversationId::Direct([2; 32]);
        let carol = ConversationId::Direct([3; 32]);
        let group = ConversationId::Group([4; 32]);
        let one_day = DirectChoices {
            mine: Some(days(1)),
            theirs: None,
        };
        let retentions = Retentions::new(
            notes,
            Retention::DEFAULT,
            HashMap::from([(carol, one_day)]),
            HashMap::from([(group, Retention::Forever)]),
        );
        let now = 100 * MS_PER_DAY;
        assert!(!retentions.expired(&notes, 0, now));
        assert!(!retentions.expired(&group, 0, now));
        assert!(retentions.expired(&bob, now - 15 * MS_PER_DAY, now));
        assert!(!retentions.expired(&bob, now - 13 * MS_PER_DAY, now));
        assert!(retentions.expired(&carol, now - 2 * MS_PER_DAY, now));
        assert_eq!(Retention::Forever.cutoff_ms(now), None);
        // Our default applies to 1:1 chats only, never to Notes.
        let short_default = Retentions::new(notes, days(1), HashMap::new(), HashMap::new());
        assert!(short_default.expired(&bob, now - 2 * MS_PER_DAY, now));
        assert!(!short_default.expired(&notes, 0, now));
    }
}
