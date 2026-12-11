//! Own-device consistency check, the node part: when to run it and applying its results.
//! The comparison itself is pure and lives in [`crate::reconcile`].
//!
//! A round with another own device starts when it is reachable (it answered or sent us
//! something directly, also when that frame itself was not accepted), at startup, and every `reconcile_interval` while it was seen recently.
//! It never starts while envelopes for that device are still queued (they are the expected
//! difference), except ones the device keeps refusing (stalled, see `delivery.rs`): those are
//! not on their way, and a round that waited for them would never run. Our own repair
//! envelopes always hold it back, so a repair the device refuses is not queued again each
//! round. At most once per interval per device; a round whose digest did not reach
//! the device does not count, so the next contact starts one at once. The digest and the answer
//! go out directly, without the outbox, so an offline device does not pile them up; the missing
//! messages and deletions themselves go through the outbox like any other envelope.
//!
//! A round only sends what the *asking* device has and the other lacks. The other direction is
//! the answering device's own round, which the digest's arrival starts (it is a sign of life).
//! So a digest is always answered, also while the answering side has envelopes queued for the
//! asker: ignoring it would leave the asker rate-limited and the answerer's gaps unrepaired.
//!
//! Deletions win: a message one device deleted is never re-inserted on it (tombstone in the
//! store). Offered such a message, the device tells the sender to delete it as well.

use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use anyhow::Result;
use iroh::EndpointId;
use n0_future::time::Instant;

use super::Node;
use crate::{
    clock::now_ms,
    identity::{DeviceEntry, UserKey},
    reconcile,
    store::IndexedMessage,
    wire::{EnvelopeId, HistoryItem, MessageId, Payload, SyncDigest, SyncHave, chunk_history},
};

/// A device seen this recently keeps getting periodic rounds. Bounds the ratchet steps spent
/// on digests to a device that went offline without us noticing.
const PRESENCE_ROUNDS: u32 = 6;
/// An answer later than this belongs to a digest we forgot and is ignored. Far longer than a
/// request may take, so a slow link never starves the rounds; a newer digest to the same device
/// does not invalidate an older one.
const ANSWER_WINDOW_MS: u64 = 10 * 60 * 1000;

#[derive(Default)]
pub(super) struct ReconcileState {
    /// Own devices a round was started with since startup.
    tried: HashSet<EndpointId>,
    /// Last round started per own device that may have reached it (rate limit).
    last_round: HashMap<EndpointId, Instant>,
    /// Last direct sign of life per own device.
    last_seen: HashMap<EndpointId, Instant>,
    /// Our digests still awaiting an answer, by device and `reference_ms`: the
    /// [`Store::arrival_mark`] when each was taken. Kept for [`ANSWER_WINDOW_MS`].
    ///
    /// [`Store::arrival_mark`]: crate::store::Store::arrival_mark
    asked: HashMap<(EndpointId, u64), u64>,
    /// Envelopes our rounds queued (missing messages, edits, deletes) that may still be queued.
    repairs: HashSet<(EndpointId, EnvelopeId)>,
}

impl Node {
    /// Our other device answered or sent us something directly (any reply: it is online).
    pub(super) fn own_device_reachable(&mut self, device: EndpointId) -> Result<()> {
        let Some(entry) = self.own_other_device(&device) else {
            return Ok(());
        };
        self.reconcile.last_seen.insert(device, Instant::now());
        self.own_device_seen(&device, now_ms())?;
        self.start_round(&entry)
    }

    /// A frame to it failed: also a round started just now did not happen.
    pub(super) fn own_device_unreachable(&mut self, device: &EndpointId) {
        self.reconcile.last_seen.remove(device);
        self.reconcile.last_round.remove(device);
    }

    /// Periodic tick: devices never tried since startup, and those seen recently.
    pub(super) fn reconcile_tick(&mut self) -> Result<()> {
        let presence = self.reconcile_interval * PRESENCE_ROUNDS;
        for entry in self.own_other_devices() {
            let device = entry.device_id();
            let untried = !self.reconcile.tried.contains(&device);
            let recent = self
                .reconcile
                .last_seen
                .get(&device)
                .is_some_and(|seen| seen.elapsed() < presence);
            if untried || recent {
                self.start_round(&entry)?;
            }
        }
        Ok(())
    }

    /// What both sides compare at `reference_ms` (see [`reconcile::window`]), only messages
    /// stored up to `arrived_through` if given.
    fn message_window(
        &self,
        reference_ms: u64,
        arrived_through: Option<u64>,
    ) -> Result<Vec<IndexedMessage>> {
        Ok(reconcile::window(
            self.store.message_index(arrived_through)?,
            &self.retentions()?,
            reference_ms,
        ))
    }

    fn start_round(&mut self, entry: &DeviceEntry) -> Result<()> {
        let device = entry.device_id();
        let rate_limited = self
            .reconcile
            .last_round
            .get(&device)
            .is_some_and(|last| last.elapsed() < self.reconcile_interval);
        if rate_limited || self.queue_holds_rounds(device)? {
            return Ok(());
        }
        self.reconcile.tried.insert(device);
        self.reconcile.last_round.insert(device, Instant::now());
        let reference_ms = now_ms();
        let arrived_through = self.store.arrival_mark()?;
        let oldest_kept = reference_ms.saturating_sub(ANSWER_WINDOW_MS);
        self.reconcile
            .asked
            .retain(|(_, asked_ms), _| *asked_ms >= oldest_kept);
        self.reconcile
            .asked
            .insert((device, reference_ms), arrived_through);
        let index = self.message_window(reference_ms, Some(arrived_through))?;
        self.send_direct(
            entry,
            Payload::SyncDigest(reconcile::digest(reference_ms, &index)),
        )
    }

