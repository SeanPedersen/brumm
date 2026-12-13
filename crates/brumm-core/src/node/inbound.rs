//! Inbound frames and mailbox letters: dispatch, decryption of sealed envelopes and applying
//! their payloads. Every decrypted ciphertext is remembered so a retried copy is acked again
//! instead of failing to decrypt (its message key is already used); until its payload was
//! applied, the plaintext is kept with it, so a retry after `TryLater` applies it. Envelopes that
//! arrive via the mailbox are acknowledged with a `Payload::Receipt` (never for receipts).
//!
//! Only a payload we refuse is answered with the final `InvalidMessage`. A ciphertext no session
//! opens gets `Undecryptable` (the sender encrypts it again), and a local failure gets
//! `TryLater`, so the sender never drops an envelope because of a problem on this side.

use anyhow::Result;
use iroh::EndpointId;

use super::Node;
use crate::{
    api::{ConversationId, DeliveryStatus, Direction, Event, Trust},
    clock::now_ms,
    crypto::{self, Sealed},
    identity::{DeviceList, UserKey},
    mailbox::{self, LetterKind, MailboxDelivery},
    store::{PendingEnvelope, SeenCiphertext},
    transport::InboundRequest,
    wire::{
        self, Avatar, ChatMessage, ContactRecord, Envelope, Frame, HistoryItem, Payload,
        RejectReason, Reply,
    },
};

impl Node {
    pub(super) fn handle_inbound(&mut self, request: InboundRequest) {
        let reply = match self.process_inbound(request.from, request.frame) {
            Ok(reply) => reply,
            Err(err) => {
                tracing::warn!(?err, "inbound frame failed");
                Reply::Rejected(RejectReason::TryLater)
            }
        };
        let _ = request.reply.send(reply);
    }

    fn process_inbound(&mut self, from: EndpointId, frame: Frame) -> Result<Reply> {
        match frame {
            Frame::Hello {
                invite_secret,
                sealed,
            } => self.accept_hello(from, invite_secret, &sealed),
            Frame::Link {
                link_secret,
                sealed,
            } => self.accept_link(from, link_secret, &sealed),
            Frame::Sealed(sealed) => {
                let processed = self.receive_sealed(from, &sealed, Via::Direct);
                // The connection is authenticated as `from`: it is online, whatever we answer.
                self.own_device_reachable(from)?;
                Ok(processed?.reply)
            }
            Frame::GroupLog(request) => self.serve_group_log(from, request),
            Frame::BlobGet { hash, offset, len } => self.serve_blob(from, hash, offset, len),
            Frame::Introduce { sealed } => {
                self.receive_request(from, &sealed)?;
                Ok(Reply::RequestReceived)
            }
        }
    }

    pub(super) fn receive_letter(&mut self, letter: MailboxDelivery) -> Result<()> {
        let posted_at_secs = mailbox::letter_mark_secs(letter.posted_at_secs, now_ms());
        self.store.advance_mailbox_since(posted_at_secs)?;
        match letter.kind {
            LetterKind::Hello(invite_secret) => {
                return self.receive_hello_letter(
                    letter.from,
                    invite_secret,
                    &letter.sealed,
                    letter.posted_at_secs,
                );
            }
            LetterKind::Introduce => return self.receive_request(letter.from, &letter.sealed),
            LetterKind::Envelope => {}
        }
        let processed = match self.receive_sealed(letter.from, &letter.sealed, Via::Mailbox) {
            Ok(processed) => processed,
            // A local failure, not the user's concern: a decrypted envelope stays pending and
            // is applied by `retry_pending_envelopes` (the sender posts a letter only once).
            Err(err) => {
                tracing::warn!(from = %letter.from, ?err, "mailbox letter could not be processed");
                return Ok(());
            }
        };
        if matches!(processed.reply, Reply::Ack { .. }) {
            self.own_device_posted(&letter.from, posted_at_secs)?;
        }
        match processed.reply {
            Reply::Ack { id } if processed.wants_receipt => {
                self.enqueue_receipt(&letter.from, vec![id])
            }
            Reply::Ack { .. } => Ok(()),
            other => {
                tracing::info!(from = %letter.from, ?other, "mailbox letter not accepted");
                Ok(())
            }
        }
    }

