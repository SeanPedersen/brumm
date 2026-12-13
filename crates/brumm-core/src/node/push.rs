//! Registers the current device and signals after a direct chat message is mailboxed.
//!
//! The gateway is optional: every request runs in a spawned task with a short timeout and a
//! failure is only logged, so an unreachable gateway never delays or breaks delivery.

use anyhow::Result;
use nostr::prelude::{Event as SignedEvent, PublicKey};

use super::Node;
use crate::{
    mailbox::inbox_keys,
    push::{Gateway, Operation, delivery_hash, sender_hash},
    wire::EnvelopeId,
};

impl Node {
    pub(super) fn register_push(&mut self, token: Option<String>) -> Result<()> {
        let Some(gateway) = &self.push_gateway else {
            tracing::debug!("no push gateway configured, registration skipped");
            return Ok(());
        };
        let me = self.active_me()?;
        let keys = inbox_keys(&me.device_secret);
        let mut allowed_senders = Vec::new();
        if token.is_some() {
            for contact in self.store.contacts()? {
                for device in self.store.devices_of(&contact.user_key)? {
                    let sender = PublicKey::from_slice(&device.mailbox.inbox_key)?;
                    allowed_senders.push(sender_hash(&keys.public_key(), &sender));
                }
            }
        }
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

    pub(super) fn mailbox_alert(
        &self,
        device: &iroh::EndpointId,
        envelope: &EnvelopeId,
        inbox: &[u8; 32],
    ) -> Result<Option<(Gateway, SignedEvent)>> {
        let Some(gateway) = &self.push_gateway else {
            return Ok(None);
        };
        let Some(conversation) = self.store.outbox_chat(device, envelope)? else {
            return Ok(None);
        };
        let me = self.active_me()?;
        if conversation
            .direct()
            .is_none_or(|user| user == me.user_key())
            || self.store.message_of_envelope(&conversation, envelope)? != Some(*envelope)
        {
            return Ok(None);
        }
        let recipient = PublicKey::from_slice(inbox)?;
        let delivery = delivery_hash(&recipient, envelope);
        let event = gateway.sign(
            &inbox_keys(&me.device_secret),
            Operation::Alert {
                recipient,
                delivery,
            },
        )?;
        Ok(Some((gateway.clone(), event)))
    }
}

/// Sends one gateway request; a failure is logged, never surfaced.
pub(super) async fn request(gateway: Gateway, event: SignedEvent, purpose: &'static str) {
    if let Err(error) = gateway.post(event).await {
        tracing::debug!(%error, "could not {purpose}");
    }
}
