//! Replies (schema v14): the quote of a reply lives next to its message in `message_replies`
//! (the stored body is plain text). A quote is resolved when a message is loaded: the live
//! original if it exists (so an edit shows in the quote), "deleted" if it was deleted, and only
//! otherwise the snapshot the sender saw.

use anyhow::Result;
use rusqlite::{OptionalExtension, params};

use super::{Store, body_from_blob, direction_from_code};
use crate::{
    api::{ConversationId, Direction, MessageView, ReplyState, ReplyView},
    identity::UserKey,
    wire::{Body, MessageId, ReplyRef},
};

/// How a quote names our own messages.
const OWN_NAME: &str = "You";

impl Store {
    pub fn insert_reply(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
        reply: &ReplyRef,
    ) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO message_replies (conversation, id, target_id, author, snippet)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                conversation.to_stored(),
                id.as_slice(),
                reply.message_id.as_slice(),
                reply.author.as_slice(),
                reply.snippet
            ],
        )?;
        Ok(())
    }

    pub(super) fn forget_replies(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<()> {
        self.db.execute(
            "DELETE FROM message_replies WHERE conversation = ?1 AND id = ?2",
            params![conversation.to_stored(), id.as_slice()],
        )?;
        Ok(())
    }

    pub(super) fn purge_orphan_replies(&self) -> Result<()> {
        self.db.execute(
            "DELETE FROM message_replies WHERE NOT EXISTS (
                SELECT 1 FROM messages WHERE messages.conversation = message_replies.conversation
                    AND messages.id = message_replies.id)",
            [],
        )?;
        Ok(())
    }

    /// The quote as it was sent, for history sync and own-device repair.
    pub fn stored_reply(
        &self,
        conversation: &ConversationId,
        id: &MessageId,
    ) -> Result<Option<ReplyRef>> {
        Ok(self
            .db
            .query_row(
                "SELECT target_id, author, snippet FROM message_replies WHERE conversation = ?1 AND id = ?2",
                params![conversation.to_stored(), id.as_slice()],
                |row| {
                    Ok(ReplyRef {
                        message_id: super::blob_array(row, 0)?,
                        author: super::blob_array(row, 1)?,
                        snippet: row.get(2)?,
                    })
                },
            )
            .optional()?)
    }

    /// What a reply to `target` quotes: its author and first line. `None`: no such message here.
    pub fn quote_of(
        &self,
        conversation: &ConversationId,
        target: &MessageId,
        me: &UserKey,
    ) -> Result<Option<ReplyRef>> {
        let row = self
            .db
            .query_row(
                "SELECT direction, body, sender FROM messages WHERE conversation = ?1 AND id = ?2",
                params![conversation.to_stored(), target.as_slice()],
                |row| {
                    Ok((
                        direction_from_code(row.get(0)?),
                        body_from_blob(row, 1)?,
                        row.get::<_, Option<Vec<u8>>>(2)?,
                    ))
                },
            )
            .optional()?;
        let Some((direction, body, sender)) = row else {
            return Ok(None);
        };
        let author = match (direction, conversation, sender) {
            (Direction::Outgoing, ..) => *me,
            (_, _, Some(sender)) if sender.len() == 32 => sender.try_into().unwrap_or_default(),
            (_, ConversationId::Direct(contact), _) => *contact,
            _ => return Ok(None),
        };
        Ok(Some(ReplyRef {
            message_id: *target,
            author,
            snippet: body.snippet(),
        }))
    }

    /// Fills in `reply` of every message in `messages` that answers another message.
    pub fn attach_replies(&self, messages: &mut [MessageView]) -> Result<()> {
        let mut me = None;
        for message in messages.iter_mut().filter(|message| !message.system) {
            let Some(sent) = self.stored_reply(&message.conversation, &message.id)? else {
                continue;
            };
            let me = match me {
                Some(me) => me,
                None => *me.insert(self.own_user_key()?),
            };
            message.reply = Some(self.resolve_reply(&message.conversation, sent, &me)?);
        }
        Ok(())
    }

    fn resolve_reply(
        &self,
        conversation: &ConversationId,
        sent: ReplyRef,
        me: &UserKey,
    ) -> Result<ReplyView> {
        let live = self.quote_of(conversation, &sent.message_id, me)?;
        let deleted = live.is_none() && self.message_deleted(conversation, &sent.message_id)?;
        let (state, shown) = match live {
            Some(live) => (ReplyState::Live, live),
            None if deleted => (ReplyState::Deleted, sent),
            None => (ReplyState::Unavailable, sent),
        };
        Ok(ReplyView {
            id: shown.message_id,
            author: self.author_name(conversation, &shown.author, me)?,
            text: if state == ReplyState::Deleted {
                String::new()
            } else {
                shown.snippet
            },
            state,
        })
    }

    fn message_deleted(&self, conversation: &ConversationId, id: &MessageId) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS (SELECT 1 FROM deleted_messages WHERE conversation = ?1 AND id = ?2)",
            params![conversation.to_stored(), id.as_slice()],
            |row| row.get(0),
        )?)
    }

    fn author_name(
        &self,
        conversation: &ConversationId,
        author: &UserKey,
        me: &UserKey,
    ) -> Result<String> {
        if author == me {
            return Ok(OWN_NAME.to_owned());
        }
        let name: Option<String> = match conversation {
            ConversationId::Direct(_) => self.contact(author)?.map(|contact| contact.display_name),
            ConversationId::Group(group) => self
                .db
                .query_row(
                    "SELECT display_name FROM group_members WHERE group_id = ?1 AND user_key = ?2",
                    params![group.as_slice(), author.as_slice()],
                    |row| row.get(0),
                )
                .optional()?,
        };
        Ok(name.unwrap_or_default())
    }

    fn own_user_key(&self) -> Result<UserKey> {
        Ok(self
            .load_identity()?
            .map(|identity| identity.profile.user_key())
            .unwrap_or_default())
    }
}

/// The wire form of a stored reply: used when a stored message is sent again.
pub fn rejoin(body: Body, reply: Option<ReplyRef>) -> Body {
    match (body, reply) {
        (Body::Text(text), Some(reply_to)) => Body::Reply { text, reply_to },
        (body, _) => body,
    }
}
