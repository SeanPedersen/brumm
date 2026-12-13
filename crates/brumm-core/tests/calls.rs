//! End-to-end voice calls (SPEC.md §16) between real nodes with synthetic audio: ringing,
//! answering, media both ways, mute, hang-up, decline, no answer, answered elsewhere, busy,
//! an offline callee answering from its mailbox, and the call line each call leaves in the chat.

mod common;

use std::time::Duration;

use brumm_core::api::{CallPhase, CallView, Command, Direction};
use brumm_core::{identity::UserKey, node::CallTiming, wire::CallOutcome};
use common::{TEST_CALL_TIMING, TestNode, local_relay};

/// Frames to hear before a call counts as working (0.4 s of audio).
const FRAMES_TO_HEAR: usize = 20;

fn ringing(call: &CallView) -> bool {
    call.phase == CallPhase::Ringing
}

fn active(call: &CallView) -> bool {
    matches!(call.phase, CallPhase::Active { .. })
}

fn ended(call: &CallView) -> Option<Option<CallOutcome>> {
    match call.phase {
        CallPhase::Ended(outcome) => Some(outcome),
        _ => None,
    }
}

/// Alice and Bob, contacts of each other, and Bob's user key.
async fn friends() -> (TestNode, TestNode, UserKey) {
    let mut alice = TestNode::spawn("call-alice");
    let mut bob = TestNode::spawn("call-bob");
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    (alice, bob, bob_key)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_call_carries_audio_both_ways_and_leaves_a_line() {
    let (mut alice, mut bob, bob_key) = friends().await;

    alice.send(Command::StartCall { contact: bob_key });
    let outgoing = alice.call_changed(ringing).await;
    assert!(outgoing.outgoing);
    let incoming = bob.call_changed(ringing).await;
    assert!(!incoming.outgoing);
    assert_eq!(incoming.id, outgoing.id);

    bob.send(Command::AcceptCall { call: incoming.id });
    bob.call_changed(active).await;
    alice.call_changed(active).await;
    alice.audio.wait_heard(0, FRAMES_TO_HEAR).await;
    bob.audio.wait_heard(0, FRAMES_TO_HEAR).await;

    // Muted: Bob's speaker gets silence frames, not Alice's audio.
    alice.send(Command::SetCallMuted {
        call: outgoing.id,
        muted: true,
    });
    alice.call_changed(|call| call.muted).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let heard_while_muted = bob.audio.heard_count();
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert_eq!(bob.audio.heard_count(), heard_while_muted);

    alice.send(Command::HangUp { call: outgoing.id });
    let alice_end = alice.call_changed(|call| ended(call).is_some()).await;
    let bob_end = bob.call_changed(|call| ended(call).is_some()).await;
    assert!(matches!(
        ended(&alice_end),
        Some(Some(CallOutcome::Completed { .. }))
    ));
    assert!(matches!(
        ended(&bob_end),
        Some(Some(CallOutcome::Completed { .. }))
    ));

    let alice_line = alice.call_line(outgoing.id).await;
    let bob_line = bob.call_line(outgoing.id).await;
    assert_eq!(alice_line.direction, Direction::Outgoing);
    assert_eq!(bob_line.direction, Direction::Incoming);
    let Some(CallOutcome::Completed { duration_ms }) = bob_line.call else {
        panic!("expected a completed call, got {:?}", bob_line.call);
    };
    assert!(duration_ms >= 1_000, "{duration_ms}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_declined_call_ends_for_the_caller() {
    let (mut alice, mut bob, bob_key) = friends().await;

    alice.send(Command::StartCall { contact: bob_key });
    let incoming = bob.call_changed(ringing).await;
    bob.send(Command::DeclineCall { call: incoming.id });
    let end = alice.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&end), Some(Some(CallOutcome::Declined)));
    let line = bob.call_line(incoming.id).await;
    assert_eq!(line.call, Some(CallOutcome::Declined));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unanswered_call_times_out_on_both_sides() {
    let (mut alice, mut bob, bob_key) = friends().await;

    alice.send(Command::StartCall { contact: bob_key });
    let incoming = bob.call_changed(ringing).await;
    let end = alice.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&end), Some(Some(CallOutcome::NoAnswer)));
    let callee_end = bob.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&callee_end), Some(Some(CallOutcome::Cancelled)));
    let line = bob.call_line(incoming.id).await;
    assert_eq!(line.call, Some(CallOutcome::NoAnswer));
}

