//! Disappearing messages (SPEC.md §6.8), node glue: changing a chat's setting, taking in new
//! settings (setting messages, own-device sync, group ops), refusing late copies of expired
//! messages, and pruning.
//!
//! A 1:1 chat (or Notes) changes its setting with a [`Body::Retention`] message, sent like any
//! message: storing it updates `chat_retention` (last write wins), so receiving, transcripts,
//! history sync and reconcile repairs all carry the setting. Groups change it by an admin op;
//! `chat_retention` caches the folded value there.

use anyhow::{Context, Result};

use super::Node;
use crate::{
    api::{ConversationId, Event},
    clock::now_ms,
    group::OpKind,
    retention::{Retention, Retentions},
    wire::{Body, ChatMessage, RetentionRecord},
};

impl Node {
    /// `Command::SetRetention`.
    pub(super) fn set_retention(
        &mut self,
        conversation: ConversationId,
        retention: Retention,
    ) -> Result<()> {
        if self.retention_of(&conversation)? == retention {
            return Ok(());
        }
        let contact = match conversation {
            ConversationId::Group(group) => {
                self.change_group(group, OpKind::SetRetention(retention))?;
                return Ok(());
            }
            ConversationId::Direct(contact) => contact,
        };
        if contact != self.active_me()?.user_key() {
            self.store.contact(&contact)?.context("unknown contact")?;
        }
        let message = ChatMessage {
            id: rand::random(),
            sent_at_ms: now_ms(),
            body: Body::Retention(retention),
        };
        self.send_chat_message(conversation, message)
    }

    /// Every chat's setting.
    pub(super) fn retentions(&self) -> Result<Retentions> {
        Ok(Retentions::new(
            self.me()?.notes(),
            self.store.retentions()?,
        ))
    }

    pub(super) fn retention_of(&self, conversation: &ConversationId) -> Result<Retention> {
        Ok(match self.store.retention(conversation)? {
            Some(retention) => retention,
            None => Retention::default_for(*conversation == self.me()?.notes()),
        })
    }

    /// A late copy of a message its chat no longer keeps (a slow letter, a device that has not
    /// pruned yet) is not stored. Setting messages always are: they carry the setting.
    pub(super) fn expired(
        &self,
        conversation: &ConversationId,
        message: &ChatMessage,
    ) -> Result<bool> {
        if matches!(message.body, Body::Retention(_)) {
            return Ok(false);
        }
        Ok(self
            .retention_of(conversation)?
            .cutoff_ms(now_ms())
            .is_some_and(|cutoff| message.sent_at_ms < cutoff))
    }

    /// After storing `message`: a setting message may have changed its chat's setting.
    pub(super) fn after_setting_message(
        &mut self,
        conversation: &ConversationId,
        message: &ChatMessage,
    ) -> Result<()> {
        if matches!(message.body, Body::Retention(_)) {
            self.retention_changed(conversation)?;
        }
        Ok(())
    }

    /// Own-device sync: the settings of a freshly linked device's 1:1 chats.
    pub(super) fn receive_retention_sync(&mut self, records: Vec<RetentionRecord>) -> Result<bool> {
        for record in records {
            let conversation = ConversationId::Direct(record.contact);
            if self.store.apply_retention(
                &conversation,
                record.retention,
                record.set_at_ms,
                &record.message_id,
            )? {
                self.retention_changed(&conversation)?;
            }
        }
        Ok(true)
    }

    /// A group's folded setting, cached for pruning and the UI.
    pub(super) fn cache_group_retention(
        &mut self,
        conversation: &ConversationId,
        retention: Retention,
    ) -> Result<()> {
        if self.retention_of(conversation)? == retention {
            return Ok(());
        }
        self.store.put_retention(conversation, retention)?;
        self.retention_changed(conversation)
    }

    /// Tells the UI and drops what the chat no longer keeps.
    fn retention_changed(&mut self, conversation: &ConversationId) -> Result<()> {
        let retention = self.retention_of(conversation)?;
        self.events.emit(Event::RetentionChanged {
            conversation: *conversation,
            retention,
        });
        self.prune_messages()
    }

    /// Deletes every chat's messages past its retention; shown chats reload.
    pub(super) fn prune_messages(&self) -> Result<()> {
        let pruned = self.store.prune_messages(&self.retentions()?, now_ms())?;
        if pruned.is_empty() {
            return Ok(());
        }
        tracing::info!(chats = pruned.len(), "pruned messages past retention");
        for conversation in &pruned {
            self.emit_preview(conversation)?;
        }
        self.events.emit(Event::ConversationsChanged(pruned));
        Ok(())
    }
}
