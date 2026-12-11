//! Registers the current device and signals after a direct chat message is mailboxed.

use anyhow::{Context, Result};
use nostr::prelude::{Event as SignedEvent, PublicKey};

use super::Node;
use crate::{
    mailbox::inbox_keys,
    push::{Gateway, Operation, delivery_hash, sender_hash},
    wire::EnvelopeId,
};

impl Node {
    pub(super) async fn register_push(&mut self, token: Option<String>) -> Result<()> {
        let gateway = self
            .push_gateway
            .as_ref()
            .context("Push gateway is not configured")?;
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
        gateway.post(event).await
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