    fn receive_sealed(&mut self, from: EndpointId, sealed: &Sealed, via: Via) -> Result<Processed> {
        let rejected = |reason| Processed {
            reply: Reply::Rejected(reason),
            wants_receipt: false,
        };
        let me = self.me()?;
        if me.revoked {
            return Ok(rejected(RejectReason::UnknownSender));
        }
        let (Some(owner), Some(entry)) = (
            self.store.device_owner(&from)?,
            self.store.device_entry(&from)?,
        ) else {
            return self.receive_from_inviter(from, sealed, via);
        };
        let hash = *blake3::hash(&sealed.ciphertext).as_bytes();
        let plaintext = match self.store.seen_ciphertext(&hash)? {
            // Already processed (and receipted, if it came via the mailbox).
            Some(SeenCiphertext::Processed(id)) => {
                return Ok(Processed {
                    reply: Reply::Ack { id },
                    wants_receipt: false,
                });
            }
            // Decrypted before, but processing failed here (`TryLater`): apply it now.
            Some(SeenCiphertext::Pending(plaintext)) => plaintext,
            None => {
                let Self { store, me, .. } = self;
                let Some(plaintext) = me.as_mut().expect("checked above").crypto.open(
                    store,
                    &from,
                    &entry.cert.olm_identity_key,
                    sealed,
                )?
                else {
                    tracing::info!(%from, "no session opens this envelope");
                    return Ok(rejected(RejectReason::Undecryptable));
                };
                plaintext
            }
        };
        let pending = PendingEnvelope {
            from,
            plaintext,
            via_mailbox: via == Via::Mailbox,
        };
        self.process_plaintext(&hash, owner, &pending)
    }

    /// An envelope from a device that is no contact yet: only an inviter whose invite we
    /// accepted may send, on the session our Hello opened. Its `HelloAck` makes it a contact;
    /// anything it sent after that but that arrived first stays pending until then.
    fn receive_from_inviter(
        &mut self,
        from: EndpointId,
        sealed: &Sealed,
        via: Via,
    ) -> Result<Processed> {
        // The sender retries later; a letter's envelope is kept below and applied then.
        let try_later = Processed {
            reply: Reply::Rejected(RejectReason::TryLater),
            wants_receipt: false,
        };
        let Some(pending) = self.store.pending_hello(&from)? else {
            return Ok(Processed {
                reply: Reply::Rejected(RejectReason::UnknownSender),
                wants_receipt: false,
            });
        };
        let hash = *blake3::hash(&sealed.ciphertext).as_bytes();
        if self.store.seen_ciphertext(&hash)?.is_some() {
            return Ok(try_later);
        }
        let crypto = &self.me()?.crypto;
        let mut session = crypto.unpickle_session(&pending.session)?;
        let Ok(plaintext) = crypto::open(&mut session, sealed) else {
            tracing::info!(%from, "an envelope from the inviter does not open on our hello's session");
            return Ok(try_later);
        };
        self.store
            .update_pending_hello_session(&from, &crypto.pickle_session(&session))?;
        let envelope: Envelope = wire::decode(&plaintext)?;
        let held = PendingEnvelope {
            from,
            plaintext,
            via_mailbox: via == Via::Mailbox,
        };
        self.store
            .remember_ciphertext(&hash, &envelope.id, &held, now_ms())?;
        let Payload::HelloAck(profile) = envelope.payload else {
            return Ok(try_later);
        };
        self.complete_hello(&pending.target, session, &profile)?;
        self.store.ciphertext_processed(&hash)?;
        self.retry_pending_envelopes()?;
        Ok(Processed {
            reply: Reply::Ack { id: envelope.id },
            wants_receipt: true,
        })
    }

    /// Applies a decrypted envelope. Kept as pending until that succeeded: its message key is
    /// used up, so a retry cannot decrypt it again.
    fn process_plaintext(
        &mut self,
        hash: &[u8; 32],
        owner: UserKey,
        pending: &PendingEnvelope,
    ) -> Result<Processed> {
        let envelope: Envelope = wire::decode(&pending.plaintext)?;
        self.store
            .remember_ciphertext(hash, &envelope.id, pending, now_ms())?;
        let from_own_device = owner == self.me()?.user_key();
        let processed = self.apply_envelope(pending.from, owner, from_own_device, envelope)?;
        self.store.ciphertext_processed(hash)?;
        Ok(processed)
    }

