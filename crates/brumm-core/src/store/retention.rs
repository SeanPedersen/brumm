//! Disappearing messages (SPEC.md §6.8): both sides' choices per 1:1 chat (`retention_choices`,
//! schema v18), our default for 1:1 chats (`meta`), groups' folded settings (`group_retention`,
//! a cache of their op logs), pruning by them, and the history a freshly linked device gets (what
//! each chat still keeps). Also the upgrades: v17 appended [`GroupState::retention`], v18 split the
//! v17 `chat_retention` table into the two above.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use ed25519_dalek::Signature;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;

use super::{
    DIRECT_ONLY, Store, blob_array, body_from_blob, conversation_from_row, direct_from_row,
    direction_from_code, get_meta, groups::decode_column, has_table, set_meta,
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
    retention::{DirectChoices, Retention, Retentions},
    wire::{self, ChatMessage, HistoryItem, RetentionRecord, TimedRetention},
};

/// The schema that appended [`GroupState::retention`].
pub(super) const GROUP_RETENTION_SCHEMA_VERSION: i64 = 17;
pub(super) const RETENTION_SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS retention_choices (
    conversation  BLOB PRIMARY KEY,
    mine          BLOB,
    mine_at_ms    INTEGER NOT NULL DEFAULT 0,
    theirs        BLOB,
    theirs_at_ms  INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS group_retention (
    conversation  BLOB PRIMARY KEY,
    retention     BLOB NOT NULL
);
";
const META_RETENTION_DEFAULT: &str = "retention_default";
/// The v17 table: one last-write-wins setting per chat.
const V17_TABLE: &str = "chat_retention";
const GROUP_ONLY: &str = "substr(conversation, 1, 1) = x'01'";
const CHOICE_COLUMNS: &str = "conversation, mine, mine_at_ms, theirs, theirs_at_ms";

impl Store {
    /// Our choice for a 1:1 chat (`None`: follow our default), if newer than the stored one.
    /// Returns whether it was kept.
    pub fn set_my_retention(
        &self,
        conversation: &ConversationId,
        mine: Option<Retention>,
        at_ms: u64,
    ) -> Result<bool> {
        let changed = self.db.execute(
            "INSERT INTO retention_choices (conversation, mine, mine_at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (conversation) DO UPDATE SET mine = excluded.mine, mine_at_ms = excluded.mine_at_ms
             WHERE excluded.mine_at_ms > retention_choices.mine_at_ms",
            params![
                conversation.to_stored(),
                mine.as_ref().map(wire::encode),
                at_ms as i64
            ],
        )?;
        Ok(changed > 0)
    }

    /// The contact's wish for our 1:1 chat, if newer than the stored one.
    pub fn set_their_retention(
        &self,
        conversation: &ConversationId,
        theirs: TimedRetention,
    ) -> Result<bool> {
        let changed = self.db.execute(
            "INSERT INTO retention_choices (conversation, theirs, theirs_at_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (conversation) DO UPDATE SET theirs = excluded.theirs, theirs_at_ms = excluded.theirs_at_ms
             WHERE excluded.theirs_at_ms > retention_choices.theirs_at_ms",
            params![
                conversation.to_stored(),
                wire::encode(&theirs.retention),
                theirs.at_ms as i64
            ],
        )?;
        Ok(changed > 0)
    }

    pub fn direct_choices(&self, conversation: &ConversationId) -> Result<DirectChoices> {
        Ok(self
            .retention_record(conversation)?
            .map(|record| choices_of(&record))
            .unwrap_or_default())
    }

    /// A 1:1 chat's choices with their times.
    pub fn retention_record(
        &self,
        conversation: &ConversationId,
    ) -> Result<Option<RetentionRecord>> {
        let sql = format!("SELECT {CHOICE_COLUMNS} FROM retention_choices WHERE conversation = ?1");
        Ok(self
            .db
            .query_row(&sql, params![conversation.to_stored()], record_from_row)
            .optional()?)
    }

    /// Every 1:1 chat's choices, for a freshly linked device.
    pub fn retention_records(&self) -> Result<Vec<RetentionRecord>> {
        let sql = format!("SELECT {CHOICE_COLUMNS} FROM retention_choices WHERE {DIRECT_ONLY}");
        let mut stmt = self.db.prepare(&sql)?;
        let rows = stmt.query_map([], record_from_row)?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Our default for 1:1 chats, `None` until the user picked one.
    pub fn default_retention(&self) -> Result<Option<TimedRetention>> {
        get_meta(&self.db, META_RETENTION_DEFAULT)?
            .map(|bytes| Ok(wire::decode(&bytes)?))
            .transpose()
    }

    /// Keeps `default` if it is newer than the stored one; returns whether it did.
    pub fn set_default_retention(&self, default: TimedRetention) -> Result<bool> {
        if self
            .default_retention()?
            .is_some_and(|stored| stored.at_ms >= default.at_ms)
        {
            return Ok(false);
        }
        set_meta(&self.db, META_RETENTION_DEFAULT, &wire::encode(&default))?;
        Ok(true)
    }

    /// A group's setting as its folded op log has it.
    pub fn put_group_retention(
        &self,
        conversation: &ConversationId,
        retention: Retention,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO group_retention (conversation, retention) VALUES (?1, ?2)",
            params![conversation.to_stored(), wire::encode(&retention)],
        )?;
        Ok(())
    }

    pub fn group_retention(&self, conversation: &ConversationId) -> Result<Option<Retention>> {
        Ok(self
            .db
            .query_row(
                "SELECT retention FROM group_retention WHERE conversation = ?1",
                params![conversation.to_stored()],
                |row| decode_column(row, 0),
            )
            .optional()?)
    }

    /// Every chat's retention, as the pure rules need it.
    pub fn retentions(&self, notes: ConversationId) -> Result<Retentions> {
        let default = self
            .default_retention()?
            .map_or(Retention::DEFAULT, |default| default.retention);
        let sql = format!("SELECT {CHOICE_COLUMNS} FROM retention_choices");
        let mut stmt = self.db.prepare_cached(&sql)?;
        let direct = stmt
            .query_map([], |row| {
                Ok((
                    conversation_from_row(row, 0)?,
                    choices_of(&record_from_row(row)?),
                ))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        let mut stmt = self
            .db
            .prepare_cached("SELECT conversation, retention FROM group_retention")?;
        let groups = stmt
            .query_map([], |row| {
                Ok((conversation_from_row(row, 0)?, decode_column(row, 1)?))
            })?
            .collect::<Result<HashMap<_, _>, _>>()?;
        Ok(Retentions::new(notes, default, direct, groups))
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

fn choices_of(record: &RetentionRecord) -> DirectChoices {
    DirectChoices {
        mine: record.mine,
        theirs: record.theirs,
    }
}

fn record_from_row(row: &rusqlite::Row) -> rusqlite::Result<RetentionRecord> {
    let optional = |index| -> rusqlite::Result<Option<Retention>> {
        let bytes: Option<Vec<u8>> = row.get(index)?;
        bytes
            .map(|bytes| {
                wire::decode(&bytes).map_err(|err| {
                    rusqlite::Error::FromSqlConversionFailure(
                        index,
                        rusqlite::types::Type::Blob,
                        Box::new(err),
                    )
                })
            })
            .transpose()
    };
    Ok(RetentionRecord {
        contact: direct_from_row(row, 0)?,
        mine: optional(1)?,
        mine_at_ms: row.get::<_, i64>(2)? as u64,
        theirs: optional(3)?,
        theirs_at_ms: row.get::<_, i64>(4)? as u64,
    })
}

/// v18: the v17 table held one last-write-wins setting per chat. A 1:1 chat's becomes our choice
/// (both sides held the same one, so the chat keeps it); a group's moves to `group_retention`.
pub(super) fn upgrade_chat_retention(db: &Connection) -> Result<()> {
    if !has_table(db, V17_TABLE)? {
        return Ok(());
    }
    db.execute_batch(&format!(
        "INSERT OR IGNORE INTO retention_choices (conversation, mine, mine_at_ms)
             SELECT conversation, retention, set_at_ms FROM {V17_TABLE} WHERE {DIRECT_ONLY};
         INSERT OR IGNORE INTO group_retention (conversation, retention)
             SELECT conversation, retention FROM {V17_TABLE} WHERE {GROUP_ONLY};
         DROP TABLE {V17_TABLE};"
    ))?;
    Ok(())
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

    const WEEK: Retention = Retention::PRESETS[1];
    const BOB: ConversationId = ConversationId::Direct([2; 32]);

    fn timed(retention: Retention, at_ms: u64) -> TimedRetention {
        TimedRetention { retention, at_ms }
    }

    #[test]
    fn each_side_keeps_its_newest_wish() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(
            store.direct_choices(&BOB).unwrap(),
            DirectChoices::default()
        );
        assert!(store.set_my_retention(&BOB, Some(WEEK), 20).unwrap());
        assert!(
            !store
                .set_my_retention(&BOB, Some(Retention::Forever), 10)
                .unwrap()
        );
        assert!(
            store
                .set_their_retention(&BOB, timed(Retention::Forever, 5))
                .unwrap()
        );
        assert!(!store.set_their_retention(&BOB, timed(WEEK, 5)).unwrap());
        assert_eq!(
            store.retention_records().unwrap(),
            [RetentionRecord {
                contact: [2; 32],
                mine: Some(WEEK),
                mine_at_ms: 20,
                theirs: Some(Retention::Forever),
                theirs_at_ms: 5,
            }]
        );
        // Back to following our default is a choice too.
        assert!(store.set_my_retention(&BOB, None, 30).unwrap());
        assert_eq!(store.direct_choices(&BOB).unwrap().mine, None);

        assert_eq!(store.default_retention().unwrap(), None);
        assert!(store.set_default_retention(timed(WEEK, 7)).unwrap());
        assert!(
            !store
                .set_default_retention(timed(Retention::Forever, 7))
                .unwrap()
        );
        let group = ConversationId::Group([4; 32]);
        store
            .put_group_retention(&group, Retention::Forever)
            .unwrap();
        let retentions = store.retentions(ConversationId::Direct([1; 32])).unwrap();
        assert_eq!(
            retentions.of(&BOB),
            WEEK,
            "our default, shorter than theirs"
        );
        assert_eq!(retentions.of(&group), Retention::Forever);
        assert_eq!(
            store.retention_records().unwrap().len(),
            1,
            "groups are no records"
        );
    }

    #[test]
    fn a_v17_table_becomes_choices_and_group_settings() {
        let store = Store::open_in_memory().unwrap();
        let group = ConversationId::Group([4; 32]);
        store
            .db
            .execute_batch(&format!(
                "CREATE TABLE {V17_TABLE} (conversation BLOB PRIMARY KEY, retention BLOB NOT NULL,
                     set_at_ms INTEGER NOT NULL, message_id BLOB NOT NULL)"
            ))
            .unwrap();
        for (chat, at_ms) in [(BOB, 9), (group, 0)] {
            store
                .db
                .execute(
                    &format!("INSERT INTO {V17_TABLE} VALUES (?1, ?2, ?3, x'')"),
                    params![chat.to_stored(), wire::encode(&WEEK), at_ms],
                )
                .unwrap();
        }
        upgrade_chat_retention(&store.db).unwrap();
        assert!(!has_table(&store.db, V17_TABLE).unwrap());
        let record = store.retention_record(&BOB).unwrap().unwrap();
        assert_eq!(
            (record.mine, record.mine_at_ms, record.theirs),
            (Some(WEEK), 9, None)
        );
        assert_eq!(store.group_retention(&group).unwrap(), Some(WEEK));
        // Nothing left to upgrade the second time.
        upgrade_chat_retention(&store.db).unwrap();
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
