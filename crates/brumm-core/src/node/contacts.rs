//! Invite handshake (SPEC.md §5.1), both directions. New contacts are synced to our other
//! devices.
//!
//! Invitee: seals its profile on a session from the invite's key and keeps that session as a
//! *pending hello* (persisted). The Hello goes direct; if the inviter is unreachable it goes to
//! the inviter's mailbox instead. The answer is either the direct `HelloAck` reply or, later, a
//! `Payload::HelloAck` envelope on the same session (handled in `inbound`). A contact request
//! with a card (`introductions`) is the same kind of Hello, sent to each device of the user.
//!
//! Inviter: checks the invite secret and the profile, adopts the session and answers: in the
//! reply for a direct Hello, through the outbox for one that came by mailbox.

use anyhow::{Context, Result, bail};
use iroh::{EndpointAddr, EndpointId};
use vodozemac::olm::Session;

use super::{Node, Outcome};
use crate::{
    api::{Event, PendingContactView, Trust},
    clock::now_ms,
    crypto::{self, OneTimeKey, Sealed},
    identity::{Profile, UserKey},
    invite::{INVITE_KEEP_MS, INVITE_TTL_MS, Invite},
    mailbox::MailboxAddress,
    store::HelloTarget,
    wire::{self, Avatar, ContactRecord, Frame, InviteSecret, Payload, RejectReason, Reply},
};

/// Milliseconds per second, for letter post times.
const MS_PER_SEC: u64 = 1000;

/// Where a Hello goes and what it is.
pub(super) struct HelloRoute {
    pub addr: EndpointAddr,
    pub mailbox: MailboxAddress,
    pub kind: HelloKind,
}

pub(super) enum HelloKind {
    /// Accepts the invite with this secret.
    Invite(InviteSecret),
    /// A contact request with a card.
    Introduction,
}

impl Node {
    // ── invitee (and requester) ─────────────────────────────────────────────

    pub(super) fn accept_invite(&mut self, link: &str) -> Result<()> {
        let invite = Invite::from_link(link)?;
        let me = self.active_me()?;
        if invite.user_key() == me.user_key() {
            bail!("that is your own invite");
        }
        let plaintext = wire::encode(&me.profile);
        let target = HelloTarget {
            display_name: invite.display_name,
            device_cert: invite.device_cert,
            inbox_key: invite.mailbox.inbox_key,
            introduced: false,
        };
        let route = HelloRoute {
            addr: invite.device_addr,
            mailbox: invite.mailbox,
            kind: HelloKind::Invite(invite.secret),
        };
        self.send_hello(target, route, &invite.session_key, &plaintext)
    }

    /// Seals `plaintext` on a new session from the target device's `key`, keeps the session as
    /// pending and sends the Hello directly (the mailbox follows if that fails).
    pub(super) fn send_hello(
        &mut self,
        target: HelloTarget,
        route: HelloRoute,
        key: &OneTimeKey,
        plaintext: &[u8],
    ) -> Result<()> {
        let me = self.active_me()?;
        let mut session = me
            .crypto
            .start_outbound(&target.device_cert.olm_identity_key, key)?;
        let hello = crypto::seal(&mut session, plaintext)?;
        let pickle = me.crypto.pickle_session(&session);
        let transport = me.transport.clone();
        self.store.save_pending_hello(&target, &pickle, now_ms())?;
        self.emit_pending_contacts();
        self.push_senders_changed();
        let frame = match route.kind {
            HelloKind::Invite(invite_secret) => Frame::Hello {
                invite_secret,
                sealed: hello.clone(),
            },
            HelloKind::Introduction => Frame::Introduce {
                sealed: hello.clone(),
            },
        };
        let outcomes = self.outcomes_tx.clone();
        n0_future::task::spawn(async move {
            let reply = transport.request(route.addr.clone(), &frame).await;
            let _ = outcomes.send(Outcome::Hello {
                route: Box::new(route),
                hello,
                reply,
            });
        });
        Ok(())
    }