    /// Applies again what failed locally before (retry tick). Needed for letters: their sender
    /// posts once and never retries through the mailbox. One from a device we no longer know
    /// is dropped.
    pub(super) fn retry_pending_envelopes(&mut self) -> Result<()> {
        if self.me.as_ref().is_none_or(|me| me.revoked) {
            return Ok(());
        }
        for (hash, pending) in self.store.pending_envelopes()? {
            let Some(owner) = self.store.device_owner(&pending.from)? else {
                // Held for an inviter's answer (see `receive_from_inviter`), else dropped.
                if self.store.pending_hello(&pending.from)?.is_none() {
                    self.store.ciphertext_processed(&hash)?;
                }
                continue;
            };
            let processed = match self.process_plaintext(&hash, owner, &pending) {
                Ok(processed) => processed,
                Err(err) => {
                    tracing::debug!(from = %pending.from, ?err, "pending envelope failed again");
                    continue;
                }
            };
            if let Reply::Ack { id } = processed.reply
                && pending.via_mailbox
                && processed.wants_receipt
            {
                self.enqueue_receipt(&pending.from, vec![id])?;
            }
        }
        Ok(())
    }

    /// Applies a decrypted envelope from `from`, a device of `owner`.
    fn apply_envelope(
        &mut self,
        from: EndpointId,
        owner: UserKey,
        from_own_device: bool,
        envelope: Envelope,
    ) -> Result<Processed> {
        let wants_receipt = !matches!(envelope.payload, Payload::Receipt(_));
        let accepted = match (envelope.payload, from_own_device) {
            (Payload::Receipt(ids), _) => {
                for id in ids {
                    self.acknowledge(&from, &id, DeliveryStatus::Delivered)?;
                }
                true
            }
            (Payload::Chat(message), false) => self.receive_chat(owner, message)?,
            (Payload::DeviceList(list), _) => self.receive_device_list(owner, list)?,
            (Payload::SentTranscript { contact, message }, true) => {
                self.receive_transcript(contact, message)?
            }
            (Payload::ContactSync(record), true) => self.receive_contact_sync(record)?,
            (Payload::Delete(ids), false) => self.receive_delete(owner, ids)?,
            (Payload::DeleteSync { contact, ids }, true) => {
                self.receive_delete_sync(contact, ids)?
            }
            (Payload::Reaction(reaction), false) => {
                self.receive_reaction(owner, reaction, false)?
            }
            (Payload::ReactionSync { contact, reaction }, true) => {
                self.receive_reaction(contact, reaction, true)?
            }
            (Payload::Edit(edit), false) => self.receive_edit(owner, edit, false)?,
            (Payload::EditSync { contact, edit }, true) => {
                self.receive_edit(contact, edit, true)?
            }
            (Payload::Avatar(avatar), from_own) => self.receive_avatar(owner, avatar, from_own)?,
            (Payload::History(items), true) => self.receive_history(items)?,
            (Payload::HistoryManifest(counts), true) => self.receive_history_manifest(counts)?,
            (Payload::SyncDigest(digest), true) => self.receive_sync_digest(from, digest)?,
            (Payload::SyncHave(have), true) => self.receive_sync_have(from, have)?,
            (Payload::SyncMessages(items), true) => self.receive_sync_messages(from, items)?,
            (Payload::GroupInvitation(invitation), false) => {
                self.receive_group_invitation(owner, invitation)?
            }
            (Payload::GroupInvitationReply(reply), false) => {
                self.receive_invitation_reply(owner, *reply)?
            }
            (Payload::GroupWelcome(welcome), false) => {
                self.receive_group_welcome(owner, *welcome)?
            }
            (Payload::GroupSync(sync), true) => self.receive_group_sync(*sync)?,
            (Payload::RetentionSync(sync), true) => self.receive_retention_sync(sync)?,
            (Payload::RetentionPreference(wish), false) => {
                self.receive_retention_preference(owner, wish)?
            }
            (Payload::Call(signal), false) => self.receive_call_signal(from, owner, signal)?,
            (payload, _) => {
                tracing::warn!(
                    ?payload,
                    from_own_device,
                    "payload not allowed from this sender"
                );
                false
            }
        };
        Ok(if accepted {
            Processed {
                reply: Reply::Ack { id: envelope.id },
                wants_receipt,
            }
        } else {
            Processed {
                reply: Reply::Rejected(RejectReason::InvalidMessage),
                wants_receipt: false,
            }
        })
    }

