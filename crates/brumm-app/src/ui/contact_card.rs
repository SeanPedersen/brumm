//! A contact card in a chat (SPEC.md §5.2): what its bubble says under the name, and what a tap
//! on it does. Only the person a card was shared with can ask its subject to connect.

use brumm_core::api::{Command, ConversationId, Direction, MessageView};

use crate::{
    state::AppState,
    ui::bubble::{CardIcon, CardText},
};

/// Badge letter for a contact without a name (names are never empty; just in case).
const UNKNOWN_INITIAL: char = '?';

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CardStatus {
    /// We shared it, or it was not meant for us.
    Shared,
    /// A tap sends the request.
    Addable,
    Requested,
    Known,
}

impl CardStatus {
    pub fn label(self) -> &'static str {
        match self {
            CardStatus::Shared => "Contact",
            CardStatus::Addable => "Contact · tap to add",
            CardStatus::Requested => "Contact · request sent",
            CardStatus::Known => "Contact · in your contacts",
        }
    }
}

/// `None` for any message that is no contact card.
pub fn status(state: &AppState, message: &MessageView) -> Option<CardStatus> {
    let card = message.contact.as_ref()?;
    let me = state.profile.as_ref().map(|profile| profile.user_key);
    if message.direction == Direction::Outgoing || me != Some(card.introducee) {
        return Some(CardStatus::Shared);
    }
    if state
        .contacts
        .iter()
        .any(|contact| contact.user_key == card.user_key)
    {
        return Some(CardStatus::Known);
    }
    if state
        .pending_contacts
        .iter()
        .any(|pending| pending.user_key == card.user_key)
    {
        return Some(CardStatus::Requested);
    }
    Some(CardStatus::Addable)
}

/// The card bubble of a shared contact: its name over its status.
pub fn card(state: &AppState, message: &MessageView) -> Option<CardText> {
    let status = status(state, message)?;
    let contact = message.contact.as_ref()?;
    let initial = contact
        .display_name
        .chars()
        .next()
        .map_or(UNKNOWN_INITIAL, |letter| {
            letter.to_uppercase().next().unwrap_or(letter)
        });
    Some(CardText {
        title: contact.display_name.clone(),
        line: status.label().to_owned(),
        icon: CardIcon::Initial(initial),
    })
}

/// What a tap on the card sends, if anything.
pub fn tap(
    state: &AppState,
    conversation: ConversationId,
    message: &MessageView,
) -> Option<Command> {
    (status(state, message)? == CardStatus::Addable).then_some(Command::RequestContact {
        conversation,
        id: message.id,
    })
}

#[cfg(test)]
mod tests {
    use brumm_core::api::{
        ContactCardView, ContactView, DeliveryStatus, PendingContactView, ProfileView, Trust,
    };

    use super::*;

    const ME: [u8; 32] = [1; 32];
    const ALICE: [u8; 32] = [2; 32];
    const BOB: [u8; 32] = [3; 32];

    fn card_from_alice(direction: Direction, introducee: [u8; 32]) -> MessageView {
        MessageView {
            id: [9; 16],
            conversation: ConversationId::Direct(ALICE),
            direction,
            text: String::new(),
            attachment: None,
            reactions: Default::default(),
            sent_at_ms: 1,
            status: DeliveryStatus::Delivered,
            edited: false,
            reply: None,
            sender: None,
            system: false,
            call: None,
            retention: None,
            contact: Some(ContactCardView {
                user_key: BOB,
                display_name: "Bob".into(),
                fingerprint: "ab".into(),
                introducee,
            }),
        }
    }

    fn state() -> AppState {
        AppState {
            profile: Some(ProfileView {
                user_key: ME,
                display_name: "Me".into(),
                fingerprint: "cd".into(),
            }),
            ..Default::default()
        }
    }

    #[test]
    fn only_the_introducee_can_add_and_only_once() {
        let mut state = state();
        let incoming = card_from_alice(Direction::Incoming, ME);
        assert_eq!(status(&state, &incoming), Some(CardStatus::Addable));
        assert_eq!(card(&state, &incoming).unwrap().icon, CardIcon::Initial('B'));
        assert!(matches!(
            tap(&state, incoming.conversation, &incoming),
            Some(Command::RequestContact { id, .. }) if id == [9; 16]
        ));

        state.pending_contacts.push(PendingContactView {
            user_key: BOB,
            display_name: "Bob".into(),
            since_ms: 0,
            posted: true,
            request: true,
        });
        assert_eq!(status(&state, &incoming), Some(CardStatus::Requested));
        assert!(tap(&state, incoming.conversation, &incoming).is_none());

        state.contacts.push(ContactView {
            user_key: BOB,
            display_name: "Bob".into(),
            fingerprint: "ab".into(),
            trust: Trust::Verified,
            added_at_ms: 0,
        });
        assert_eq!(status(&state, &incoming), Some(CardStatus::Known));
    }

    #[test]
    fn shared_cards_do_nothing() {
        let state = state();
        for message in [
            card_from_alice(Direction::Outgoing, ALICE),
            card_from_alice(Direction::Incoming, ALICE),
        ] {
            assert_eq!(status(&state, &message), Some(CardStatus::Shared));
            assert!(tap(&state, message.conversation, &message).is_none());
        }
    }
}
