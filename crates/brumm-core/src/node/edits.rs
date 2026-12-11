//! Editing the text of a sent message (Telegram style): our edit, and edits of others.
//!
//! Our edit changes the stored text at once, resets the message to pending and sends the new
//! text as its own envelope (`Payload::Edit` to the contact's devices, `Payload::EditSync` to our
//! other devices). The ticks follow that envelope until it is acked, so the sender sees whether
//! the edit arrived (`Store::begin_edit_delivery`). Receivers keep the newest edit time, accept
//! an edit only from the message's author, and hold an edit that outran its message.

use anyhow::{Result, bail, ensure};

use super::{Node, commands::direct_only};
use crate::{
    api::{ConversationId, DeliveryStatus, Direction, Event},
    clock::now_ms,
    wire::{Edit, EnvelopeId, MessageId, Payload},
};

impl Node {
    /// `Command::EditMessage` in a 1:1 conversation (Notes included).
    pub(super) fn edit_message(
        &mut self,
        conversation: ConversationId,
        id: MessageId,
        text: String,
    ) -> Result<()> {
        let me = self.active_me()?.user_key();
        let contact = direct_only(conversation)?;
        let Some(edit) = self.prepare_edit(&conversation, id, text)? else {
            return Ok(());
        };
        let is_notes = contact == me;
        // Notes are delivered to our other devices; with none, there is nobody to wait for.
        let nobody_to_wait_for = is_notes && self.own_other_devices().is_empty();
        let envelope: EnvelopeId = rand::random();
        self.announce_edit(
            &conversation,
            &edit,
            (!nobody_to_wait_for).then_some(envelope),
        )?;
        let sync = Payload::EditSync {
            contact,
            edit: edit.clone(),
        };
        if is_notes {
            self.enqueue_to_own_devices_as(envelope, sync, Some(&conversation))?;
        } else {
            self.enqueue_to_user(&contact, envelope, Payload::Edit(edit), Some(&conversation))?;
            self.enqueue_to_own_devices(sync)?;
        }
        self.flush_outbox()
    }

    /// Checks that `id` is one of our own text messages and the text really changes, and
    /// applies it locally. `None`: nothing to send.
    pub(super) fn prepare_edit(
        &mut self,
        conversation: &ConversationId,
        id: MessageId,
        text: String,
    ) -> Result<Option<Edit>> {
        let edit = Edit {
            message_id: id,
            text: text.trim().to_owned(),
            edited_at_ms: now_ms(),
        };
        ensure!(edit.is_valid(), "the edited message is empty or too long");
        let Some(current) = self.store.message_view(conversation, &id)? else {
            bail!("unknown message");
        };
        ensure!(
            current.direction == Direction::Outgoing
                && current.attachment.is_none()
                && !current.system,
            "only your own text messages can be edited"
        );
        if current.text == edit.text {
            return Ok(None);
        }
        ensure!(
            self.store
                .apply_edit(conversation, &edit, Some(Direction::Outgoing))?,
            "cannot edit this message"
        );
        Ok(Some(edit))
    }

    /// Tells the UI about our edit. With an `envelope` the message is pending again until that
    /// envelope is acked.
    pub(super) fn announce_edit(
        &mut self,
        conversation: &ConversationId,
        edit: &Edit,
        envelope: Option<EnvelopeId>,
    ) -> Result<()> {
        self.events.emit(Event::MessageEdited {
            conversation: *conversation,
            id: edit.message_id,
            text: edit.text.clone(),
        });
        if let Some(envelope) = envelope {
            self.store
                .begin_edit_delivery(conversation, &edit.message_id, &envelope)?;
            self.events.emit(Event::MessageStatusChanged {
                conversation: *conversation,
                id: edit.message_id,
                status: DeliveryStatus::Pending,
            });
        }
        self.emit_preview(conversation)
    }

    /// A contact edited a message they sent (`Payload::Edit`), or our other device edited one of
    /// ours (`Payload::EditSync`, `own_device`). An invalid edit is refused for good; one for a
    /// message we do not have yet is held until it arrives; one for a deleted message is dropped.
    pub(super) fn receive_edit(
        &mut self,
        contact: crate::identity::UserKey,
        edit: Edit,
        own_device: bool,
    ) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if !edit.is_valid() {
            return Ok(false);
        }
        let author = (!own_device).then_some(Direction::Incoming);
        if self.store.apply_edit(&conversation, &edit, author)? {
            self.events.emit(Event::MessageEdited {
                conversation,
                id: edit.message_id,
                text: edit.text,
            });
            self.emit_preview(&conversation)?;
        } else if !self.store.message_known(&conversation, &edit.message_id)? {
            self.store.hold_edit(&conversation, &edit)?;
        }
        Ok(true)
    }
}
