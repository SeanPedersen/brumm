//! Invite handshake (SPEC.md §5.1), both directions. New contacts are synced to our other
//! devices.
//!
//! Invitee: seals its profile on a session from the invite's key and keeps that session as a
//! *pending hello* (persisted). The Hello goes direct; if the inviter is unreachable it goes to
//! the inviter's mailbox instead. The answer is either the direct `HelloAck` reply or, later, a
//! `Payload::HelloAck` envelope on the same session (handled in `inbound`).
//!
//! Inviter: checks the invite secret and the profile, adopts the session and answers: in the
//! reply for a direct Hello, through the outbox for one that came by mailbox.

use anyhow::{Context, Result, bail};
use iroh::EndpointId;
use vodozemac::olm::Session;

use super::{Node, Outcome};
use crate::{
    api::{Event, PendingContactView, Trust},
    clock::now_ms,
    crypto::{self, Sealed},
    identity::{Profile, UserKey},
    invite::{INVITE_KEEP_MS, INVITE_TTL_MS, Invite},
    wire::{self, Avatar, ContactRecord, Frame, InviteSecret, Payload, RejectReason, Reply},
};

/// Milliseconds per second, for letter post times.
const MS_PER_SEC: u64 = 1000;

impl Node {
    // ── invitee ─────────────────────────────────────────────────────────────

    pub(super) fn accept_invite(&mut self, link: &str) -> Result<()> {
        let invite = Invite::from_link(link)?;
        let me = self.active_me()?;
        if invite.user_key() == me.user_key() {
            bail!("that is your own invite");
        }
        let mut session = me
            .crypto
            .start_outbound(&invite.device_cert.olm_identity_key, &invite.session_key)?;
        let hello = crypto::seal(&mut session, &wire::encode(&me.profile))?;
        let pickle = me.crypto.pickle_session(&session);
        self.store.save_pending_hello(&invite, &pickle, now_ms())?;
        self.emit_pending_contacts();
        let frame = Frame::Hello {
            invite_secret: invite.secret,
            sealed: hello.clone(),
        };
        let transport = self.active_me()?.transport.clone();
        let outcomes = self.outcomes_tx.clone();
        n0_future::task::spawn(async move {
            let reply = transport.request(invite.device_addr.clone(), &frame).await;
            let _ = outcomes.send(Outcome::Hello {
                invite: Box::new(invite),
                hello,
                reply,
            });
        });
        Ok(())
    }

    /// The direct Hello's result. An unreachable inviter gets the Hello by mailbox.
    pub(super) fn finish_hello(
        &mut self,
        invite: Invite,
        hello: Sealed,
        reply: Result<Reply>,
    ) -> Result<()> {
        let device = invite.device_addr.id;
        let Some(pending) = self
            .store
            .pending_hello(&device)?
            .filter(|pending| pending.invite.secret == invite.secret)
        else {
            // Answered meanwhile, or replaced by a newer invite of that device.
            return Ok(());
        };
        let reply = match reply {
            Ok(reply) => reply,
            Err(err) => {
                tracing::info!(%device, ?err, "inviter unreachable, posting the hello by mailbox");
                return self.post_hello(invite, hello);
            }
        };
        let sealed = match reply {
            Reply::HelloAck { sealed } => sealed,
            Reply::Rejected(RejectReason::UnknownInvite) => {
                self.drop_pending_hello(&device)?;
                bail!("this invite has expired")
            }
            other => {
                self.drop_pending_hello(&device)?;
                bail!("inviter refused the connection: {other:?}")
            }
        };
        let mut session = self.me()?.crypto.unpickle_session(&pending.session)?;
        let profile: Profile = wire::decode(&crypto::open(&mut session, &sealed)?)?;
        self.complete_invite(&invite, session, &profile)
    }

    fn post_hello(&mut self, invite: Invite, hello: Sealed) -> Result<()> {
        let device = invite.device_addr.id;
        let me = self.active_me()?;
        let Some(mailbox) = me.mailbox.clone() else {
            self.drop_pending_hello(&device)?;
            bail!("could not reach the inviter, and no relay is reachable: try again later");
        };
        let from = me.device_id;
        let outcomes = self.outcomes_tx.clone();
        n0_future::task::spawn(async move {
            let result = mailbox
                .post_hello(&invite.mailbox, from, invite.secret, hello)
                .await;
            let _ = outcomes.send(Outcome::HelloPosted { device, result });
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
            bail!("could not reach the inviter: {err:#}");
        }
        self.store.mark_hello_posted(&device)?;
        self.emit_pending_contacts();
        Ok(())
    }

    /// The inviter answered with `profile` on `session`: it becomes a verified contact.
    pub(super) fn complete_invite(
        &mut self,
        invite: &Invite,
        session: Session,
        profile: &Profile,
    ) -> Result<()> {
        let device = invite.device_addr.id;
        self.drop_pending_hello(&device)?;
        let matches_invite = profile.user_key() == invite.user_key()
            && profile.is_valid_for(device)
            && profile
                .devices
                .entry(&device)
                .is_some_and(|entry| entry.cert == invite.device_cert);
        if !matches_invite {
            bail!("inviter answered with a different identity");
        }
        self.add_contact(profile)?;
        let Self { store, me, .. } = self;
        me.as_mut()
            .context("no identity")?
            .crypto
            .adopt(store, device, session)?;
        self.welcome(&profile.user_key())
    }

    pub(super) fn cancel_pending_contact(&mut self, inviter: &UserKey) -> Result<()> {
        for pending in self.store.pending_hellos(0)? {
            if pending.invite.user_key() == *inviter {
                self.store
                    .delete_pending_hello(&pending.invite.device_addr.id)?;
            }
        }
        self.emit_pending_contacts();
        Ok(())
    }

    fn drop_pending_hello(&mut self, device: &EndpointId) -> Result<()> {
        self.store.delete_pending_hello(device)?;
        self.emit_pending_contacts();
        Ok(())
    }

    pub(super) fn emit_pending_contacts(&self) {
        let cutoff = now_ms().saturating_sub(INVITE_KEEP_MS);
        let pending = self.store.pending_hellos(cutoff).unwrap_or_else(|err| {
            tracing::warn!(?err, "reading pending invites failed");
            Vec::new()
        });
        let views = pending
            .into_iter()
            .map(|pending| PendingContactView {
                user_key: pending.invite.user_key(),
                display_name: pending.invite.display_name,
                since_ms: pending.created_at_ms,
                posted: pending.posted,
            })
            .collect();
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
    fn welcome(&mut self, contact: &UserKey) -> Result<()> {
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
        self.enqueue_to_own_devices(Payload::ContactSync(ContactRecord {
            profile: profile.clone(),
            added_at_ms,
        }))
    }
}