    /// Envelopes queued for `device` that a round would only duplicate: all of them, except
    /// the ones it keeps refusing; our own repairs always count (see the module doc).
    fn queue_holds_rounds(&mut self, device: EndpointId) -> Result<bool> {
        let queued = self.store.outbox_ids_for(&device)?;
        self.reconcile
            .repairs
            .retain(|(of, id)| *of != device || queued.contains(id));
        Ok(queued.iter().any(|id| {
            !self.is_stalled(device, *id) || self.reconcile.repairs.contains(&(device, *id))
        }))
    }

    /// Queues one envelope of a repair (see `repairs`).
    fn enqueue_repair(&mut self, entry: &DeviceEntry, payload: Payload) -> Result<()> {
        let id = self.enqueue_to_device(entry, payload)?;
        self.reconcile.repairs.insert((entry.device_id(), id));
        Ok(())
    }

    /// Step 2, also while we have envelopes queued for the asking device: they show up there as
    /// ids only we hold, which it leaves to our own round.
    pub(super) fn receive_sync_digest(
        &mut self,
        from: EndpointId,
        digest: SyncDigest,
    ) -> Result<bool> {
        let Some(entry) = self.own_other_device(&from) else {
            return Ok(false);
        };
        let index = self.message_window(digest.reference_ms, None)?;
        if let Some(have) = reconcile::answer(&digest, &index) {
            self.send_direct(&entry, Payload::SyncHave(have))?;
        }
        Ok(true)
    }

    /// Step 3: send what it lacks; ask it to delete what we deleted. Compared with the messages
    /// our digest covered: one stored since is on its way there already (an envelope queued
    /// after the digest), and sending it again would race that envelope. An answer to a digest
    /// we no longer know (see [`ANSWER_WINDOW_MS`], or from before a restart) is ignored.
    pub(super) fn receive_sync_have(&mut self, from: EndpointId, have: SyncHave) -> Result<bool> {
        let Some(entry) = self.own_other_device(&from) else {
            return Ok(false);
        };
        let Some(arrived_through) = self.reconcile.asked.remove(&(from, have.reference_ms)) else {
            return Ok(true);
        };
        let index = self.message_window(have.reference_ms, Some(arrived_through))?;
        let repair = reconcile::repair(&have, &index);
        let mut items = Vec::new();
        for (conversation, ids) in &repair.send {
            if let Some(contact) = conversation.direct() {
                items.extend(self.store.history_items(&contact, ids)?);
            }
        }
        for chunk in chunk_history(items) {
            self.enqueue_repair(&entry, Payload::SyncMessages(chunk))?;
        }
        for (conversation, ids) in &repair.edited {
            let Some(contact) = conversation.direct() else {
                continue;
            };
            for (_, edit) in self.store.edited_among(conversation, ids)? {
                self.enqueue_repair(&entry, Payload::EditSync { contact, edit })?;
            }
        }
        for (conversation, ids) in &repair.they_have {
            let Some(contact) = conversation.direct() else {
                continue;
            };
            let deleted = self.store.deleted_among(conversation, ids)?;
            self.send_delete_sync(&entry, contact, deleted)?;
        }
        self.flush_outbox()?;
        Ok(true)
    }

    /// Messages another own device found missing here. One we deleted is refused, and the
    /// sender is asked to delete it too.
    pub(super) fn receive_sync_messages(
        &mut self,
        from: EndpointId,
        items: Vec<HistoryItem>,
    ) -> Result<bool> {
        let Some(entry) = self.own_other_device(&from) else {
            return Ok(false);
        };
        let refused = self.insert_history(items)?;
        let mut deleted: HashMap<UserKey, Vec<MessageId>> = HashMap::new();
        for item in refused {
            deleted
                .entry(item.contact)
                .or_default()
                .push(item.message.id);
        }
        for (contact, ids) in deleted {
            self.send_delete_sync(&entry, contact, ids)?;
        }
        self.flush_outbox()?;
        Ok(true)
    }

    fn send_delete_sync(
        &mut self,
        entry: &DeviceEntry,
        contact: UserKey,
        ids: Vec<MessageId>,
    ) -> Result<()> {
        for ids in ids.chunks(crate::wire::MAX_DELETE_IDS) {
            self.enqueue_repair(
                entry,
                Payload::DeleteSync {
                    contact,
                    ids: ids.to_vec(),
                },
            )?;
        }
        Ok(())
    }

    pub(super) fn own_other_devices(&self) -> Vec<DeviceEntry> {
        let Some(me) = self.me.as_ref().filter(|me| !me.revoked) else {
            return Vec::new();
        };
        me.profile
            .devices
            .entries
            .iter()
            .filter(|entry| entry.device_id() != me.device_id)
            .cloned()
            .collect()
    }

    pub(super) fn own_other_device(&self, device: &EndpointId) -> Option<DeviceEntry> {
        self.own_other_devices()
            .into_iter()
            .find(|entry| entry.device_id() == *device)
    }
}

/// Default for [`super::NodeConfig::reconcile_interval`].
pub(super) const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(5 * 60);
