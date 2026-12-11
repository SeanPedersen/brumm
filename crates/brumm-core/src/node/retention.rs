//! Disappearing messages (SPEC.md §6.8), node glue: our wishes (per chat and the default for 1:1
//! chats), the contacts' wishes, groups' settings, the chat line when the outcome changes,
//! refusing late copies of expired messages, and pruning.
//!
//! 1:1 chats: our wish (the chat's choice, else our default) goes to the contact as
//! `Payload::RetentionPreference` whenever it changes, and to our own devices as
//! `Payload::RetentionSync`; the shorter of both wishes applies ([`crate::retention`]). A new
//! contact only hears from us when our wish is not the standard default, since a contact that
//! never said anything counts as the standard default. When the outcome changes every device writes
//! the same line (same id from the deciding change), never sent to the contact.

use anyhow::{Context, Result};

use super::Node;
use crate::{
    api::{ConversationId, DeliveryStatus, Direction, Event, RetentionView},
    clock::now_ms,
    group::OpKind,
    identity::UserKey,
    retention::{DirectChoices, Retention, Retentions},
    wire::{Body, ChatMessage, MessageId, Payload, RetentionRecord, RetentionSync, TimedRetention},
};

const LINE_ID_CONTEXT: &str = "brumm 2026 retention line v1";

impl Node {
    /// `Command::SetRetention`.
    pub(super) fn set_retention(
        &mut self,
        conversation: ConversationId,
        retention: Option<Retention>,
    ) -> Result<()> {
        let contact = match conversation {
            ConversationId::Group(group) => {
                let retention = retention.context("a group needs a retention")?;
                if self.retention_view(&conversation)?.effective != retention {
                    self.change_group(group, OpKind::SetRetention(retention))?;
                }
                return Ok(());
            }
            ConversationId::Direct(contact) => contact,
        };
        let is_notes = contact == self.active_me()?.user_key();
        if !is_notes {
            self.store.contact(&contact)?.context("unknown contact")?;
        }
        if self.store.direct_choices(&conversation)?.mine == retention {
            return Ok(());
        }
        let before = self.retentions()?;
        let at_ms = now_ms();
        self.store
            .set_my_retention(&conversation, retention, at_ms)?;
        let record = self
            .store
            .retention_record(&conversation)?
            .context("just stored")?;
        self.enqueue_to_own_devices(Payload::RetentionSync(RetentionSync {
            default: None,
            chats: vec![record],
        }))?;
        if !is_notes {
            self.send_retention_preference(&contact, at_ms)?;
        }
        self.retention_updated(&before, &[conversation])?;
        self.flush_outbox()
    }

    /// `Command::SetDefaultRetention`: every 1:1 chat that follows the default tells its contact.
    pub(super) fn set_default_retention(&mut self, retention: Retention) -> Result<()> {
        if self.default_retention()? == retention {
            return Ok(());
        }
        let before = self.retentions()?;
        let default = TimedRetention {
            retention,
            at_ms: now_ms(),
        };
        self.store.set_default_retention(default)?;
        self.enqueue_to_own_devices(Payload::RetentionSync(RetentionSync {
            default: Some(default),
            chats: Vec::new(),
        }))?;
        self.events.emit(Event::DefaultRetention(retention));
        let contacts = self.contact_keys()?;
        for contact in &contacts {
            let follows_default = self
                .store
                .direct_choices(&ConversationId::Direct(*contact))?
                .mine
                .is_none();
            if follows_default {
                self.send_retention_preference(contact, default.at_ms)?;
            }
        }
        let chats: Vec<ConversationId> = contacts.into_iter().map(ConversationId::Direct).collect();
        self.retention_updated(&before, &chats)?;
        self.flush_outbox()
    }

