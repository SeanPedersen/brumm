//! Push alerts through the optional gateway: registers this device with the senders it accepts
//! alerts from, and signs the alerts we send to others (a direct message, an answer to an invite
//! or contact request, an incoming call).
//!
//! The registration is sent again whenever the set of accepted senders changes (a new contact,
//! a new invite, an awaited answer), so a new contact can alert us without a restart.
//!
//! The gateway is optional: every request runs in a spawned task with a short timeout and a
//! failure is only logged, so an unreachable gateway never delays or breaks delivery.

use anyhow::Result;
use nostr::prelude::{Event as SignedEvent, Keys, PublicKey};

use super::Node;
use crate::{
    clock::now_ms,
    invite::INVITE_TTL_MS,
    mailbox::inbox_keys,
    push::{AlertKind, Gateway, Operation, delivery_hash, invite_sender_keys, sender_hash},
    wire::{self, Envelope, EnvelopeId, InviteSecret, Payload},
};

/// A signed alert, ready to post once what it announces is in the mailbox.
pub(super) type Alert = (Gateway, SignedEvent);

impl Node {
    /// Registers `token` (or unregisters with `None`) and remembers it for later refreshes.
    pub(super) fn register_push(&mut self, token: Option<String>) -> Result<()> {
        self.push_token = token.clone();
        let Some(gateway) = &self.push_gateway else {
            tracing::debug!("no push gateway configured, registration skipped");
            return Ok(());
        };
        let me = self.active_me()?;
        let keys = inbox_keys(&me.device_secret);
        let allowed_senders = match token {
            Some(_) => self
                .accepted_senders()?
                .iter()
                .map(|sender| sender_hash(&keys.public_key(), sender))
                .collect(),
            None => Vec::new(),
        };
        let event = gateway.sign(
            &keys,
            Operation::Register {
                token,
                allowed_senders,
            },
        )?;
        n0_future::task::spawn(request(gateway.clone(), event, "register for push alerts"));
        Ok(())
    }

    /// Sends the registration again with the current senders, if this device registered.
    pub(super) fn refresh_push(&mut self) -> Result<()> {
        match self.push_token.clone() {
            Some(token) => self.register_push(Some(token)),
            None => Ok(()),
        }
    }

    /// Our contacts' devices, the devices whose answer we await, and one key per live invite.
    fn accepted_senders(&self) -> Result<Vec<PublicKey>> {
        let mut inboxes = Vec::new();
        for contact in self.store.contacts()? {
            for device in self.store.devices_of(&contact.user_key)? {
                inboxes.push(device.mailbox.inbox_key);
            }
        }
        for pending in self.store.pending_hellos(0)? {
            inboxes.push(pending.target.inbox_key);
        }
        let mut senders = inboxes
            .iter()
            .map(|inbox| PublicKey::from_slice(inbox))
            .collect::<Result<Vec<_>, _>>()?;
        let live_since = now_ms().saturating_sub(INVITE_TTL_MS);
        for secret in self.store.invite_secrets(live_since)? {
            senders.push(invite_sender_keys(&secret).public_key());
        }
        Ok(senders)
    }

    /// The alert for a queued envelope that is about to go to `device`'s mailbox: a direct chat
    /// message, or the answer to an invite or contact request. Nothing else alerts.
    pub(super) fn mailbox_alert(
        &self,
        device: &iroh::EndpointId,
        envelope: &EnvelopeId,
        inbox: &[u8; 32],
    ) -> Result<Option<Alert>> {
        let Some(kind) = self.alert_kind(device, envelope)? else {
            return Ok(None);
        };
        let keys = inbox_keys(&self.active_me()?.device_secret);
        self.alert(&keys, inbox, envelope, kind)
    }

    fn alert_kind(
        &self,
        device: &iroh::EndpointId,
        envelope: &EnvelopeId,
    ) -> Result<Option<AlertKind>> {
        let me = self.active_me()?.user_key();
        if let Some(conversation) = self.store.outbox_chat(device, envelope)? {
            let is_message = conversation.direct().is_some_and(|user| user != me)
                && self.store.message_of_envelope(&conversation, envelope)? == Some(*envelope);
            return Ok(is_message.then_some(AlertKind::Message));
        }
        let Some((plaintext, _)) = self.store.outbox_envelope(device, envelope)? else {
            return Ok(None);
        };
        let envelope: Envelope = wire::decode(&plaintext)?;
        Ok(matches!(envelope.payload, Payload::HelloAck(_)).then_some(AlertKind::Contact))
    }

    /// "Someone accepted your invite", for a Hello posted to the inviter's mailbox. Signed with
    /// the key the invite allows (see [`invite_sender_keys`]).
    pub(super) fn hello_alert(
        &self,
        inbox: &[u8; 32],
        secret: &InviteSecret,
        hello: &crate::crypto::Sealed,
    ) -> Result<Option<Alert>> {
        let delivery = sealed_id(hello);
        self.alert(
            &invite_sender_keys(secret),
            inbox,
            &delivery,
            AlertKind::Contact,
        )
    }

    /// "Incoming call", for an offer posted to the callee device's mailbox.
    pub(super) fn call_alert(
        &self,
        inbox: &[u8; 32],
        call: &crate::wire::CallId,
    ) -> Result<Option<Alert>> {
        let keys = inbox_keys(&self.active_me()?.device_secret);
        self.alert(&keys, inbox, call, AlertKind::Call)
    }

    fn alert(
        &self,
        signer: &Keys,
        inbox: &[u8; 32],
        delivery: &[u8; 16],
        kind: AlertKind,
    ) -> Result<Option<Alert>> {
        let Some(gateway) = &self.push_gateway else {
            return Ok(None);
        };
        let recipient = PublicKey::from_slice(inbox)?;
        let event = gateway.sign(
            signer,
            Operation::Alert {
                recipient,
                delivery: delivery_hash(&recipient, delivery),
                kind,
            },
        )?;
        Ok(Some((gateway.clone(), event)))
    }
}

/// A stable 16-byte id for a ciphertext, so a repeated post alerts once.
fn sealed_id(sealed: &crate::crypto::Sealed) -> [u8; 16] {
    let hash = blake3::hash(&sealed.ciphertext);
    let mut id = [0; 16];
    id.copy_from_slice(&hash.as_bytes()[..16]);
    id
}

/// Sends one gateway request; a failure is logged, never surfaced.
pub(super) async fn request(gateway: Gateway, event: SignedEvent, purpose: &'static str) {
    if let Err(error) = gateway.post(event).await {
        tracing::debug!(%error, "could not {purpose}");
    }
}
