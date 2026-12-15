//! Voice call glue (SPEC.md §16): runs the pure [`Call`] state machine against the network.
//! Signals go out sealed and directly (no outbox: a late ring is worthless). Only an offer a
//! device cannot take directly also goes to its mailbox, with an "Incoming call" push alert, and
//! the call keeps ringing: a phone in the background is woken and can still answer. A cancel
//! that misses a device follows it there, so a phone fetching both stops ringing. The
//! answering device's media connection arrives through the transport's call ALPN, timers come
//! back as `Outcome`s, and the media loop runs in its own task ([`media`]). One call at a time.

mod media;

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use iroh::{EndpointId, endpoint::Connection};
use n0_future::{task, time};

use super::{Node, Outcome};
use crate::{
    api::{CallView, ConversationId, Event},
    call::{
        HANGUP_CODE, MediaHello,
        session::{Call, DeviceKey, Effect, Phase, Role, Timer},
    },
    clock::now_ms,
    identity::UserKey,
    transport::InboundCall,
    wire::{Body, CallId, CallSignal, ChatMessage, Payload, RejectReason, Reply},
};
use media::MediaHandle;

/// Timeouts of a call; shorter in tests.
#[derive(Debug, Clone, Copy)]
pub struct CallTiming {
    /// The caller gives up ringing after this.
    pub ring: Duration,
    /// An accepting device gives up when the media connection does not stand by then.
    pub connect: Duration,
    /// A call ends when nothing arrived from the peer for this long.
    pub media_idle: Duration,
}

impl Default for CallTiming {
    fn default() -> Self {
        Self {
            // Long enough to notice a push alert, unlock the phone and answer.
            ring: Duration::from_secs(60),
            connect: Duration::from_secs(20),
            media_idle: Duration::from_secs(15),
        }
    }
}

/// A callee stops ringing this long after the caller should have given up (whose cancel
/// normally arrives first).
const CALLEE_RING_GRACE: Duration = Duration::from_secs(5);

/// The callee's dial gives up this long before its connect timer, so the timer never races a
/// connection that just stood.
const DIAL_MARGIN: Duration = Duration::from_secs(1);

pub(super) struct ActiveCall {
    call: Call,
    /// Present while the media loop runs; dropping it hangs up.
    media: Option<MediaHandle>,
    /// Phase and mute state the UI was last told about.
    shown: Option<(Phase, bool)>,
}

impl ActiveCall {
    fn new(call: Call) -> Self {
        Self {
            call,
            media: None,
            shown: None,
        }
    }
}

impl Node {
    /// [`crate::api::Command::StartCall`].
    pub(super) fn start_call(&mut self, contact: UserKey) -> Result<()> {
        let me = self.active_me()?.user_key();
        ensure!(contact != me, "you cannot call yourself");
        ensure!(
            self.call_audio.is_some(),
            "calls are not available on this device yet"
        );
        ensure!(self.call.is_none(), "you are already in a call");
        self.store.contact(&contact)?.context("unknown contact")?;
        let devices: Vec<DeviceKey> = self
            .store
            .devices_of(&contact)?
            .iter()
            .map(|entry| *entry.device_id().as_bytes())
            .collect();
        ensure!(!devices.is_empty(), "this contact has no devices");
        let (call, effects) =
            Call::outgoing(rand::random(), rand::random(), contact, devices, now_ms());
        self.call = Some(ActiveCall::new(call));
        self.run_call(effects)
    }

    pub(super) fn accept_call(&mut self, id: CallId) -> Result<()> {
        let effects = self.call_mut(&id).map(Call::accept).unwrap_or_default();
        self.run_call(effects)
    }

    pub(super) fn decline_call(&mut self, id: CallId) -> Result<()> {
        let effects = self.call_mut(&id).map(Call::decline).unwrap_or_default();
        self.run_call(effects)
    }

    pub(super) fn hang_up(&mut self, id: CallId) -> Result<()> {
        let now = now_ms();
        let effects = self
            .call_mut(&id)
            .map(|call| call.hang_up(now))
            .unwrap_or_default();
        self.run_call(effects)
    }

    /// Ends whatever call is on (log-out).
    pub(super) fn hang_up_any(&mut self) -> Result<()> {
        match self.call.as_ref().map(|active| active.call.id) {
            Some(id) => self.hang_up(id),
            None => Ok(()),
        }
    }

