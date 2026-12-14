//! Posting outbox envelopes to their devices' Nostr mailboxes (the offline path, see
//! `delivery.rs` for when). Posts go in request order, at most [`MAX_POSTS_IN_FLIGHT`] at once:
//! a device offline during a history sync can have hundreds of envelopes queued, each up to
//! [`crate::mailbox::MAX_MAILBOX_BYTES`], and starting them all would hold every one in memory.
//! After a failed post (relays unreachable, or refusing for their rate past the mailbox's own
//! pacing) no post starts before a backoff; the failed one goes first when they resume. The
//! retry tick resumes them, and every finished post starts the next.

use std::collections::{HashSet, VecDeque};

use anyhow::Result;
use iroh::EndpointId;

use super::{Node, Outcome};
use crate::{
    api::{DeliveryStatus, Event},
    backoff::Retry,
    clock::now_ms,
    wire::EnvelopeId,
};

/// Posts running at once.
const MAX_POSTS_IN_FLIGHT: usize = 4;
/// Posts running at once during the shutdown drain: it has seconds, not minutes, and the
/// memory is released right after.
const MAX_POSTS_IN_FLIGHT_DRAINING: usize = 16;

type Key = (EndpointId, EnvelopeId);

#[derive(Default)]
pub(super) struct Posting {
    /// Waiting for a slot (or for the backoff), in request order.
    queue: VecDeque<Key>,
    /// Being posted now.
    pub(super) in_flight: HashSet<Key>,
    /// After failed posts: none starts before it is due.
    retry: Option<Retry>,
    /// Shutting down: more posts at once (see [`MAX_POSTS_IN_FLIGHT_DRAINING`]).
    pub(super) draining: bool,
}

impl Posting {
    /// Whether a post is running or will start without waiting for a backoff (a quit or a
    /// log-out waits for these, not for a backoff).
    pub(super) fn is_busy(&self, now_ms: u64) -> bool {
        !self.in_flight.is_empty() || (!self.queue.is_empty() && self.is_due(now_ms))
    }

    fn is_due(&self, now_ms: u64) -> bool {
        self.retry.is_none_or(|retry| retry.is_due(now_ms))
    }

    fn has_free_slot(&self) -> bool {
        let slots = if self.draining {
            MAX_POSTS_IN_FLIGHT_DRAINING
        } else {
            MAX_POSTS_IN_FLIGHT
        };
        self.in_flight.len() < slots
    }
}

impl Node {
    /// Posts a queued envelope once to the device's mailbox (no-op without mailbox, if it is
    /// already posted, or already on its way).
    pub(super) fn post_to_mailbox(
        &mut self,
        device: EndpointId,
        envelope_id: EnvelopeId,
    ) -> Result<()> {
        if self.me.as_ref().is_none_or(|me| me.mailbox.is_none()) {
            return Ok(());
        }
        let key = (device, envelope_id);
        if self.posting.in_flight.contains(&key) || self.posting.queue.contains(&key) {
            return Ok(());
        }
        self.posting.queue.push_back(key);
        self.pump_posts()
    }

    /// Starts queued posts while there is a free slot and no backoff to wait for.
    pub(super) fn pump_posts(&mut self) -> Result<()> {
        while self.posting.has_free_slot()
            && self.posting.is_due(now_ms())
            && let Some((device, envelope_id)) = self.posting.queue.pop_front()
        {
            self.start_post(device, envelope_id)?;
        }
        Ok(())
    }

    /// Starts the post of a queued envelope (no-op if it is gone or posted meanwhile).
    fn start_post(&mut self, device: EndpointId, envelope_id: EnvelopeId) -> Result<()> {
        let Some(me) = self.me.as_ref() else {
            return Ok(());
        };
        let Some(mailbox) = me.mailbox.clone() else {
            return Ok(());
        };
        let Some(item) = self
            .store
            .outbox_item(&device, &envelope_id)?
            .filter(|item| !item.mailboxed)
        else {
            return Ok(());
        };
        let Some(entry) = self.store.device_entry(&device)? else {
            return Ok(());
        };
        #[cfg(not(target_family = "wasm"))]
        let alert = super::delivery::wakes_by_push(&entry)
            .then(|| {
                self.mailbox_alert(&device, &envelope_id, &entry.mailbox.inbox_key)
                    .inspect_err(|error| tracing::debug!(%error, "could not prepare push alert"))
                    .ok()
                    .flatten()
            })
            .flatten();
        if !self.posting.in_flight.insert((device, envelope_id)) {
            return Ok(());
        }
        let from = me.device_id;
        let outcomes = self.outcomes_tx.clone();
        n0_future::task::spawn(async move {
            let result = mailbox.post(&entry.mailbox, from, item.sealed).await;
            #[cfg(not(target_family = "wasm"))]
            let alert = alert.filter(|_| result.is_ok());
            let _ = outcomes.send(Outcome::Mailboxed {
                device,
                envelope_id,
                result,
            });
            // After the outcome, so a slow gateway holds neither a post slot nor the status.
            #[cfg(not(target_family = "wasm"))]
            if let Some((gateway, event)) = alert {
                super::push::request(gateway, event, "request a push alert").await;
            }
        });
        Ok(())
    }

    /// [`crate::api::Command::Background`]: posts every envelope not on the relays yet, and the
    /// pending group units, now: a suspended app would leave them in its outbox (also the
    /// copies for our other devices) until it is opened again.
    pub(super) fn post_undelivered_now(&mut self) -> Result<()> {
        if self.me.as_ref().is_none_or(|me| me.mailbox.is_none()) {
            return Ok(());
        }
        self.posting.retry = None;
        for (device, envelope_id) in self.store.outbox_keys()? {
            self.post_to_mailbox(device, envelope_id)?;
        }
        self.drain_groups()
    }

    /// A mailbox relay came (back) up: posts that failed while none was reachable go now
    /// instead of after their backoff.
    pub(super) fn relays_up(&mut self) -> Result<()> {
        self.posting.retry = None;
        self.pump_posts()
    }

    pub(super) fn finish_mailboxing(
        &mut self,
        device: EndpointId,
        envelope_id: EnvelopeId,
        result: Result<()>,
    ) -> Result<()> {
        let key = (device, envelope_id);
        self.posting.in_flight.remove(&key);
        if let Err(err) = result {
            let retry = self
                .retry_backoff
                .after_failure(self.posting.retry, now_ms());
            tracing::info!(%device, ?err, failures = retry.failures, "mailbox post failed, will retry");
            self.posting.retry = Some(retry);
            if !self.posting.queue.contains(&key) {
                self.posting.queue.push_front(key);
            }
            return Ok(());
        }
        self.posting.retry = None;
        self.pump_posts()?;
        let Some(item) = self.store.outbox_item(&device, &envelope_id)? else {
            return Ok(());
        };
        if item.is_receipt {
            self.store.dequeue(&device, &envelope_id)?;
            return Ok(());
        }
        self.store.mark_mailboxed(&device, &envelope_id)?;
        let Some(conversation) = self.store.outbox_chat(&device, &envelope_id)? else {
            return Ok(());
        };
        let Some(message) = self
            .store
            .message_of_envelope(&conversation, &envelope_id)?
        else {
            return Ok(());
        };
        if self.store.message_status(&conversation, &message)? == Some(DeliveryStatus::Pending) {
            self.store
                .set_status(&conversation, &message, DeliveryStatus::Sent)?;
            self.events.emit(Event::MessageStatusChanged {
                conversation,
                id: message,
                status: DeliveryStatus::Sent,
            });
        }
        Ok(())
    }
}
