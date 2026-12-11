//! One call's state machine, pure: every input (local command, signal from a device, media
//! event, timer) moves the [`Call`] and returns the [`Effect`]s the node has to carry out.
//!
//! The caller rings every device of the callee. The first device that dials back with the
//! token wins; the others get `Cancel(AnsweredElsewhere)`. A decline from any device ends the
//! call. Only the caller records the outcome (as a chat line under the call id), so each call
//! leaves exactly one line on both sides.

use serde::{Deserialize, Serialize};

use crate::{
    identity::UserKey,
    wire::{CallId, CallOutcome, CallSignal, CallToken, CancelReason},
};

/// A device by its endpoint id bytes.
pub type DeviceKey = [u8; 32];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Ringing,
    /// Callee: accepted, dialling the caller.
    Connecting,
    Active {
        since_ms: u64,
    },
    /// `None`: another device of ours took the call (answered or declined).
    Ended(Option<CallOutcome>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Role {
    Caller {
        /// Every device that was rung.
        devices: Vec<DeviceKey>,
        /// Devices that cannot answer any more (unreachable, or gave up after accepting).
        gone: Vec<DeviceKey>,
        /// A device gave up after accepting (the end is a failure, not "no answer").
        attempt_failed: bool,
    },
    Callee {
        caller_device: DeviceKey,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timer {
    /// Ringing too long.
    Ring,
    /// Callee: the media connection did not stand in time.
    Connect,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    Signal {
        device: DeviceKey,
        signal: CallSignal,
    },
    /// Callee: dial the caller's device and present the token.
    Dial {
        device: DeviceKey,
    },
    /// Close the media connection (or abort the dial) and stop the audio.
    StopMedia,
    /// Caller: store the outcome as a chat line under the call id and send it to the callee.
    Record(CallOutcome),
    Start(Timer),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: CallId,
    pub token: CallToken,
    pub peer: UserKey,
    pub role: Role,
    pub phase: Phase,
    /// When ringing started (the chat line's time).
    pub started_ms: u64,
    pub muted: bool,
}

impl Call {
    /// Rings every device in `devices`.
    pub fn outgoing(
        id: CallId,
        token: CallToken,
        peer: UserKey,
        devices: Vec<DeviceKey>,
        now_ms: u64,
    ) -> (Self, Vec<Effect>) {
        let mut effects: Vec<Effect> = devices
            .iter()
            .map(|device| Effect::Signal {
                device: *device,
                signal: CallSignal::Offer {
                    call: id,
                    token,
                    sent_at_ms: now_ms,
                },
            })
            .collect();
        effects.push(Effect::Start(Timer::Ring));
        let call = Self {
            id,
            token,
            peer,
            role: Role::Caller {
                devices,
                gone: Vec::new(),
                attempt_failed: false,
            },
            phase: Phase::Ringing,
            started_ms: now_ms,
            muted: false,
        };
        (call, effects)
    }

    pub fn incoming(
        id: CallId,
        token: CallToken,
        peer: UserKey,
        caller_device: DeviceKey,
        now_ms: u64,
    ) -> (Self, Vec<Effect>) {
        let call = Self {
            id,
            token,
            peer,
            role: Role::Callee { caller_device },
            phase: Phase::Ringing,
            started_ms: now_ms,
            muted: false,
        };
        (call, vec![Effect::Start(Timer::Ring)])
    }

    pub fn is_outgoing(&self) -> bool {
        matches!(self.role, Role::Caller { .. })
    }

    pub fn is_ended(&self) -> bool {
        matches!(self.phase, Phase::Ended(_))
    }

    /// Callee: take the call.
    pub fn accept(&mut self) -> Vec<Effect> {
        let Role::Callee { caller_device } = self.role else {
            return Vec::new();
        };
        if self.phase != Phase::Ringing {
            return Vec::new();
        }
        self.phase = Phase::Connecting;
        vec![
            Effect::Dial {
                device: caller_device,
            },
            Effect::Start(Timer::Connect),
        ]
    }

    /// Callee: refuse the call.
    pub fn decline(&mut self) -> Vec<Effect> {
        let Role::Callee { caller_device } = self.role else {
            return Vec::new();
        };
        if self.phase != Phase::Ringing {
            return Vec::new();
        }
        let mut effects = vec![Effect::Signal {
            device: caller_device,
            signal: CallSignal::Decline {
                call: self.id,
                busy: false,
            },
        }];
        self.end(Some(CallOutcome::Declined), &mut effects);
        effects
    }

    /// Either side, any phase: end the call.
    pub fn hang_up(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        match (self.phase, &self.role) {
            (Phase::Ended(_), _) => {}
            (Phase::Active { since_ms }, _) => {
                effects.push(Effect::StopMedia);
                self.end(Some(completed(since_ms, now_ms)), &mut effects);
            }
            (Phase::Ringing, Role::Caller { .. }) => {
                self.cancel_others(None, CancelReason::Cancelled, &mut effects);
                self.end(Some(CallOutcome::Cancelled), &mut effects);
            }
            (Phase::Ringing, Role::Callee { .. }) => return self.decline(),
            (Phase::Connecting, Role::Callee { caller_device }) => {
                effects.push(Effect::Signal {
                    device: *caller_device,
                    signal: CallSignal::Hangup { call: self.id },
                });
                effects.push(Effect::StopMedia);
                self.end(Some(CallOutcome::Cancelled), &mut effects);
            }
            (Phase::Connecting, Role::Caller { .. }) => {}
        }
        effects
    }

    /// Caller: `device` dialled back with the token. `None` if it may not take the call.
    pub fn answered(&mut self, device: DeviceKey, now_ms: u64) -> Option<Vec<Effect>> {
        let Role::Caller { devices, gone, .. } = &self.role else {
            return None;
        };
        if self.phase != Phase::Ringing || !devices.contains(&device) || gone.contains(&device) {
            return None;
        }
        let mut effects = Vec::new();
        self.cancel_others(Some(device), CancelReason::AnsweredElsewhere, &mut effects);
        self.phase = Phase::Active { since_ms: now_ms };
        Some(effects)
    }

    /// Callee: the media connection stands.
    pub fn connected(&mut self, now_ms: u64) -> bool {
        if self.phase != Phase::Connecting {
            return false;
        }
        self.phase = Phase::Active { since_ms: now_ms };
        true
    }

    /// A signal from `from`, a device of the peer.
    pub fn signal(&mut self, from: DeviceKey, signal: &CallSignal) -> Vec<Effect> {
        let mut effects = Vec::new();
        if signal.call() != self.id || self.is_ended() {
            return effects;
        }
        match (&mut self.role, signal) {
            (Role::Caller { devices, .. }, CallSignal::Decline { busy, .. })
                if self.phase == Phase::Ringing && devices.contains(&from) =>
            {
                let outcome = if *busy {
                    CallOutcome::Busy
                } else {
                    CallOutcome::Declined
                };
                self.cancel_others(Some(from), CancelReason::DeclinedElsewhere, &mut effects);
                self.end(Some(outcome), &mut effects);
            }
            (
                Role::Caller {
                    devices,
                    attempt_failed,
                    ..
                },
                CallSignal::Hangup { .. },
            ) if self.phase == Phase::Ringing && devices.contains(&from) => {
                *attempt_failed = true;
                return self.device_gone(from);
            }
            (Role::Callee { caller_device }, CallSignal::Cancel { reason, .. })
                if *caller_device == from =>
            {
                if self.phase == Phase::Connecting {
                    effects.push(Effect::StopMedia);
                }
                let outcome = match reason {
                    CancelReason::Cancelled => Some(CallOutcome::Cancelled),
                    CancelReason::AnsweredElsewhere | CancelReason::DeclinedElsewhere => None,
                };
                self.end(outcome, &mut effects);
            }
            _ => {}
        }
        effects
    }

    /// Caller: an offer could not be delivered to `device`.
    pub fn unreachable(&mut self, device: DeviceKey) -> Vec<Effect> {
        self.device_gone(device)
    }

    fn device_gone(&mut self, device: DeviceKey) -> Vec<Effect> {
        let mut effects = Vec::new();
        let Role::Caller {
            devices,
            gone,
            attempt_failed,
        } = &mut self.role
        else {
            return effects;
        };
        if self.phase != Phase::Ringing || gone.contains(&device) {
            return effects;
        }
        gone.push(device);
        if devices.iter().all(|device| gone.contains(device)) {
            let outcome = if *attempt_failed {
                CallOutcome::Failed
            } else {
                CallOutcome::NoAnswer
            };
            self.end(Some(outcome), &mut effects);
        }
        effects
    }

    /// The media connection ended (peer hung up, connection lost, or the dial failed).
    pub fn media_ended(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        match (self.phase, &self.role) {
            (Phase::Active { since_ms }, _) => {
                self.end(Some(completed(since_ms, now_ms)), &mut effects);
            }
            (Phase::Connecting, Role::Callee { caller_device }) => {
                effects.push(Effect::Signal {
                    device: *caller_device,
                    signal: CallSignal::Hangup { call: self.id },
                });
                self.end(Some(CallOutcome::Failed), &mut effects);
            }
            _ => {}
        }
        effects
    }

    pub fn timer(&mut self, timer: Timer) -> Vec<Effect> {
        let mut effects = Vec::new();
        match (timer, self.phase, &self.role) {
            (Timer::Ring, Phase::Ringing, Role::Caller { .. }) => {
                self.cancel_others(None, CancelReason::Cancelled, &mut effects);
                self.end(Some(CallOutcome::NoAnswer), &mut effects);
            }
            (Timer::Ring, Phase::Ringing, Role::Callee { .. }) => {
                self.end(Some(CallOutcome::NoAnswer), &mut effects);
            }
            (Timer::Connect, Phase::Connecting, Role::Callee { caller_device }) => {
                effects.push(Effect::Signal {
                    device: *caller_device,
                    signal: CallSignal::Hangup { call: self.id },
                });
                effects.push(Effect::StopMedia);
                self.end(Some(CallOutcome::Failed), &mut effects);
            }
            _ => {}
        }
        effects
    }

    /// Caller: tells every rung device except `except` (and those gone) to stop ringing.
    fn cancel_others(
        &self,
        except: Option<DeviceKey>,
        reason: CancelReason,
        effects: &mut Vec<Effect>,
    ) {
        let Role::Caller { devices, gone, .. } = &self.role else {
            return;
        };
        effects.extend(
            devices
                .iter()
                .filter(|device| Some(**device) != except && !gone.contains(device))
                .map(|device| Effect::Signal {
                    device: *device,
                    signal: CallSignal::Cancel {
                        call: self.id,
                        reason,
                    },
                }),
        );
    }

    fn end(&mut self, outcome: Option<CallOutcome>, effects: &mut Vec<Effect>) {
        self.phase = Phase::Ended(outcome);
        if let (Role::Caller { .. }, Some(outcome)) = (&self.role, outcome) {
            effects.push(Effect::Record(outcome));
        }
    }
}

fn completed(since_ms: u64, now_ms: u64) -> CallOutcome {
    CallOutcome::Completed {
        duration_ms: now_ms.saturating_sub(since_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: CallId = [1; 16];
    const TOKEN: CallToken = [2; 32];
    const PEER: UserKey = [3; 32];
    const PHONE: DeviceKey = [4; 32];
    const LAPTOP: DeviceKey = [5; 32];
    const CALLER_DEVICE: DeviceKey = [6; 32];

    fn ringing_out() -> Call {
        Call::outgoing(ID, TOKEN, PEER, vec![PHONE, LAPTOP], 1_000).0
    }

    fn ringing_in() -> Call {
        Call::incoming(ID, TOKEN, PEER, CALLER_DEVICE, 1_000).0
    }

    fn cancel(device: DeviceKey, reason: CancelReason) -> Effect {
        Effect::Signal {
            device,
            signal: CallSignal::Cancel { call: ID, reason },
        }
    }

    #[test]
    fn an_offer_rings_every_device() {
        let (call, effects) = Call::outgoing(ID, TOKEN, PEER, vec![PHONE, LAPTOP], 1_000);
        assert_eq!(call.phase, Phase::Ringing);
        let offers = effects
            .iter()
            .filter(|effect| {
                matches!(
                    effect,
                    Effect::Signal {
                        signal: CallSignal::Offer { .. },
                        ..
                    }
                )
            })
            .count();
        assert_eq!(offers, 2);
        assert!(effects.contains(&Effect::Start(Timer::Ring)));
    }

    #[test]
    fn the_first_answer_wins_and_the_rest_stop_ringing() {
        let mut call = ringing_out();
        let effects = call.answered(PHONE, 2_000).expect("may answer");
        assert_eq!(
            effects,
            vec![cancel(LAPTOP, CancelReason::AnsweredElsewhere)]
        );
        assert_eq!(call.phase, Phase::Active { since_ms: 2_000 });
        assert_eq!(call.answered(LAPTOP, 2_100), None);
        let effects = call.hang_up(5_000);
        assert_eq!(
            effects,
            vec![
                Effect::StopMedia,
                Effect::Record(CallOutcome::Completed { duration_ms: 3_000 })
            ]
        );
    }

    #[test]
    fn strangers_cannot_answer() {
        let mut call = ringing_out();
        assert_eq!(call.answered(CALLER_DEVICE, 2_000), None);
        assert_eq!(call.phase, Phase::Ringing);
    }

    #[test]
    fn a_decline_ends_the_call_everywhere() {
        let mut call = ringing_out();
        let effects = call.signal(
            LAPTOP,
            &CallSignal::Decline {
                call: ID,
                busy: true,
            },
        );
        assert_eq!(
            effects,
            vec![
                cancel(PHONE, CancelReason::DeclinedElsewhere),
                Effect::Record(CallOutcome::Busy)
            ]
        );
    }

    #[test]
    fn no_reachable_device_is_no_answer() {
        let mut call = ringing_out();
        assert!(call.unreachable(PHONE).is_empty());
        assert_eq!(
            call.unreachable(LAPTOP),
            vec![Effect::Record(CallOutcome::NoAnswer)]
        );
    }

    #[test]
    fn a_device_giving_up_after_accepting_fails_the_call_once_all_are_gone() {
        let mut call = ringing_out();
        assert!(
            call.signal(PHONE, &CallSignal::Hangup { call: ID })
                .is_empty()
        );
        assert_eq!(
            call.unreachable(LAPTOP),
            vec![Effect::Record(CallOutcome::Failed)]
        );
    }

    #[test]
    fn caller_hang_up_while_ringing_cancels() {
        let mut call = ringing_out();
        call.unreachable(LAPTOP);
        assert_eq!(
            call.hang_up(2_000),
            vec![
                cancel(PHONE, CancelReason::Cancelled),
                Effect::Record(CallOutcome::Cancelled)
            ]
        );
        assert!(call.hang_up(3_000).is_empty());
    }

    #[test]
    fn ring_timeout_is_no_answer() {
        let mut call = ringing_out();
        let effects = call.timer(Timer::Ring);
        assert!(effects.contains(&Effect::Record(CallOutcome::NoAnswer)));
        assert!(call.timer(Timer::Ring).is_empty());
    }

    #[test]
    fn callee_accepts_dials_and_connects() {
        let mut call = ringing_in();
        assert_eq!(
            call.accept(),
            vec![
                Effect::Dial {
                    device: CALLER_DEVICE
                },
                Effect::Start(Timer::Connect)
            ]
        );
        assert!(call.connected(3_000));
        // Only the caller records.
        assert_eq!(call.media_ended(4_000), Vec::new());
        assert_eq!(
            call.phase,
            Phase::Ended(Some(CallOutcome::Completed { duration_ms: 1_000 }))
        );
    }

    #[test]
    fn callee_decline_tells_the_caller() {
        let mut call = ringing_in();
        assert_eq!(
            call.decline(),
            vec![Effect::Signal {
                device: CALLER_DEVICE,
                signal: CallSignal::Decline {
                    call: ID,
                    busy: false
                }
            }]
        );
    }

    #[test]
    fn answered_elsewhere_ends_without_outcome() {
        let mut call = ringing_in();
        call.signal(
            CALLER_DEVICE,
            &CallSignal::Cancel {
                call: ID,
                reason: CancelReason::AnsweredElsewhere,
            },
        );
        assert_eq!(call.phase, Phase::Ended(None));
    }

    #[test]
    fn only_the_caller_device_may_cancel() {
        let mut call = ringing_in();
        call.signal(
            PHONE,
            &CallSignal::Cancel {
                call: ID,
                reason: CancelReason::Cancelled,
            },
        );
        assert_eq!(call.phase, Phase::Ringing);
    }

    #[test]
    fn a_failed_dial_tells_the_caller() {
        let mut call = ringing_in();
        call.accept();
        assert_eq!(
            call.media_ended(2_000),
            vec![Effect::Signal {
                device: CALLER_DEVICE,
                signal: CallSignal::Hangup { call: ID }
            }]
        );
        assert_eq!(call.phase, Phase::Ended(Some(CallOutcome::Failed)));
    }

    #[test]
    fn connect_timeout_gives_up() {
        let mut call = ringing_in();
        call.accept();
        let effects = call.timer(Timer::Connect);
        assert!(effects.contains(&Effect::StopMedia));
        assert_eq!(call.phase, Phase::Ended(Some(CallOutcome::Failed)));
    }
}