    pub(super) fn set_call_muted(&mut self, id: CallId, muted: bool) -> Result<()> {
        let Some(active) = self.call.as_mut().filter(|active| active.call.id == id) else {
            return Ok(());
        };
        active.call.muted = muted;
        if let Some(media) = &active.media {
            media
                .muted
                .store(muted, std::sync::atomic::Ordering::Relaxed);
        }
        self.run_call(Vec::new())
    }

    /// A [`CallSignal`] from `from`, a device of the contact `owner`.
    pub(super) fn receive_call_signal(
        &mut self,
        from: EndpointId,
        owner: UserKey,
        signal: CallSignal,
    ) -> Result<bool> {
        if self.store.contact(&owner)?.is_none() {
            return Ok(false);
        }
        let device = *from.as_bytes();
        if let CallSignal::Offer {
            call,
            token,
            sent_at_ms,
        } = signal
        {
            return self.receive_offer(device, owner, call, token, sent_at_ms);
        }
        let effects = match self.call.as_mut() {
            Some(active) if active.call.peer == owner => active.call.signal(device, &signal),
            _ => Vec::new(),
        };
        self.run_call(effects)?;
        Ok(true)
    }

    fn receive_offer(
        &mut self,
        device: DeviceKey,
        owner: UserKey,
        id: CallId,
        token: crate::wire::CallToken,
        sent_at_ms: u64,
    ) -> Result<bool> {
        let now = now_ms();
        let ring_ms = self.call_timing.ring.as_millis() as u64;
        // A late offer (delayed, or replayed from an old ciphertext) must not ring.
        let fresh = sent_at_ms.abs_diff(now) <= ring_ms;
        if !fresh || self.call_audio.is_none() || self.logging_out || self.active_me().is_err() {
            return Ok(true);
        }
        match &self.call {
            Some(active) if active.call.id == id => return Ok(true),
            Some(_) => {
                self.send_call_signal(
                    device,
                    CallSignal::Decline {
                        call: id,
                        busy: true,
                    },
                    false,
                )?;
                return Ok(true);
            }
            None => {}
        }
        let (call, effects) = Call::incoming(id, token, owner, device, sent_at_ms, now);
        self.call = Some(ActiveCall::new(call));
        self.run_call(effects)?;
        Ok(true)
    }

    /// The media connection of a device answering our call.
    pub(super) fn receive_call_connection(&mut self, inbound: InboundCall) -> Result<()> {
        let device = *inbound.from.as_bytes();
        let effects = self.call.as_mut().and_then(|active| {
            let matches =
                active.call.id == inbound.hello.call && active.call.token == inbound.hello.token;
            matches
                .then(|| active.call.answered(device, now_ms()))
                .flatten()
        });
        let Some(effects) = effects else {
            let _ = inbound.decision.send(false);
            return Ok(());
        };
        let _ = inbound.decision.send(true);
        self.start_media(inbound.connection);
        self.run_call(effects)
    }

    pub(super) fn finish_call_dial(
        &mut self,
        id: CallId,
        result: Result<Connection>,
    ) -> Result<()> {
        let now = now_ms();
        let Some(active) = self.call.as_mut().filter(|active| active.call.id == id) else {
            if let Ok(connection) = result {
                connection.close(HANGUP_CODE.into(), b"hangup");
            }
            return Ok(());
        };
        match result {
            Ok(connection) if active.call.connected(now) => {
                self.start_media(connection);
                self.run_call(Vec::new())
            }
            Ok(connection) => {
                connection.close(HANGUP_CODE.into(), b"hangup");
                Ok(())
            }
            Err(err) => {
                tracing::info!(?err, "could not connect the call");
                let effects = active.call.media_ended(now);
                self.run_call(effects)
            }
        }
    }

    pub(super) fn finish_call_media(&mut self, id: CallId) -> Result<()> {
        let now = now_ms();
        let effects = self
            .call_mut(&id)
            .map(|call| call.media_ended(now))
            .unwrap_or_default();
        self.run_call(effects)
    }

    pub(super) fn finish_call_timer(&mut self, id: CallId, timer: Timer) -> Result<()> {
        let effects = self
            .call_mut(&id)
            .map(|call| call.timer(timer))
            .unwrap_or_default();
        self.run_call(effects)
    }