#[tokio::test(flavor = "multi_thread")]
async fn calling_an_offline_contact_is_no_answer() {
    let (mut alice, bob, bob_key) = friends().await;
    let _offline = bob.stop().await;

    alice.send(Command::StartCall { contact: bob_key });
    let end = alice.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&end), Some(Some(CallOutcome::NoAnswer)));
}

/// An offline callee keeps ringing: the offer waits in its mailbox, and a callee that comes
/// back while the caller still rings (woken by the push alert) can answer.
#[tokio::test(flavor = "multi_thread")]
async fn an_offline_callee_can_still_answer_from_its_mailbox() {
    let timing = CallTiming {
        ring: Duration::from_secs(30),
        ..TEST_CALL_TIMING
    };
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_calling_with("call-mailbox-alice", relays.clone(), timing);
    let mut bob = TestNode::spawn_calling_with("call-mailbox-bob", relays, timing);
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    let bob_offline = bob.stop().await;

    alice.send(Command::StartCall { contact: bob_key });
    alice.call_changed(ringing).await;
    let mut bob = bob_offline.start();
    let incoming = bob.call_changed(ringing).await;
    bob.send(Command::AcceptCall { call: incoming.id });
    bob.call_changed(active).await;
    alice.call_changed(active).await;
}

/// A callee that fetches the offer late rings only until the caller gives up, never a full
/// ring of its own: accepting then would only meet a caller that is gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_late_callee_stops_ringing_with_the_caller() {
    /// Past the direct offer's connect timeout, so the offer waits in the mailbox.
    const LATE_BY: Duration = Duration::from_secs(7);
    /// The callee's ring grace on top of the caller's ring (`CALLEE_RING_GRACE`).
    const CALLEE_GRACE: Duration = Duration::from_secs(5);
    let timing = CallTiming {
        ring: Duration::from_secs(12),
        ..TEST_CALL_TIMING
    };
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_calling_with("call-late-alice", relays.clone(), timing);
    let mut bob = TestNode::spawn_calling_with("call-late-bob", relays, timing);
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    let bob_offline = bob.stop().await;

    let started = std::time::Instant::now();
    alice.send(Command::StartCall { contact: bob_key });
    alice.call_changed(ringing).await;
    tokio::time::sleep(LATE_BY).await;
    let mut bob = bob_offline.start();
    bob.call_changed(ringing).await;
    let end = alice.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&end), Some(Some(CallOutcome::NoAnswer)));
    bob.call_changed(|call| ended(call).is_some()).await;
    assert!(
        started.elapsed() < timing.ring + CALLEE_GRACE,
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn answering_on_one_device_stops_the_others() {
    let (mut alice, mut bob, bob_key) = friends().await;
    let mut bob_laptop = TestNode::spawn("call-bob-laptop");
    bob.link(&mut bob_laptop, 2).await;
    // Alice must know the laptop before she can ring it.
    assert_eq!(alice.contact_added().await.user_key, bob_key);

    alice.send(Command::StartCall { contact: bob_key });
    let incoming = bob.call_changed(ringing).await;
    bob_laptop.call_changed(ringing).await;
    bob.send(Command::AcceptCall { call: incoming.id });
    alice.call_changed(active).await;
    let laptop_end = bob_laptop.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&laptop_end), Some(None));
    alice.audio.wait_heard(0, FRAMES_TO_HEAR).await;

    bob.send(Command::HangUp { call: incoming.id });
    alice.call_changed(|call| ended(call).is_some()).await;
    // The caller's line reaches every device of the callee.
    let line = bob_laptop.call_line(incoming.id).await;
    assert!(matches!(line.call, Some(CallOutcome::Completed { .. })));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_caller_gets_busy() {
    let (mut alice, mut bob, bob_key) = friends().await;
    let mut carol = TestNode::spawn("call-carol");
    carol.create_identity("Carol").await;
    carol.befriend(&mut bob).await;

    alice.send(Command::StartCall { contact: bob_key });
    let incoming = bob.call_changed(ringing).await;
    bob.send(Command::AcceptCall { call: incoming.id });
    alice.call_changed(active).await;

    carol.send(Command::StartCall { contact: bob_key });
    let end = carol.call_changed(|call| ended(call).is_some()).await;
    assert_eq!(ended(&end), Some(Some(CallOutcome::Busy)));
}
