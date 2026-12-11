//! Progress of the initial history sync, both sides.
//!
//! The linking device sends a [`Payload::HistoryManifest`] (messages per conversation) ahead of
//! the history chunks. The new device keeps the manifest across restarts and reports the chats
//! still incomplete via [`Event::HistorySync`]. Progress is what the store holds per chat, not a
//! count of chunks: chunks can fail on the way, and the own-device reconcile then delivers their
//! messages as `SyncMessages` instead. The manifest may also arrive after some chunks.
//!
//! Priority: chunks are queued one conversation at a time, the most recently active first, and
//! newest messages first within it. Delivery keeps that order, so the chats on top of the list
//! and the bottom of each chat fill in first.

use anyhow::Result;

use super::Node;
use crate::{
    api::{ConversationId, Event, HistorySyncView},
    identity::UserKey,
    wire::{HistoryCount, HistoryItem, chunk_history},
};

/// History chunks in delivery priority: one conversation at a time, the most recently active
/// first; newest messages first within a conversation. A chunk never mixes conversations.
pub(super) fn prioritized_chunks(mut items: Vec<HistoryItem>) -> Vec<Vec<HistoryItem>> {
    let mut last_activity: Vec<(UserKey, u64)> = Vec::new();
    for item in &items {
        match last_activity
            .iter_mut()
            .find(|(contact, _)| *contact == item.contact)
        {
            Some((_, latest)) => *latest = (*latest).max(item.message.sent_at_ms),
            None => last_activity.push((item.contact, item.message.sent_at_ms)),
        }
    }
    let rank = |contact: &UserKey| {
        last_activity
            .iter()
            .find(|(known, _)| known == contact)
            .map_or(0, |(_, latest)| *latest)
    };
    items.sort_by(|a, b| {
        rank(&b.contact)
            .cmp(&rank(&a.contact))
            .then(a.contact.cmp(&b.contact))
            .then(b.message.sent_at_ms.cmp(&a.message.sent_at_ms))
    });
    let mut chunks = Vec::new();
    let mut conversation = Vec::new();
    for item in items {
        if conversation
            .last()
            .is_some_and(|last: &HistoryItem| last.contact != item.contact)
        {
            chunks.extend(chunk_history(std::mem::take(&mut conversation)));
        }
        conversation.push(item);
    }
    chunks.extend(chunk_history(conversation));
    chunks
}

/// Messages per conversation, in first-seen order.
pub(super) fn count_per_contact(items: &[HistoryItem]) -> Vec<HistoryCount> {
    let mut counts: Vec<HistoryCount> = Vec::new();
    for item in items {
        match counts
            .iter_mut()
            .find(|count| count.contact == item.contact)
        {
            Some(count) => count.messages = count.messages.saturating_add(1),
            None => counts.push(HistoryCount {
                contact: item.contact,
                messages: 1,
            }),
        }
    }
    counts
}

/// Chats of the manifest that hold fewer messages here than announced.
fn pending(expected: &[HistoryCount], held: &[HistoryCount]) -> Vec<HistorySyncView> {
    expected
        .iter()
        .filter_map(|total| {
            let received = held
                .iter()
                .find(|count| count.contact == total.contact)
                .map_or(0, |count| count.messages);
            (received < total.messages).then_some(HistorySyncView {
                conversation: ConversationId::Direct(total.contact),
                received,
                expected: total.messages,
            })
        })
        .collect()
}

impl Node {
    pub(super) fn receive_history_manifest(&mut self, counts: Vec<HistoryCount>) -> Result<bool> {
        self.store.set_history_expected(Some(&counts))?;
        self.refresh_history_sync()?;
        Ok(true)
    }

    /// Reports the chats still incomplete, or drops the manifest once every chat is complete.
    /// Runs at startup and after history items arrived (initial chunks or reconcile repairs).
    pub(super) fn refresh_history_sync(&mut self) -> Result<()> {
        let Some(expected) = self.store.history_expected()? else {
            return Ok(());
        };
        let held = expected
            .iter()
            .map(|total| {
                let conversation = ConversationId::Direct(total.contact);
                Ok(HistoryCount {
                    contact: total.contact,
                    messages: self.store.messages_held(&conversation)?,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        let chats = pending(&expected, &held);
        if chats.is_empty() {
            self.store.set_history_expected(None)?;
        }
        self.events.emit(Event::HistorySync(chats));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count(contact: u8, messages: u32) -> HistoryCount {
        HistoryCount {
            contact: [contact; 32],
            messages,
        }
    }

    fn item(contact: u8, sent_at_ms: u64) -> HistoryItem {
        HistoryItem {
            contact: [contact; 32],
            outgoing: true,
            message: crate::wire::ChatMessage {
                id: [sent_at_ms as u8; 16],
                body: crate::wire::Body::Text("hi".into()),
                sent_at_ms,
            },
        }
    }

    #[test]
    fn chunks_put_the_most_recent_chat_and_its_newest_messages_first() {
        let chunks = prioritized_chunks(vec![item(1, 10), item(2, 5), item(1, 30), item(2, 40)]);
        let order: Vec<(u8, u64)> = chunks
            .iter()
            .flatten()
            .map(|item| (item.contact[0], item.message.sent_at_ms))
            .collect();
        assert_eq!(order, vec![(2, 40), (2, 5), (1, 30), (1, 10)]);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.iter().all(|item| item.contact == chunk[0].contact))
        );
    }

    #[test]
    fn pending_lists_chats_holding_fewer_messages_than_announced() {
        let expected = [count(1, 3), count(2, 5)];
        assert_eq!(
            pending(&expected, &[count(1, 3), count(2, 1)]),
            vec![HistorySyncView {
                conversation: ConversationId::Direct([2; 32]),
                received: 1,
                expected: 5,
            }]
        );
        // Messages that came another way (live, reconcile) count as well.
        assert_eq!(pending(&expected, &[count(1, 4), count(2, 5)]), Vec::new());
    }
}
