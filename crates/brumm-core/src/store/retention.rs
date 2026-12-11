//! Disappearing messages (schema v17, `chat_retention`): each chat's chosen setting, pruning by
//! it, and the history a freshly linked device gets (what each chat still keeps). Chats without
//! a row use the default ([`crate::retention::Retentions`]). Also the v17 upgrade of stored group
//! states, which gained [`GroupState::retention`].

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use ed25519_dalek::Signature;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

use super::{
    DIRECT_ONLY, Store, blob_array, body_from_blob, conversation_from_row, direct_from_row,
    direction_from_code, groups::decode_column,
};
use crate::{
    api::Direction,
    conversation::{ConversationId, GroupId},
    group::{
        BlobHash, OpHash,
        checkpoint::Checkpoint,
        oplog::{GroupState, Member},
    },
    identity::UserKey,
    retention::{Retention, Retentions},
    wire::{self, ChatMessage, HistoryItem, MessageId, RetentionRecord},
};

/// The schema that appended [`GroupState::retention`].
pub(super) const GROUP_RETENTION_SCHEMA_VERSION: i64 = 17;
pub(super) const RETENTION_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS chat_retention (
    conversation  BLOB PRIMARY KEY,
    retention     BLOB NOT NULL,
    set_at_ms     INTEGER NOT NULL,
    message_id    BLOB NOT NULL
);
";

/// A group's row has no setting message: the op log decides, the row only caches it.
const NO_MESSAGE: &[u8] = &[];

impl Store {
    /// A 1:1 chat's (or Notes') new setting from a [`wire::Body::Retention`] message: kept when it
    /// is newer than the stored one by `(set_at_ms, message_id)`. Returns whether it was kept.
    pub fn apply_retention(
        &self,
        conversation: &ConversationId,
        retention: Retention,
        set_at_ms: u64,
        message_id: &MessageId,
    ) -> Result<bool> {
        let changed = self.db.execute(
            "INSERT INTO chat_retention (conversation, retention, set_at_ms, message_id)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (conversation) DO UPDATE SET retention = excluded.retention,
                 set_at_ms = excluded.set_at_ms, message_id = excluded.message_id
             WHERE (excluded.set_at_ms, excluded.message_id)
                 > (chat_retention.set_at_ms, chat_retention.message_id)",
            params![
                conversation.to_stored(),
                wire::encode(&retention),
                set_at_ms as i64,
                message_id.as_slice()
            ],
        )?;
        Ok(changed > 0)
    }