    pub(super) fn finish_call_signal(
        &mut self,
        device: EndpointId,
        signal: CallSignal,
        sealed_at_ms: u64,
        retried: bool,
        reply: Result<Reply>,
    ) -> Result<()> {
        match reply {
            Ok(Reply::Ack { .. }) => return Ok(()),
            Ok(Reply::Rejected(RejectReason::Undecryptable)) if !retried => {
                if let Some(entry) = self.store.device_entry(&device)? {
                    self.ensure_fresh_session(&entry, sealed_at_ms)?;
                    return self.send_call_signal(*device.as_bytes(), signal, true);
                }
            }
            other => tracing::debug!(%device, ?other, "call signal not delivered"),
        }
        match &signal {
            CallSignal::Offer { .. } => {
                if self.call_mut(&signal.call()).is_some()
                    && self.mailbox_call_signal(device, &signal)?
                {
                    return Ok(());
                }
                self.call_device_unreachable(device, &signal.call())
            }
            CallSignal::Cancel { .. } => {
                self.mailbox_call_signal(device, &signal)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Posts a signal `device` could not take directly to its mailbox; an offer also gets a
    /// push alert for a phone and reports back. `false` without a mailbox to post to.
    fn mailbox_call_signal(&mut self, device: EndpointId, signal: &CallSignal) -> Result<bool> {
        let Some(entry) = self.store.device_entry(&device)? else {
            return Ok(false);
        };
        let me = self.me()?;
        let Some(mailbox) = me.mailbox.clone() else {
            return Ok(false);
        };
        let from = me.device_id;
        let call = signal.call();
        let is_offer = matches!(signal, CallSignal::Offer { .. });
        #[cfg(not(target_family = "wasm"))]
        let alert = (is_offer && super::delivery::wakes_by_push(&entry))
            .then(|| {
                self.call_alert(&entry.mailbox.inbox_key, &call)
                    .inspect_err(|error| tracing::debug!(%error, "could not prepare push alert"))
                    .ok()
                    .flatten()
            })
            .flatten();
        let sealed = self.seal_once(&entry, Payload::Call(signal.clone()))?;
        let outcomes = self.outcomes_tx.clone();
        task::spawn(async move {
            let result = mailbox.post(&entry.mailbox, from, sealed).await;
            #[cfg(not(target_family = "wasm"))]
            let alert = alert.filter(|_| result.is_ok());
            if is_offer {
                let _ = outcomes.send(Outcome::CallOfferPosted {
                    device,
                    call,
                    result,
                });
            } else if let Err(err) = result {
                tracing::debug!(%device, ?err, "call signal not mailboxed");
            }
            #[cfg(not(target_family = "wasm"))]
            if let Some((gateway, event)) = alert {
                super::push::request(gateway, event, "request a call alert").await;
            }
        });
        Ok(true)
    }

    pub(super) fn finish_call_offer_post(
        &mut self,
        device: EndpointId,
        call: CallId,
        result: Result<()>,
    ) -> Result<()> {
        match result {
            Ok(()) => Ok(()),
            Err(err) => {
                tracing::debug!(%device, ?err, "call offer not mailboxed");
                self.call_device_unreachable(device, &call)
            }
        }
    }

    fn call_device_unreachable(&mut self, device: EndpointId, call: &CallId) -> Result<()> {
        let effects = self
            .call_mut(call)
            .map(|call| call.unreachable(*device.as_bytes()))
            .unwrap_or_default();
        self.run_call(effects)
    }

    fn call_mut(&mut self, id: &CallId) -> Option<&mut Call> {
        self.call
            .as_mut()
            .map(|active| &mut active.call)
            .filter(|call| call.id == *id)
    }

    /// Carries out `effects` of the active call, then tells the UI if it changed.
    fn run_call(&mut self, effects: Vec<Effect>) -> Result<()> {
        let Some(id) = self.call.as_ref().map(|active| active.call.id) else {
            return Ok(());
        };
        for effect in effects {
            match effect {
                Effect::Signal { device, signal } => {
                    self.send_call_signal(device, signal, false)?
                }
                Effect::Dial { device } => self.dial_call(device)?,
                Effect::StopMedia => {
                    if let Some(active) = self.call.as_mut() {
                        active.media = None;
                    }
                }
                Effect::Record(outcome) => self.record_call(outcome)?,
                Effect::Start(timer) => self.start_call_timer(id, timer),
            }
        }
        self.emit_call();
        Ok(())
    }

    /// Emits the running call again, for a UI that attached after it started.
    pub(in crate::node) fn reemit_call(&mut self) {
        if let Some(active) = &mut self.call {
            active.shown = None;
        }
        self.emit_call();
    }

    /// Emits the call's state if the UI has not seen it; an ended call is dropped afterwards
    /// (its media with it).
    fn emit_call(&mut self) {
        let Some(active) = &mut self.call else { return };
        let state = (active.call.phase, active.call.muted);
        if active.shown == Some(state) {
            return;
        }
        active.shown = Some(state);
        let call = &active.call;
        self.events.emit(Event::CallChanged(CallView {
            id: call.id,
            peer: call.peer,
            outgoing: call.is_outgoing(),
            phase: call.phase,
            muted: call.muted,
        }));
        if call.is_ended() {
            self.call = None;
        }
    }

    fn send_call_signal(
        &mut self,
        device: DeviceKey,
        signal: CallSignal,
        retried: bool,
    ) -> Result<()> {
        let device = EndpointId::from_bytes(&device)?;
        let Some(entry) = self.store.device_entry(&device)? else {
            return Ok(());
        };
        let sealed_at_ms = now_ms();
        let sealed = self.seal_once(&entry, Payload::Call(signal.clone()))?;
        let transport = self.me()?.transport.clone();
        let outcomes = self.outcomes_tx.clone();
        task::spawn(async move {
            let reply = transport
                .request(device, &crate::wire::Frame::Sealed(sealed))
                .await;
            let _ = outcomes.send(Outcome::CallSignal {
                device,
                signal,
                sealed_at_ms,
                retried,
                reply,
            });
        });
        Ok(())
    }

    fn dial_call(&mut self, device: DeviceKey) -> Result<()> {
        let Some(active) = &self.call else {
            return Ok(());
        };
        let hello = MediaHello {
            call: active.call.id,
            token: active.call.token,
        };
        let device = EndpointId::from_bytes(&device)?;
        let transport = self.me()?.transport.clone();
        let outcomes = self.outcomes_tx.clone();
        let budget = self.call_timing.connect.saturating_sub(DIAL_MARGIN);
        task::spawn(async move {
            let result = transport.dial_call(device, &hello, budget).await;
            let _ = outcomes.send(Outcome::CallDialed {
                call: hello.call,
                result,
            });
        });
        Ok(())
    }

    fn start_media(&mut self, connection: Connection) {
        let (Some(active), Some(audio)) = (self.call.as_mut(), self.call_audio.clone()) else {
            connection.close(HANGUP_CODE.into(), b"no audio");
            return;
        };
        let (handle, stopped, muted) = MediaHandle::new(active.call.muted);
        active.media = Some(handle);
        let id = active.call.id;
        let idle_timeout = self.call_timing.media_idle;
        let outcomes = self.outcomes_tx.clone();
        task::spawn(async move {
            let end = media::run(connection, audio, muted, stopped, idle_timeout).await;
            tracing::info!(?end, "call media ended");
            let _ = outcomes.send(Outcome::CallMediaEnded { call: id });
        });
    }

    fn start_call_timer(&self, id: CallId, timer: Timer) {
        let Some(active) = &self.call else { return };
        let ring_left = |span| time_left(active.call.started_ms, now_ms(), span);
        let delay = match (timer, &active.call.role) {
            (Timer::Ring, Role::Caller { .. }) => ring_left(self.call_timing.ring),
            (Timer::Ring, Role::Callee { .. }) => {
                ring_left(self.call_timing.ring + CALLEE_RING_GRACE)
            }
            (Timer::Connect, _) => self.call_timing.connect,
        };
        let outcomes = self.outcomes_tx.clone();
        task::spawn(async move {
            time::sleep(delay).await;
            let _ = outcomes.send(Outcome::CallTimer { call: id, timer });
        });
    }

    /// Caller: the call's line in the chat, sent like a message under the call id.
    fn record_call(&mut self, outcome: crate::wire::CallOutcome) -> Result<()> {
        let Some(active) = &self.call else {
            return Ok(());
        };
        let message = ChatMessage {
            id: active.call.id,
            sent_at_ms: active.call.started_ms,
            body: Body::Call(outcome),
        };
        let conversation = ConversationId::Direct(active.call.peer);
        if self.store.message_known(&conversation, &message.id)? {
            return Ok(());
        }
        self.send_chat_message(conversation, message)
    }
}

/// What is left of `span` counted from `since_ms`.
fn time_left(since_ms: u64, now_ms: u64, span: Duration) -> Duration {
    span.saturating_sub(Duration::from_millis(now_ms.saturating_sub(since_ms)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPAN: Duration = Duration::from_secs(65);

    #[test]
    fn a_late_offer_rings_only_for_what_is_left() {
        assert_eq!(time_left(1_000, 1_000, SPAN), SPAN);
        assert_eq!(time_left(1_000, 41_000, SPAN), Duration::from_secs(25));
        assert_eq!(time_left(1_000, 100_000, SPAN), Duration::ZERO);
    }
}
