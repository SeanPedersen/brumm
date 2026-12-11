//! Message edits (schema v13): replacing the text of a stored message, last write wins by the
//! edit time; edits that outrun their message; and which message an envelope's ack belongs to
//! once its edit is in flight.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::{MAX_PENDING_EDITS, Store, direction_code, status_code};
use crate::{
    api::{ConversationId, DeliveryStatus, Direction},
    wire::{self, Body, Edit, EnvelopeId, MessageId},
};

/// postcard writes the enum variant index first; `Body::File` is variant 1, `Body::Call`
/// variant 3 and `Body::Retention` variant 4. Only text messages can be edited.
const UNEDITABLE_BODY_TAGS: &str = "x'01', x'03', x'04'";

impl Store {
    /// Replaces the text of a stored text message when `edit` is newer than the last edit.
    /// `only` restricts whose message it may be (a contact may only edit its own).
    /// `true` when the stored text changed.
    pub fn apply_edit(
        &self,
        conversation: &ConversationId,
        edit: &Edit,
        only: Option<Direction>,
    ) -> Result<bool> {
        let changed = self.db.execute(
            &format!(
                "UPDATE messages SET body = ?3, edited_at_ms = ?4
                 WHERE conversation = ?1 AND id = ?2 AND substr(body, 1, 1) NOT IN ({UNEDITABLE_BODY_TAGS})
                   AND (?5 IS NULL OR direction = ?5)
                   AND (edited_at_ms IS NULL OR edited_at_ms < ?4)"
            ),
            params![
                conversation.to_stored(),
                edit.message_id.as_slice(),
                wire::encode(&Body::Text(edit.text.clone())),
                edit.edited_at_ms as i64,
                only.map(direction_code),
            ],
        )?;
        Ok(changed == 1)
    }

    /// Keeps an edit whose message has not arrived yet (the newest per message, bounded).
    pub fn hold_edit(&self, conversation: &ConversationId, edit: &Edit) -> Result<()> {
        self.db.execute(
            "INSERT INTO pending_edits (conversation, id, text, edited_at_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (conversation, id) DO UPDATE SET text = excluded.text, edited_at_ms = excluded.edited_at_ms
             WHERE excluded.edited_at_ms > pending_edits.edited_at_ms",
            params![
                conversation.to_stored(),
                edit.message_id.as_slice(),
                edit.text,
                edit.edited_at_ms as i64
            ],
        )?;
        self.db.execute(
            "DELETE FROM pending_edits WHERE rowid IN
                (SELECT rowid FROM pending_edits ORDER BY edited_at_ms DESC LIMIT -1 OFFSET ?1)",
            params![MAX_PENDING_EDITS],
        )?;
        Ok(())
    }

    /// Applies (and forgets) the edit that arrived before this message, if any.
    pub(super) fn apply_held_edit(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<()> {
        let held = self
            .db
            .query_row(
                "DELETE FROM pending_edits WHERE conversation = ?1 AND id = ?2 RETURNING text, edited_at_ms",
                params![conversation.to_stored(), id.as_slice()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? as u64)),
            )
            .optional()?;
        if let Some((text, edited_at_ms)) = held {
            let edit = Edit {
                message_id: *id,
                text,
                edited_at_ms,
            };
            if edit.is_valid() {
                self.apply_edit(conversation, &edit, None)?;
            }
        }
        Ok(())
    }

    /// Our edit of a message went out under `envelope`: the message is pending again, and that
    /// envelope's acks (not the original's) set its ticks from now on.
    pub fn begin_edit_delivery(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
        envelope: &EnvelopeId,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET status = ?3, edit_envelope = ?4 WHERE conversation = ?1 AND id = ?2",
            params![
                conversation.to_stored(),
                id.as_slice(),
                status_code(DeliveryStatus::Pending),
                envelope.as_slice()
            ],
        )?;
        Ok(())
    }

    /// The message whose ticks the envelope `envelope` decides: the message of that id, unless
    /// an edit of it is in flight, or the message whose edit travels in that envelope.
    pub fn message_of_envelope(
        &self,
        conversation: &ConversationId,
        envelope: &EnvelopeId,
    ) -> Result<Option<MessageId>> {
        let id: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT id FROM messages WHERE conversation = ?1
                   AND ((id = ?2 AND edit_envelope IS NULL) OR edit_envelope = ?2)",
                params![conversation.to_stored(), envelope.as_slice()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(id.and_then(|id| id.try_into().ok()))
    }

    /// The edit of this message was delivered: its original envelope counts for the ticks again.
    pub fn finish_edit_delivery(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<()> {
        self.db.execute(
            "UPDATE messages SET edit_envelope = NULL WHERE conversation = ?1 AND id = ?2",
            params![conversation.to_stored(), id.as_slice()],
        )?;
        Ok(())
    }

    /// Ids of our messages in `ids`' conversation that were edited, with the edit time.
    pub fn edited_among(
        &self,
        conversation: &ConversationId,
        ids: &[MessageId],
    ) -> Result<Vec<(MessageId, Edit)>> {
        let mut stmt = self.db.prepare_cached(
            "SELECT body, edited_at_ms FROM messages WHERE conversation = ?1 AND id = ?2 AND edited_at_ms IS NOT NULL",
        )?;
        let mut edits = Vec::new();
        for id in ids {
            let row = stmt
                .query_row(params![conversation.to_stored(), id.as_slice()], |row| {
                    Ok((super::body_from_blob(row, 0)?, row.get::<_, i64>(1)? as u64))
                })
                .optional()?;
            if let Some((Body::Text(text), edited_at_ms)) = row {
                edits.push((
                    *id,
                    Edit {
                        message_id: *id,
                        text,
                        edited_at_ms,
                    },
                ));
            }
        }
        Ok(edits)
    }
}