    /// A group's setting as its folded op log has it.
    pub fn put_retention(&self, conversation: &ConversationId, retention: Retention) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO chat_retention (conversation, retention, set_at_ms, message_id)
             VALUES (?1, ?2, 0, ?3)",
            params![
                conversation.to_stored(),
                wire::encode(&retention),
                NO_MESSAGE
            ],
        )?;
        Ok(())
    }

    /// The chosen setting, `None` if the chat never chose one.
    pub fn retention(&self, conversation: &ConversationId) -> Result<Option<Retention>> {
        Ok(self
            .db
            .query_row(
                "SELECT retention FROM chat_retention WHERE conversation = ?1",
                params![conversation.to_stored()],
                |row| decode_column(row, 0),
            )
            .optional()?)
    }

    /// Every chosen setting.
    pub fn retentions(&self) -> Result<HashMap<ConversationId, Retention>> {
        let mut stmt = self
            .db
            .prepare_cached("SELECT conversation, retention FROM chat_retention")?;
        let rows = stmt.query_map([], |row| {
            Ok((conversation_from_row(row, 0)?, decode_column(row, 1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The settings of 1:1 chats and Notes, for a freshly linked device.
    pub fn retention_records(&self) -> Result<Vec<RetentionRecord>> {
        let sql = format!(
            "SELECT conversation, retention, set_at_ms, message_id FROM chat_retention
             WHERE {DIRECT_ONLY}"
        );
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], |row| {
            Ok(RetentionRecord {
                contact: direct_from_row(row, 0)?,
                retention: decode_column(row, 1)?,
                set_at_ms: row.get::<_, i64>(2)? as u64,
                message_id: blob_array(row, 3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Deletes every chat's messages (and delete tombstones, held edits) past its retention at
    /// `now_ms`. Returns the chats that lost messages.
    pub fn prune_messages(
        &self,
        retentions: &Retentions,
        now_ms: u64,
    ) -> Result<Vec<ConversationId>> {
        let mut pruned = Vec::new();
        for conversation in self.conversations_with_rows()? {
            let Some(cutoff) = retentions.of(&conversation).cutoff_ms(now_ms) else {
                continue;
            };
            if self.prune_conversation(&conversation, cutoff)? > 0 {
                pruned.push(conversation);
            }
        }
        self.purge_orphan_reactions()?;
        self.purge_orphan_previews()?;
        self.purge_orphan_replies()?;
        Ok(pruned)
    }

    /// Returns the messages removed.
    fn prune_conversation(&self, conversation: &ConversationId, cutoff_ms: u64) -> Result<usize> {
        let stored = conversation.to_stored();
        let removed = self.db.execute(
            "DELETE FROM messages WHERE conversation = ?1 AND sent_at_ms < ?2",
            params![stored, cutoff_ms as i64],
        )?;
        // A late copy older than the cutoff is refused on arrival, so its tombstone may go too.
        self.db.execute(
            "DELETE FROM deleted_messages WHERE conversation = ?1 AND deleted_at_ms < ?2",
            params![stored, cutoff_ms as i64],
        )?;
        self.db.execute(
            "DELETE FROM pending_edits WHERE conversation = ?1 AND edited_at_ms < ?2",
            params![stored, cutoff_ms as i64],
        )?;
        Ok(removed)
    }

    /// Chats with messages, delete tombstones or held edits.
    fn conversations_with_rows(&self) -> Result<Vec<ConversationId>> {
        let mut stmt = self.db.prepare(
            "SELECT DISTINCT conversation FROM messages
             UNION SELECT DISTINCT conversation FROM deleted_messages
             UNION SELECT DISTINCT conversation FROM pending_edits",
        )?;
        let rows = stmt.query_map([], |row| conversation_from_row(row, 0))?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// The 1:1 messages (Notes included) each chat still keeps at `now_ms`, oldest first, for
    /// syncing a linked device.
    pub fn history_within(&self, retentions: &Retentions, now_ms: u64) -> Result<Vec<HistoryItem>> {
        let mut stmt = self.db.prepare(
            "SELECT conversation, id, direction, body, sent_at_ms FROM messages
             WHERE conversation = ?1 AND sent_at_ms >= ?2",
        )?;
        let mut items = Vec::new();
        for conversation in self.conversations_with_rows()? {
            if !conversation.is_direct() {
                continue;
            }
            let cutoff = retentions.of(&conversation).cutoff_ms(now_ms).unwrap_or(0);
            let rows = stmt.query_map(params![conversation.to_stored(), cutoff as i64], |row| {
                Ok(HistoryItem {
                    contact: direct_from_row(row, 0)?,
                    outgoing: direction_from_code(row.get(2)?) == Direction::Outgoing,
                    message: ChatMessage {
                        id: blob_array(row, 1)?,
                        body: body_from_blob(row, 3)?,
                        sent_at_ms: row.get::<_, i64>(4)? as u64,
                    },
                })
            })?;
            for item in rows {
                items.push(item?);
            }
        }
        items.sort_by_key(|item| item.message.sent_at_ms);
        Ok(items)
    }
}

/// [`GroupState`] before v17, field for field.
#[derive(Deserialize)]
struct GroupStateV16 {
    group: GroupId,
    created: bool,
    name: String,
    announcement: bool,
    history_sharing: bool,
    avatar: Option<BlobHash>,
    owner: Option<UserKey>,
    members: BTreeMap<UserKey, Member>,
    departures: BTreeMap<UserKey, u32>,
    heads: Vec<OpHash>,
    seq: u64,
}

impl From<GroupStateV16> for GroupState {
    fn from(old: GroupStateV16) -> Self {
        Self {
            group: old.group,
            created: old.created,
            name: old.name,
            announcement: old.announcement,
            history_sharing: old.history_sharing,
            avatar: old.avatar,
            owner: old.owner,
            members: old.members,
            departures: old.departures,
            heads: old.heads,
            seq: old.seq,
            retention: Retention::DEFAULT,
        }
    }
}

/// [`Checkpoint`] before v17.
#[derive(Deserialize)]
struct CheckpointV16 {
    group: GroupId,
    heads: Vec<OpHash>,
    covered: Vec<OpHash>,
    snapshot: GroupStateV16,
    author: UserKey,
    signature: Signature,
}

/// A `groups` row as stored: id, state, checkpoint.
type EncodedGroupRow = (Vec<u8>, Vec<u8>, Option<Vec<u8>>);

/// v17: re-encodes stored group states and checkpoints with the default retention. A converted
/// checkpoint still folds here, but its signature covered the old encoding, so other devices
/// refuse it until the next checkpoint replaces it.
pub(super) fn upgrade_group_states(db: &Connection) -> Result<()> {
    let rows: Vec<EncodedGroupRow> = db
        .prepare("SELECT id, state, checkpoint FROM groups")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    for (id, state, checkpoint) in rows {
        let state = GroupState::from(wire::decode::<GroupStateV16>(&state)?);
        let checkpoint = checkpoint
            .and_then(|bytes| wire::decode::<CheckpointV16>(&bytes).ok())
            .map(|old| Checkpoint {
                group: old.group,
                heads: old.heads,
                covered: old.covered,
                snapshot: old.snapshot.into(),
                author: old.author,
                signature: old.signature,
            });
        db.execute(
            "UPDATE groups SET state = ?2, checkpoint = ?3 WHERE id = ?1",
            params![
                id,
                wire::encode(&state),
                checkpoint.as_ref().map(wire::encode)
            ],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::DeliveryStatus,
        wire::{Body, ChatMessage},
    };

    const WEEK: Retention = Retention::PRESETS[1];

    fn setting(id: u8, sent_at_ms: u64, retention: Retention) -> ChatMessage {
        ChatMessage {
            id: [id; 16],
            sent_at_ms,
            body: Body::Retention(retention),
        }
    }

    #[test]
    fn the_newest_setting_message_wins_in_any_order() {
        let store = Store::open_in_memory().unwrap();
        let bob = ConversationId::Direct([2; 32]);
        assert_eq!(store.retention(&bob).unwrap(), None);
        for message in [setting(2, 20, Retention::Forever), setting(1, 10, WEEK)] {
            store
                .insert_message(
                    &bob,
                    &message,
                    Direction::Incoming,
                    DeliveryStatus::Delivered,
                    None,
                )
                .unwrap();
        }
        assert_eq!(store.retention(&bob).unwrap(), Some(Retention::Forever));
        // Same time: the higher message id decides, on every device alike.
        assert!(store.apply_retention(&bob, WEEK, 20, &[3; 16]).unwrap());
        assert!(!store.apply_retention(&bob, Retention::DEFAULT, 20, &[1; 16]).unwrap());
        assert_eq!(
            store.retention_records().unwrap(),
            [RetentionRecord {
                contact: [2; 32],
                retention: WEEK,
                set_at_ms: 20,
                message_id: [3; 16],
            }]
        );
        // Groups are cached as folded, and never sent as records.
        let group = ConversationId::Group([4; 32]);
        store.put_retention(&group, WEEK).unwrap();
        store.put_retention(&group, Retention::Forever).unwrap();
        assert_eq!(store.retention(&group).unwrap(), Some(Retention::Forever));
        assert_eq!(store.retentions().unwrap().len(), 2);
        assert_eq!(store.retention_records().unwrap().len(), 1);
    }

    #[test]
    fn group_states_of_older_builds_are_upgraded() {
        let store = Store::open_in_memory().unwrap();
        let state = GroupState {
            name: "climbers".into(),
            seq: 7,
            ..GroupState::empty([5; 32])
        };
        // The new field is last, so dropping its bytes gives the v16 encoding.
        let encoded = wire::encode(&state);
        let legacy = &encoded[..encoded.len() - wire::encode(&state.retention).len()];
        store
            .db
            .execute(
                "INSERT INTO groups (id, status, view, state, joined_at_ms) VALUES (?1, 0, x'', ?2, 0)",
                params![state.group.as_slice(), legacy],
            )
            .unwrap();
        upgrade_group_states(&store.db).unwrap();
        let stored = store.load_group(&state.group).unwrap().unwrap();
        assert_eq!(stored.state, state);
        assert!(stored.checkpoint.is_none());
    }
}
