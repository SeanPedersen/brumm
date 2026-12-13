//! Contact cards and introduction requests (SPEC.md §5.2), in the node.
//!
//! - Alice shares Bob with Carol: a `Body::ContactCard` in their chat, signed by Alice.
//! - Carol taps "Add": a `Frame::Introduce` Hello to each of Bob's devices (direct, else by
//!   mailbox), kept as pending like an accepted invite (`contacts`).
//! - Bob's device checks it ([`ContactRequest::is_acceptable`]) and stores it for the user;
//!   anything else is dropped without a trace. Accept answers with `Payload::HelloAck` on the
//!   request's session, which Carol opens like an inviter's answer.

use anyhow::{Context, Result, bail};
use iroh::{EndpointAddr, EndpointId};

use super::{
    Node,
    contacts::{HelloKind, HelloRoute},
};
use crate::{
    api::{ContactRequestView, ConversationId, Event},
    clock::now_ms,
    crypto::Sealed,
    identity::{UserKey, fingerprint},
    intro::{ContactCard, ContactRequest, Intro},
    store::{ContactRequestRow, HelloTarget},
    wire::{self, Body, MessageId, Payload},
};

impl Node {
    // ── introducer ──────────────────────────────────────────────────────────

    /// Shares our contact `contact` in the 1:1 chat `conversation`.
    pub(super) fn share_contact(
        &mut self,
        conversation: ConversationId,
        contact: UserKey,
    ) -> Result<()> {
        let me = self.active_me()?;
        let ConversationId::Direct(peer) = conversation else {
            bail!("a contact is shared with one person, not a group");
        };
        if peer == me.user_key() || peer == contact {
            bail!("share a contact with someone else");
        }
        let profile = self
            .store
            .contact_profile(&contact)?
            .context("that is not one of your contacts")?;
        let intro = Intro::sign(&me.user, peer, contact, now_ms());
        let card = ContactCard { profile, intro };
        self.send_any(conversation, Body::ContactCard(Box::new(card)), None)
    }

    // ── introducee ──────────────────────────────────────────────────────────

    /// Sends the request a card in a 1:1 chat allows to every device of its subject.
    pub(super) fn request_contact(
        &mut self,
        conversation: ConversationId,
        id: MessageId,
    ) -> Result<()> {
        let me = self.active_me()?;
        let my_key = me.user_key();
        let ConversationId::Direct(sender) = conversation else {
            bail!("contact cards come in 1:1 chats");
        };
        let Some(Body::ContactCard(card)) = self.store.message_body(&conversation, &id)? else {
            bail!("that message is no contact card");
        };
        if !card.is_valid_from(&sender, &my_key, now_ms()) {
            bail!("this contact card is not for you, or has expired");
        }
        let subject = card.profile.user_key();
        if self.store.contact(&subject)?.is_some() {
            bail!(
                "{} is already one of your contacts",
                card.profile.display_name
            );
        }
        let request = wire::encode(&ContactRequest {
            profile: me.profile.clone(),
            intro: card.intro.clone(),
        });
        for entry in &card.profile.devices.entries {
            let target = HelloTarget {
                display_name: card.profile.display_name.clone(),
                device_cert: entry.cert.clone(),
                inbox_key: entry.mailbox.inbox_key,
                introduced: true,
            };
            let route = HelloRoute {
                addr: EndpointAddr::from(entry.device_id()),
                mailbox: entry.mailbox.clone(),
                kind: HelloKind::Introduction,
            };
            self.send_hello(target, route, &entry.fallback_key, &request)?;
        }
        Ok(())
    }

    // ── subject ─────────────────────────────────────────────────────────────

    /// A request from device `from` (direct or by mailbox): kept for the user if it checks out,
    /// else dropped. The sender learns nothing either way.
    pub(super) fn receive_request(&mut self, from: EndpointId, sealed: &Sealed) -> Result<()> {
        let me = self.active_me()?;
        let my_key = me.user_key();
        if sealed.pre_key_sender().is_none() || self.store.device_owner(&from)?.is_some() {
            return Ok(());
        }
        let Self { store, me, .. } = self;
        let crypto = &mut me.as_mut().context("no identity")?.crypto;
        let (session, plaintext, sender_identity) = crypto.accept_inbound(store, sealed)?;
        let Ok(request) = wire::decode::<ContactRequest>(&plaintext) else {
            return Ok(());
        };
        let certified = request
            .profile
            .devices
            .entry(&from)
            .is_some_and(|entry| entry.cert.olm_identity_key == sender_identity);
        let introducer_known = self.store.contact(&request.intro.introducer)?.is_some();
        let acceptable = request.profile.is_valid_for(from)
            && certified
            && request.is_acceptable(&my_key, introducer_known, now_ms());
        if !acceptable {
            tracing::info!(%from, "contact request dropped");
            return Ok(());
        }
        let pickle = self.me()?.crypto.pickle_session(&session);
        self.store.save_contact_request(&ContactRequestRow {
            profile: request.profile,
            device_id: from,
            introducer: request.intro.introducer,
            session: pickle,
            received_at_ms: now_ms(),
        })?;
        self.emit_contact_requests();
        Ok(())
    }

    pub(super) fn accept_contact_request(&mut self, user: &UserKey) -> Result<()> {
        let request = self
            .store
            .contact_request(user)?
            .context("that request is gone")?;
        let entry = request
            .profile
            .devices
            .entry(&request.device_id)
            .cloned()
            .context("checked when received")?;
        let Self { store, me, .. } = self;
        let me = me.as_mut().context("no identity")?;
        let session = me.crypto.unpickle_session(&request.session)?;
        let own_profile = me.profile.clone();
        me.crypto.adopt(store, request.device_id, session)?;
        self.add_contact(&request.profile)?;
        // First on the session, so the requester can open it before anything else.
        self.enqueue_to_device(&entry, Payload::HelloAck(own_profile))?;
        self.welcome(user)
    }

    pub(super) fn decline_contact_request(&mut self, user: &UserKey) -> Result<()> {
        self.store.delete_contact_request(user)?;
        self.emit_contact_requests();
        Ok(())
    }

    /// A request from someone who became a contact (here or on another device) is settled.
    pub(super) fn settle_contact_request(&mut self, user: &UserKey) -> Result<()> {
        if self.store.delete_contact_request(user)? {
            self.emit_contact_requests();
        }
        Ok(())
    }

    pub(super) fn emit_contact_requests(&self) {
        let requests = self.store.contact_requests().unwrap_or_else(|err| {
            tracing::warn!(?err, "reading contact requests failed");
            Vec::new()
        });
        let views = requests
            .into_iter()
            .map(|request| {
                let user_key = request.profile.user_key();
                let introducer_name = self
                    .store
                    .contact(&request.introducer)
                    .ok()
                    .flatten()
                    .map(|contact| contact.display_name)
                    .unwrap_or_default();
                ContactRequestView {
                    user_key,
                    display_name: request.profile.display_name,
                    fingerprint: fingerprint(&user_key),
                    introducer_name,
                    received_at_ms: request.received_at_ms,
                }
            })
            .collect();
        self.events.emit(Event::ContactRequests(views));
    }
}
