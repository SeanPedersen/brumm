//! What deserves a system notification, and its words. Pure: fed with core events, it answers
//! with [`AlertChange`]s; the notifier only shows them.
//!
//! Notified: incoming messages (sender and a text preview) and a ringing incoming call. Not:
//! our own messages (also from our other devices), group system lines, call lines, history
//! sync (it arrives as `ConversationsChanged`, never as single messages).

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use brumm_core::{
    api::{CallPhase, CallView, ConversationId, Direction, Event, MessageView},
    conversation::GroupId,
    identity::UserKey,
};

/// Longest preview; notification servers cut long bodies anyway.
const PREVIEW_CHARS: usize = 160;
/// A burst (mailbox backlog) in one chat shows once per this interval, not once per message.
const MIN_INTERVAL: Duration = Duration::from_secs(2);
/// Bound for the throttle's memory; older entries are dropped once it is full.
const THROTTLE_CAPACITY: usize = 256;
const UNKNOWN_SENDER: &str = "Someone";
const NEW_MESSAGE: &str = "New message";
const INCOMING_CALL: &str = "Incoming call";
const ATTACHMENT_MARK: &str = "📎";
const VOICE_MESSAGE: &str = "🎤 Voice message";
const CONTACT_MARK: &str = "👤";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertKey {
    Chat(ConversationId),
    Call,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub key: AlertKey,
    pub title: String,
    pub body: String,
    /// The chat to open when the notification is clicked.
    pub conversation: Option<ConversationId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlertChange {
    Show(Alert),
    Withdraw(AlertKey),
}

/// Names for titles, mirrored from the events (the daemon has no UI state).
#[derive(Default)]
pub struct Directory {
    contacts: HashMap<UserKey, String>,
    groups: HashMap<GroupId, String>,
}

impl Directory {
    pub fn observe(&mut self, event: &Event) {
        match event {
            Event::Ready {
                contacts, groups, ..
            } => {
                self.contacts = contacts
                    .iter()
                    .map(|contact| (contact.user_key, contact.display_name.clone()))
                    .collect();
                self.groups = groups
                    .iter()
                    .map(|group| (group.id, group.name.clone()))
                    .collect();
            }
            Event::ContactAdded(contact) => {
                self.contacts
                    .insert(contact.user_key, contact.display_name.clone());
            }
            Event::GroupChanged(group) => {
                self.groups.insert(group.id, group.name.clone());
            }
            Event::LoggedOut => *self = Self::default(),
            _ => {}
        }
    }

    fn contact(&self, user: &UserKey) -> &str {
        self.contacts
            .get(user)
            .map_or(UNKNOWN_SENDER, String::as_str)
    }

    fn chat_title(&self, conversation: &ConversationId) -> &str {
        match conversation {
            ConversationId::Direct(user) => self.contact(user),
            ConversationId::Group(group) => {
                self.groups.get(group).map_or(NEW_MESSAGE, String::as_str)
            }
        }
    }
}

pub fn alert_for(event: &Event, directory: &Directory) -> Option<AlertChange> {
    match event {
        Event::MessageAdded(message) => message_alert(message, directory).map(AlertChange::Show),
        Event::CallChanged(call) => Some(call_alert(call, directory)),
        _ => None,
    }
}

fn message_alert(message: &MessageView, directory: &Directory) -> Option<Alert> {
    let notable = message.direction == Direction::Incoming
        && !message.system
        && message.call.is_none()
        && message.retention.is_none();
    if !notable {
        return None;
    }
    let preview = preview(message);
    let body = match (&message.conversation, &message.sender) {
        (ConversationId::Group(_), Some(sender)) => format!("{}: {preview}", sender.display_name),
        _ => preview,
    };
    Some(Alert {
        key: AlertKey::Chat(message.conversation),
        title: directory.chat_title(&message.conversation).to_owned(),
        body,
        conversation: Some(message.conversation),
    })
}

fn call_alert(call: &CallView, directory: &Directory) -> AlertChange {
    if call.outgoing || call.phase != CallPhase::Ringing {
        return AlertChange::Withdraw(AlertKey::Call);
    }
    let conversation = ConversationId::Direct(call.peer);
    AlertChange::Show(Alert {
        key: AlertKey::Call,
        title: directory.contact(&call.peer).to_owned(),
        body: INCOMING_CALL.to_owned(),
        conversation: Some(conversation),
    })
}

fn preview(message: &MessageView) -> String {
    if let Some(card) = &message.contact {
        return format!("{CONTACT_MARK} {}", card.display_name);
    }
    if let Some(attachment) = &message.attachment {
        if brumm_core::voice::is_voice_name(&attachment.name) {
            return VOICE_MESSAGE.to_owned();
        }
        return format!("{ATTACHMENT_MARK} {}", attachment.name);
    }
    let text = message.text.trim();
    if text.is_empty() {
        return NEW_MESSAGE.to_owned();
    }
    shorten(text)
}

fn shorten(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(PREVIEW_CHARS).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// At most one notification per key and [`MIN_INTERVAL`]. A withdrawal always passes.
#[derive(Default)]
pub struct Throttle {
    last_shown: HashMap<AlertKey, Instant>,
}

impl Throttle {
    pub fn allow(&mut self, change: &AlertChange, now: Instant) -> bool {
        let AlertChange::Show(alert) = change else {
            return true;
        };
        if self
            .last_shown
            .get(&alert.key)
            .is_some_and(|last| now.duration_since(*last) < MIN_INTERVAL)
        {
            return false;
        }
        if self.last_shown.len() >= THROTTLE_CAPACITY {
            self.last_shown
                .retain(|_, last| now.duration_since(*last) < MIN_INTERVAL);
        }
        self.last_shown.insert(alert.key, now);
        true
    }
}

#[cfg(test)]
mod tests {
    use brumm_core::api::{
        AttachmentView, ContactView, DeliveryStatus, ReactionsView, SenderView, Trust,
    };

    use super::*;

    const ALICE: UserKey = [1; 32];
    const GROUP: GroupId = [9; 32];

    fn directory() -> Directory {
        let mut directory = Directory::default();
        directory.observe(&Event::ContactAdded(ContactView {
            user_key: ALICE,
            display_name: "Alice".into(),
            fingerprint: String::new(),
            trust: Trust::Verified,
            added_at_ms: 0,
        }));
        directory
    }

    fn message(conversation: ConversationId, direction: Direction, text: &str) -> MessageView {
        MessageView {
            id: Default::default(),
            conversation,
            direction,
            text: text.into(),
            attachment: None,
            reactions: ReactionsView::default(),
            sent_at_ms: 0,
            status: DeliveryStatus::Delivered,
            edited: false,
            reply: None,
            sender: None,
            system: false,
            call: None,
            retention: None,
            contact: None,
        }
    }

    fn shown(event: Event) -> Option<Alert> {
        match alert_for(&event, &directory()) {
            Some(AlertChange::Show(alert)) => Some(alert),
            _ => None,
        }
    }

    #[test]
    fn incoming_direct_message_shows_sender_and_text() {
        let chat = ConversationId::Direct(ALICE);
        let alert = shown(Event::MessageAdded(message(
            chat,
            Direction::Incoming,
            " hi ",
        )))
        .unwrap();
        assert_eq!(alert.title, "Alice");
        assert_eq!(alert.body, "hi");
        assert_eq!(alert.key, AlertKey::Chat(chat));
        assert_eq!(alert.conversation, Some(chat));
    }

    #[test]
    fn own_and_system_lines_stay_quiet() {
        let chat = ConversationId::Direct(ALICE);
        assert!(shown(Event::MessageAdded(message(chat, Direction::Outgoing, "x"))).is_none());
        let mut system = message(
            ConversationId::Group(GROUP),
            Direction::Incoming,
            "Bob joined",
        );
        system.system = true;
        assert!(shown(Event::MessageAdded(system)).is_none());
    }

    #[test]
    fn group_message_names_group_and_sender() {
        let mut directory = directory();
        directory.groups.insert(GROUP, "Hiking".into());
        let mut incoming = message(ConversationId::Group(GROUP), Direction::Incoming, "Sunday?");
        incoming.sender = Some(SenderView {
            user_key: ALICE,
            display_name: "Alice".into(),
        });
        let Some(AlertChange::Show(alert)) = alert_for(&Event::MessageAdded(incoming), &directory)
        else {
            panic!("expected an alert");
        };
        assert_eq!(alert.title, "Hiking");
        assert_eq!(alert.body, "Alice: Sunday?");
    }

    #[test]
    fn previews_files_and_long_text() {
        let chat = ConversationId::Direct(ALICE);
        let mut file = message(chat, Direction::Incoming, "");
        file.attachment = Some(AttachmentView {
            name: "plan.pdf".into(),
            size: 1,
        });
        assert_eq!(
            shown(Event::MessageAdded(file)).unwrap().body,
            "📎 plan.pdf"
        );
        let long = "a".repeat(PREVIEW_CHARS + 5);
        let body = shown(Event::MessageAdded(message(
            chat,
            Direction::Incoming,
            &long,
        )))
        .unwrap()
        .body;
        assert_eq!(body.chars().count(), PREVIEW_CHARS + 1);
        assert!(body.ends_with('…'));
    }

    #[test]
    fn ringing_call_shows_and_anything_else_withdraws() {
        let mut call = CallView {
            id: Default::default(),
            peer: ALICE,
            outgoing: false,
            phase: CallPhase::Ringing,
            muted: false,
        };
        let alert = shown(Event::CallChanged(call.clone())).unwrap();
        assert_eq!(
            (alert.title.as_str(), alert.body.as_str()),
            ("Alice", INCOMING_CALL)
        );
        call.phase = CallPhase::Connecting;
        assert_eq!(
            alert_for(&Event::CallChanged(call), &directory()),
            Some(AlertChange::Withdraw(AlertKey::Call))
        );
    }

    #[test]
    fn throttle_lets_one_per_interval_through() {
        let chat = ConversationId::Direct(ALICE);
        let change = AlertChange::Show(
            shown(Event::MessageAdded(message(chat, Direction::Incoming, "a"))).unwrap(),
        );
        let mut throttle = Throttle::default();
        let start = Instant::now();
        assert!(throttle.allow(&change, start));
        assert!(!throttle.allow(&change, start + MIN_INTERVAL / 2));
        assert!(throttle.allow(&change, start + MIN_INTERVAL));
        assert!(throttle.allow(&AlertChange::Withdraw(AlertKey::Call), start));
    }
}