    /// A new contact learns our wish unless it is the standard default (what it assumes anyway).
    pub(super) fn announce_retention_to(&mut self, contact: &UserKey) -> Result<()> {
        let wish = self
            .store
            .direct_choices(&ConversationId::Direct(*contact))?
            .my_preference(self.default_retention()?);
        if wish == Retention::DEFAULT {
            return Ok(());
        }
        self.send_retention_preference(contact, now_ms())
    }

    fn send_retention_preference(&mut self, contact: &UserKey, at_ms: u64) -> Result<()> {
        let retention = self
            .store
            .direct_choices(&ConversationId::Direct(*contact))?
            .my_preference(self.default_retention()?);
        self.enqueue_to_user(
            contact,
            rand::random(),
            Payload::RetentionPreference(TimedRetention { retention, at_ms }),
            None,
        )
    }

    /// From a contact: its wish for our chat.
    pub(super) fn receive_retention_preference(
        &mut self,
        contact: UserKey,
        wish: TimedRetention,
    ) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if self.store.contact(&contact)?.is_none() {
            return Ok(false);
        }
        let before = self.retentions()?;
        if self.store.set_their_retention(&conversation, wish)? {
            self.retention_updated(&before, &[conversation])?;
        }
        Ok(true)
    }

    /// From our other device: our default and choices, or the contacts' wishes for a new device.
    pub(super) fn receive_retention_sync(&mut self, sync: RetentionSync) -> Result<bool> {
        let before = self.retentions()?;
        let mut changed = Vec::new();
        if let Some(default) = sync.default
            && self.store.set_default_retention(default)?
        {
            self.events.emit(Event::DefaultRetention(default.retention));
            changed.extend(self.contact_keys()?.into_iter().map(ConversationId::Direct));
        }
        for record in sync.chats {
            let conversation = ConversationId::Direct(record.contact);
            if self.apply_retention_record(&conversation, &record)?
                && !changed.contains(&conversation)
            {
                changed.push(conversation);
            }
        }
        self.retention_updated(&before, &changed)?;
        Ok(true)
    }

    /// Returns whether either side's wish changed.
    fn apply_retention_record(
        &mut self,
        conversation: &ConversationId,
        record: &RetentionRecord,
    ) -> Result<bool> {
        let mine = record.mine_at_ms > 0
            && self
                .store
                .set_my_retention(conversation, record.mine, record.mine_at_ms)?;
        let theirs = match record.theirs {
            Some(retention) if record.theirs_at_ms > 0 => self.store.set_their_retention(
                conversation,
                TimedRetention {
                    retention,
                    at_ms: record.theirs_at_ms,
                },
            )?,
            _ => false,
        };
        Ok(mine || theirs)
    }

    /// Everything a freshly linked device needs: our default and every 1:1 chat's wishes.
    pub(super) fn retention_snapshot(&self) -> Result<RetentionSync> {
        Ok(RetentionSync {
            default: self.store.default_retention()?,
            chats: self.store.retention_records()?,
        })
    }

    /// A group's folded setting, cached for pruning and the UI.
    pub(super) fn cache_group_retention(
        &mut self,
        conversation: &ConversationId,
        retention: Retention,
    ) -> Result<()> {
        if self
            .store
            .group_retention(conversation)?
            .unwrap_or_default()
            == retention
        {
            return Ok(());
        }
        let before = self.retentions()?;
        self.store.put_group_retention(conversation, retention)?;
        self.retention_updated(&before, &[*conversation])
    }

    /// Every chat's retention.
    pub(super) fn retentions(&self) -> Result<Retentions> {
        self.store.retentions(self.me()?.notes())
    }

    pub(super) fn retention_view(&self, conversation: &ConversationId) -> Result<RetentionView> {
        Ok(view_of(
            &self.retentions()?,
            conversation,
            &self.me()?.notes(),
        ))
    }

    fn default_retention(&self) -> Result<Retention> {
        Ok(self
            .store
            .default_retention()?
            .map_or(Retention::DEFAULT, |default| default.retention))
    }

    fn contact_keys(&self) -> Result<Vec<UserKey>> {
        Ok(self
            .store
            .contacts()?
            .into_iter()
            .map(|contact| contact.user_key)
            .collect())
    }

    /// A late copy of a message its chat no longer keeps (a slow letter, a device that has not
    /// pruned yet) is not stored.
    pub(super) fn expired(
        &self,
        conversation: &ConversationId,
        message: &ChatMessage,
    ) -> Result<bool> {
        if matches!(message.body, Body::Retention(_)) {
            return Ok(false);
        }
        Ok(self
            .retentions()?
            .expired(conversation, message.sent_at_ms, now_ms()))
    }

    /// After wishes changed: tell the UI, write a line where the outcome of a 1:1 chat changed,
    /// and drop what the chats no longer keep.
    fn retention_updated(&mut self, before: &Retentions, chats: &[ConversationId]) -> Result<()> {
        let after = self.retentions()?;
        let notes = self.me()?.notes();
        let mut shortened = false;
        for conversation in chats {
            let (old, new) = (before.decide(conversation), after.decide(conversation));
            self.events.emit(Event::RetentionChanged {
                conversation: *conversation,
                retention: view_of(&after, conversation, &notes),
            });
            if old.effective == new.effective {
                continue;
            }
            shortened |= new.effective.is_shorter_than(old.effective);
            if conversation.is_direct() {
                self.write_retention_line(conversation, new.effective, new.by_them)?;
            }
        }
        if shortened {
            self.prune_messages()?;
        }
        Ok(())
    }

    /// The line for a new outcome. Its time is the latest change known here, and its id derives
    /// from it, so own devices that saw the same changes write the same line.
    fn write_retention_line(
        &mut self,
        conversation: &ConversationId,
        retention: Retention,
        by_them: bool,
    ) -> Result<()> {
        let record = self.store.retention_record(conversation)?;
        let default_at_ms = self
            .store
            .default_retention()?
            .map_or(0, |default| default.at_ms);
        let latest_ms = record
            .as_ref()
            .map_or(0, |record| record.mine_at_ms.max(record.theirs_at_ms))
            .max(default_at_ms);
        let sent_at_ms = if latest_ms > 0 { latest_ms } else { now_ms() };
        let message = ChatMessage {
            id: line_id(conversation, retention, by_them, sent_at_ms),
            sent_at_ms,
            body: Body::Retention(retention),
        };
        let direction = if by_them {
            Direction::Incoming
        } else {
            Direction::Outgoing
        };
        if self.store.insert_message(
            conversation,
            &message,
            direction,
            DeliveryStatus::Delivered,
            None,
        )? {
            self.emit_message_added(
                *conversation,
                &message,
                direction,
                DeliveryStatus::Delivered,
            )?;
        }
        Ok(())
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

fn view_of(
    retentions: &Retentions,
    conversation: &ConversationId,
    notes: &ConversationId,
) -> RetentionView {
    let decision = retentions.decide(conversation);
    let choices = if conversation.is_direct() {
        retentions.choices(conversation)
    } else {
        DirectChoices::default()
    };
    RetentionView {
        effective: decision.effective,
        mine: choices.mine,
        theirs: if conversation == notes {
            None
        } else {
            choices.theirs
        },
        by_them: decision.by_them,
    }
}

fn line_id(
    conversation: &ConversationId,
    retention: Retention,
    by_them: bool,
    sent_at_ms: u64,
) -> MessageId {
    let mut hasher = blake3::Hasher::new_derive_key(LINE_ID_CONTEXT);
    hasher.update(&conversation.to_stored());
    hasher.update(&crate::wire::encode(&retention));
    hasher.update(&[u8::from(by_them)]);
    hasher.update(&sent_at_ms.to_le_bytes());
    let mut id = MessageId::default();
    let width = id.len();
    id.copy_from_slice(&hasher.finalize().as_bytes()[..width]);
    id
}