    /// The direct Hello's result. An unreachable device gets the Hello by mailbox.
    pub(super) fn finish_hello(
        &mut self,
        route: HelloRoute,
        hello: Sealed,
        reply: Result<Reply>,
    ) -> Result<()> {
        let device = route.addr.id;
        let Some(pending) = self.store.pending_hello(&device)? else {
            // Answered meanwhile, or given up.
            return Ok(());
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                tracing::info!(%device, ?err, "device unreachable, posting the hello by mailbox");
                return self.post_hello(route, hello);
            }
        };
        let name = &pending.target.display_name;
        let sealed = match reply {
            Reply::HelloAck { sealed } => sealed,
            Reply::RequestReceived => return self.hello_handed_over(&device),
            Reply::Rejected(RejectReason::UnknownInvite) => {
                self.drop_pending_hello(&device)?;
                bail!("this invite has expired")
            }
            other => {
                self.drop_pending_hello(&device)?;
                bail!("{name} refused the connection: {other:?}")
            }
        };
        let mut session = self.me()?.crypto.unpickle_session(&pending.session)?;
        let profile: Profile = wire::decode(&crypto::open(&mut session, &sealed)?)?;
        self.complete_hello(&pending.target, session, &profile)
    }

    fn post_hello(&mut self, route: HelloRoute, hello: Sealed) -> Result<()> {
        let device = route.addr.id;
        let me = self.active_me()?;
        let Some(mailbox) = me.mailbox.clone() else {
            self.drop_pending_hello(&device)?;
            bail!("could not reach them, and no relay is reachable: try again later");
        };
        let from = me.device_id;
        // Only an invite allows its holder to alert the inviter (see `push::invite_sender_keys`).
        #[cfg(not(target_family = "wasm"))]
        let alert = match &route.kind {
            HelloKind::Invite(secret) => self
                .hello_alert(&route.mailbox.inbox_key, secret, &hello)
                .inspect_err(|error| tracing::debug!(%error, "could not prepare push alert"))
                .ok()
                .flatten(),
            HelloKind::Introduction => None,
        };
        let outcomes = self.outcomes_tx.clone();
        n0_future::task::spawn(async move {
            let result = match route.kind {
                HelloKind::Invite(secret) => {
                    mailbox
                        .post_hello(&route.mailbox, from, secret, hello)
                        .await
                }
                HelloKind::Introduction => mailbox.post_intro(&route.mailbox, from, hello).await,
            };
            #[cfg(not(target_family = "wasm"))]
            let alert = alert.filter(|_| result.is_ok());
            let _ = outcomes.send(Outcome::HelloPosted { device, result });
            #[cfg(not(target_family = "wasm"))]
            if let Some((gateway, event)) = alert {
                super::push::request(gateway, event, "request a push alert").await;
            }
        });
        Ok(())
    }

    pub(super) fn finish_hello_post(
        &mut self,
        device: EndpointId,
        result: Result<()>,
    ) -> Result<()> {
        if let Err(err) = result {
            self.drop_pending_hello(&device)?;
            bail!("could not reach them: {err:#}");
        }
        self.hello_handed_over(&device)
    }

    fn hello_handed_over(&mut self, device: &EndpointId) -> Result<()> {
        self.store.mark_hello_posted(device)?;
        self.emit_pending_contacts();
        Ok(())
    }

    /// The target answered with `profile` on `session`: it becomes a verified contact.
    pub(super) fn complete_hello(
        &mut self,
        target: &HelloTarget,
        session: Session,
        profile: &Profile,
    ) -> Result<()> {
        let device = target.device_id();
        self.store.delete_pending_hellos_to(&target.user_key())?;
        self.emit_pending_contacts();
        let matches_target = profile.user_key() == target.user_key()
            && profile.is_valid_for(device)
            && profile
                .devices
                .entry(&device)
                .is_some_and(|entry| entry.cert == target.device_cert);
        if !matches_target {
            bail!("{} answered with a different identity", target.display_name);
        }
        self.add_contact(profile)?;
        let Self { store, me, .. } = self;
        me.as_mut()
            .context("no identity")?
            .crypto
            .adopt(store, device, session)?;
        self.welcome(&profile.user_key())
    }

    pub(super) fn cancel_pending_contact(&mut self, user: &UserKey) -> Result<()> {
        self.store.delete_pending_hellos_to(user)?;
        self.emit_pending_contacts();
        Ok(())
    }

    fn drop_pending_hello(&mut self, device: &EndpointId) -> Result<()> {
        self.store.delete_pending_hello(device)?;
        self.emit_pending_contacts();
        Ok(())
    }

    /// One row per user (a request goes to each of its devices).
    pub(super) fn emit_pending_contacts(&self) {
        let cutoff = now_ms().saturating_sub(INVITE_KEEP_MS);
        let pending = self.store.pending_hellos(cutoff).unwrap_or_else(|err| {
            tracing::warn!(?err, "reading pending invites failed");
            Vec::new()
        });
        let mut views: Vec<PendingContactView> = Vec::new();
        for pending in pending {
            let user_key = pending.target.user_key();
            if let Some(view) = views.iter_mut().find(|view| view.user_key == user_key) {
                view.posted |= pending.posted;
                continue;
            }
            views.push(PendingContactView {
                user_key,
                display_name: pending.target.display_name,
                since_ms: pending.created_at_ms,
                posted: pending.posted,
                request: pending.target.introduced,
            });
        }
        self.events.emit(Event::PendingContacts(views));
    }

    // ── inviter ─────────────────────────────────────────────────────────────

    /// A Hello over a connection (authenticated as `from`); the answer is the reply.
    pub(super) fn accept_hello(
        &mut self,
        from: EndpointId,
        invite_secret: InviteSecret,
        sealed: &Sealed,
    ) -> Result<Reply> {
        let (profile, mut session) =
            match self.admit_hello(from, &invite_secret, sealed, now_ms())? {
                Ok(admitted) => admitted,
                Err(reason) => return Ok(Reply::Rejected(reason)),
            };
        let Self { store, me, .. } = self;
        let me = me.as_mut().context("no identity")?;
        let ack = crypto::seal(&mut session, &wire::encode(&me.profile))?;
        me.crypto.adopt(store, from, session)?;
        self.add_contact(&profile)?;
        self.welcome(&profile.user_key())?;
        Ok(Reply::HelloAck { sealed: ack })
    }

    /// A Hello from our mailbox. `from` is only claimed by the letter: the Olm session proves
    /// the sender's identity key, and the profile's signed cert binds it to `from`.
    pub(super) fn receive_hello_letter(
        &mut self,
        from: EndpointId,
        invite_secret: InviteSecret,
        sealed: &Sealed,
        posted_at_secs: u64,
    ) -> Result<()> {
        if self.store.device_owner(&from)?.is_some() {
            // A relay delivered it again, or the direct Hello got through after all.
            return Ok(());
        }
        let sent_at_ms = now_ms().min(posted_at_secs.saturating_mul(MS_PER_SEC));
        let (profile, session) = match self.admit_hello(from, &invite_secret, sealed, sent_at_ms)? {
            Ok(admitted) => admitted,
            Err(reason) => {
                tracing::info!(%from, ?reason, "hello letter refused");
                return Ok(());
            }
        };
        let entry = profile
            .devices
            .entry(&from)
            .cloned()
            .context("checked by admit_hello")?;
        let Self { store, me, .. } = self;
        let me = me.as_mut().context("no identity")?;
        let own_profile = me.profile.clone();
        me.crypto.adopt(store, from, session)?;
        self.add_contact(&profile)?;
        // First on the session, so the invitee can open it before anything else.
        self.enqueue_to_device(&entry, Payload::HelloAck(own_profile))?;
        self.welcome(&profile.user_key())
    }

    /// Checks a Hello sent at `sent_at_ms` and opens its session: the profile and the session,
    /// or why it is refused.
    fn admit_hello(
        &mut self,
        from: EndpointId,
        invite_secret: &InviteSecret,
        sealed: &Sealed,
        sent_at_ms: u64,
    ) -> Result<Result<(Profile, Session), RejectReason>> {
        self.active_me()?;
        if sealed.pre_key_sender().is_none() {
            return Ok(Err(RejectReason::InvalidProfile));
        }
        let valid = self
            .store
            .invite_created_at(invite_secret)?
            .is_some_and(|created| sent_at_ms.saturating_sub(created) <= INVITE_TTL_MS);
        if !valid {
            return Ok(Err(RejectReason::UnknownInvite));
        }
        let Self { store, me, .. } = self;
        let me = me.as_mut().expect("checked by active_me");
        let (session, plaintext, sender_identity) = me.crypto.accept_inbound(store, sealed)?;
        let profile: Profile = wire::decode(&plaintext)?;
        let certified = profile
            .devices
            .entry(&from)
            .is_some_and(|entry| entry.cert.olm_identity_key == sender_identity);
        if !profile.is_valid_for(from) || !certified || profile.user_key() == me.user_key() {
            return Ok(Err(RejectReason::InvalidProfile));
        }
        Ok(Ok((profile, session)))
    }

    // ── both ────────────────────────────────────────────────────────────────

    /// What a new contact gets from us right away: our photo and our retention wish.
    pub(super) fn welcome(&mut self, contact: &UserKey) -> Result<()> {
        self.send_own_avatar_to(contact)?;
        self.announce_retention_to(contact)?;
        self.flush_outbox()
    }

    /// A new contact has no photo of ours yet.
    fn send_own_avatar_to(&mut self, contact: &UserKey) -> Result<()> {
        let me = self.me()?.user_key();
        let Some((_, image)) = self
            .store
            .avatars()?
            .into_iter()
            .find(|(user, _)| *user == me)
        else {
            return Ok(());
        };
        self.enqueue_to_user(
            contact,
            rand::random(),
            Payload::Avatar(Avatar { subject: me, image }),
            None,
        )
    }

    /// Stores a verified contact, tells the UI and syncs it to our other devices.
    pub(super) fn add_contact(&mut self, profile: &Profile) -> Result<()> {
        let added_at_ms = now_ms();
        let (contact, removed) =
            self.store
                .upsert_contact(profile, Trust::Verified, added_at_ms)?;
        self.forget_devices(&removed)?;
        self.events.emit(Event::ContactAdded(contact));
        self.settle_contact_request(&profile.user_key())?;
        self.push_senders_changed();
        self.enqueue_to_own_devices(Payload::ContactSync(ContactRecord {
            profile: profile.clone(),
            added_at_ms,
        }))
    }
}