    fn receive_chat(&mut self, contact: UserKey, message: ChatMessage) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        // Retention lines are written by each device itself, never sent by a contact.
        if !message.body.is_valid()
            || matches!(message.body, wire::Body::Retention(_))
            || self.store.contact(&contact)?.is_none()
        {
            return Ok(false);
        }
        if self.expired(&conversation, &message)? {
            return Ok(true);
        }
        if self.store.insert_message(
            &conversation,
            &message,
            Direction::Incoming,
            DeliveryStatus::Delivered,
            Some(now_ms()),
        )? {
            self.emit_message_added(
                conversation,
                &message,
                Direction::Incoming,
                DeliveryStatus::Delivered,
            )?;
        }
        Ok(true)
    }

    /// Our other device sent `message` to `contact`.
    fn receive_transcript(&mut self, contact: UserKey, message: ChatMessage) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if !message.body.is_valid() {
            return Ok(false);
        }
        if self.expired(&conversation, &message)? {
            return Ok(true);
        }
        if self.store.insert_message(
            &conversation,
            &message,
            Direction::Outgoing,
            DeliveryStatus::Delivered,
            None,
        )? {
            self.emit_message_added(
                conversation,
                &message,
                Direction::Outgoing,
                DeliveryStatus::Delivered,
            )?;
        }
        Ok(true)
    }

    /// A contact deletes messages they sent; they cannot touch ours.
    fn receive_delete(&mut self, contact: UserKey, ids: Vec<wire::MessageId>) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if ids.len() > wire::MAX_DELETE_IDS {
            return Ok(false);
        }
        let removed = self
            .store
            .delete_messages(&conversation, &ids, Some(Direction::Incoming))?;
        if !removed.is_empty() {
            self.events.emit(Event::MessagesDeleted {
                conversation,
                ids: removed,
            });
            self.emit_preview(&conversation)?;
        }
        Ok(true)
    }

    fn receive_delete_sync(&mut self, contact: UserKey, ids: Vec<wire::MessageId>) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if ids.len() > wire::MAX_DELETE_IDS {
            return Ok(false);
        }
        let removed = self.store.delete_messages(&conversation, &ids, None)?;
        if !removed.is_empty() {
            self.events.emit(Event::MessagesDeleted {
                conversation,
                ids: removed,
            });
            self.emit_preview(&conversation)?;
        }
        Ok(true)
    }

    /// `contact` is the conversation; `mine` tells whose reaction it is. Reactions to messages we do
    /// not have (yet) are acknowledged and dropped.
    fn receive_reaction(
        &mut self,
        contact: UserKey,
        reaction: wire::Reaction,
        mine: bool,
    ) -> Result<bool> {
        let conversation = ConversationId::Direct(contact);
        if !reaction.is_valid() {
            return Ok(false);
        }
        if !self
            .store
            .message_exists(&conversation, &reaction.message_id)?
        {
            return Ok(true);
        }
        if let Some(reactions) = self.store.set_reaction(&conversation, &reaction, mine)? {
            self.events.emit(Event::ReactionsChanged {
                conversation,
                id: reaction.message_id,
                reactions,
            });
        }
        Ok(true)
    }

    /// Contacts may only set their own photo; our other devices may sync anyone's.
    fn receive_avatar(
        &mut self,
        owner: UserKey,
        avatar: Avatar,
        from_own_device: bool,
    ) -> Result<bool> {
        let allowed = avatar.is_valid()
            && (from_own_device || avatar.subject == owner)
            && (avatar.subject == self.me()?.user_key()
                || self.store.contact(&avatar.subject)?.is_some());
        if !allowed {
            return Ok(false);
        }
        self.store.set_avatar(&avatar.subject, &avatar.image)?;
        self.emit_avatar(&avatar.subject, &avatar.image);
        Ok(true)
    }

    fn receive_device_list(&mut self, owner: UserKey, list: DeviceList) -> Result<bool> {
        if list.user_key != owner || !list.verify() {
            return Ok(false);
        }
        if owner == self.me()?.user_key() {
            return self.apply_own_device_list(list).map(|()| true);
        }
        let known_seq = self
            .store
            .contact_device_list(&owner)?
            .map_or(0, |known| known.seq);
        if list.seq <= known_seq {
            return Ok(true);
        }
        let removed = self.store.set_contact_device_list(&list)?;
        self.forget_devices(&removed)?;
        tracing::info!(devices = list.entries.len(), "contact device list updated");
        if let Some(contact) = self.store.contact(&owner)? {
            self.events.emit(Event::ContactAdded(contact));
        }
        Ok(true)
    }

    fn receive_contact_sync(&mut self, record: ContactRecord) -> Result<bool> {
        let profile = record.profile;
        if !profile.devices.verify() || profile.user_key() == self.me()?.user_key() {
            return Ok(false);
        }
        let known_seq = self
            .store
            .contact_device_list(&profile.user_key())?
            .map(|known| known.seq);
        if known_seq.is_some_and(|seq| seq >= profile.devices.seq) {
            return Ok(true);
        }
        let (contact, removed) =
            self.store
                .upsert_contact(&profile, Trust::Verified, record.added_at_ms)?;
        self.forget_devices(&removed)?;
        self.events.emit(Event::ContactAdded(contact));
        self.settle_contact_request(&profile.user_key())?;
        Ok(true)
    }

    fn receive_history(&mut self, items: Vec<HistoryItem>) -> Result<bool> {
        self.insert_history(items)?;
        Ok(true)
    }

    /// Stores history items from an own device (initial chunks or reconcile repairs) and updates
    /// the history sync progress; returns the ones refused because they were deleted here.
    pub(super) fn insert_history(&mut self, items: Vec<HistoryItem>) -> Result<Vec<HistoryItem>> {
        let mut refused = Vec::new();
        let mut changed = Vec::new();
        // One item that cannot be stored must not keep the others of its chunk out: store what
        // we can, then fail, so the envelope stays pending and only that item is tried again.
        let mut first_error = None;
        for item in items {
            match self.insert_history_item(&item) {
                Ok(Stored::Inserted(conversation)) => {
                    if !changed.contains(&conversation) {
                        changed.push(conversation);
                    }
                }
                Ok(Stored::Refused) => refused.push(item),
                Ok(Stored::Skipped) => {}
                Err(err) => {
                    tracing::warn!(?err, "could not store a history item");
                    first_error.get_or_insert(err);
                }
            }
        }
        if !changed.is_empty() {
            for conversation in &changed {
                self.emit_preview(conversation)?;
            }
            self.events.emit(Event::ConversationsChanged(changed));
        }
        self.refresh_history_sync()?;
        match first_error {
            Some(err) => Err(err),
            None => Ok(refused),
        }
    }

    fn insert_history_item(&mut self, item: &HistoryItem) -> Result<Stored> {
        if !item.message.body.is_valid() {
            return Ok(Stored::Skipped);
        }
        let direction = if item.outgoing {
            Direction::Outgoing
        } else {
            Direction::Incoming
        };
        let conversation = ConversationId::Direct(item.contact);
        if self.expired(&conversation, &item.message)? {
            return Ok(Stored::Skipped);
        }
        let inserted = self.store.insert_message(
            &conversation,
            &item.message,
            direction,
            DeliveryStatus::Delivered,
            None,
        )?;
        Ok(if inserted {
            Stored::Inserted(conversation)
        } else if self.store.message_exists(&conversation, &item.message.id)? {
            Stored::Skipped
        } else {
            Stored::Refused
        })
    }
}

/// What became of one history item.
enum Stored {
    Inserted(ConversationId),
    /// Deleted here before: never re-inserted.
    Refused,
    /// Invalid, expired, or already stored.
    Skipped,
}

/// How a sealed envelope reached us.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    /// Over a connection: the reply goes back to the sender.
    Direct,
    /// A mailbox letter: acknowledged with a `Payload::Receipt`.
    Mailbox,
}

/// Result of processing one sealed envelope.
struct Processed {
    reply: Reply,
    /// The sender expects a `Payload::Receipt` if this arrived via the mailbox.
    wants_receipt: bool,
}
