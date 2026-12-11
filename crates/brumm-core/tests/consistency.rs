//! Own devices converge on the same messages, in the same order, whatever got lost on the way:
//! dropped envelopes (both directions), a lost delete, a receiver that lost its Olm sessions,
//! and notes that only reach the other device through the Nostr mailbox.
//!
//! Losses are simulated by editing a stopped node's database (`Stopped::sql`).

mod common;

use std::time::Duration;

use brumm_core::api::{Command, ConversationId, Direction, Event};
use common::{TEST_RECONCILE_INTERVAL, TestNode, local_relay, texts};

/// Enough consistency rounds for a wrongly re-inserted message to show up.
const SETTLE_ROUNDS: u32 = 4;
const MAILBOX_POLL: Duration = Duration::from_millis(200);

/// Laptop + phone of one user, linked and both online.
async fn linked_pair(name: &str, relays: Option<Vec<String>>) -> (TestNode, TestNode, [u8; 32]) {
    let spawn = |device: &str| match &relays {
        Some(relays) => TestNode::spawn_with(&format!("{name}-{device}"), relays.clone()),
        None => TestNode::spawn(&format!("{name}-{device}")),
    };
    let mut laptop = spawn("laptop");
    let notes = laptop.create_identity("Alice").await;
    let mut phone = spawn("phone");
    laptop.link(&mut phone, 2).await;
    (laptop, phone, notes)
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_lost_in_both_directions_are_restored_in_order() {
    let (mut laptop, mut phone, notes) = linked_pair("lost-notes", None).await;
    let one = laptop.send_text(notes, "one").await;
    assert_eq!(phone.message_added(Direction::Outgoing).await, "one");
    // Acked before the phone stops, or "one" would still be queued below.
    laptop.delivered(one).await;

    // Each device writes a note while the other is offline...
    let phone_offline = phone.stop().await;
    laptop.send_text(notes, "two").await;
    let laptop_offline = laptop.stop().await;
    let mut phone = phone_offline.start();
    phone.ready().await;
    phone.send_text(notes, "three").await;
    let phone_offline = phone.stop().await;

    // ...and the queued envelopes are lost (the old bug: a rejection dropped them).
    assert_eq!(laptop_offline.sql("DELETE FROM outbox"), 1);
    assert_eq!(phone_offline.sql("DELETE FROM outbox"), 1);

    let mut laptop = laptop_offline.start();
    let mut phone = phone_offline.start();
    laptop.wait_texts(notes, &["one", "two", "three"]).await;
    phone.wait_texts(notes, &["one", "two", "three"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_delete_is_repaired_and_never_undone() {
    let (mut laptop, mut phone, notes) = linked_pair("lost-delete", None).await;
    let gone = laptop.send_text(notes, "delete me").await;
    laptop.send_text(notes, "keep me").await;
    phone.wait_texts(notes, &["delete me", "keep me"]).await;

    let phone_offline = phone.stop().await;
    laptop.send(Command::DeleteMessages {
        conversation: ConversationId::Direct(notes),
        ids: vec![gone],
        for_everyone: false,
    });
    laptop
        .expect(|event| matches!(event, Event::MessagesDeleted { .. }).then_some(()))
        .await;
    let laptop_offline = laptop.stop().await;
    assert_eq!(
        laptop_offline.sql("DELETE FROM outbox"),
        1,
        "the DeleteSync"
    );

    // The phone still has the note: the check must delete it there, not bring it back here.
    let mut laptop = laptop_offline.start();
    let mut phone = phone_offline.start();
    let deleted = phone
        .expect(|event| match event {
            Event::MessagesDeleted { ids, .. } => Some(ids.clone()),
            _ => None,
        })
        .await;
    assert_eq!(deleted, vec![gone]);
    tokio::time::sleep(TEST_RECONCILE_INTERVAL * SETTLE_ROUNDS).await;
    assert_eq!(texts(&laptop.conversation(notes).await), ["keep me"]);
    assert_eq!(texts(&phone.conversation(notes).await), ["keep me"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_lost_edit_is_repaired_by_the_consistency_check() {
    let (mut laptop, mut phone, notes) = linked_pair("lost-edit", None).await;
    let id = laptop.send_text(notes, "teh note").await;
    phone.wait_texts(notes, &["teh note"]).await;
    laptop.delivered(id).await;

    let phone_offline = phone.stop().await;
    laptop.send(Command::EditMessage {
        conversation: ConversationId::Direct(notes),
        id,
        text: "the note".into(),
    });
    laptop
        .expect(|event| matches!(event, Event::MessageEdited { .. }).then_some(()))
        .await;
    let laptop_offline = laptop.stop().await;
    assert_eq!(laptop_offline.sql("DELETE FROM outbox"), 1, "the EditSync");

    let mut laptop = laptop_offline.start();
    let mut phone = phone_offline.start();
    phone.wait_texts(notes, &["the note"]).await;
    assert!(phone.conversation(notes).await[0].edited);
    tokio::time::sleep(TEST_RECONCILE_INTERVAL * SETTLE_ROUNDS).await;
    assert_eq!(texts(&laptop.conversation(notes).await), ["the note"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_device_that_lost_its_sessions_still_gets_queued_notes() {
    let (mut laptop, mut phone, notes) = linked_pair("lost-session", None).await;
    // Messages both ways, so the laptop encrypts with normal (not pre-key) Olm messages.
    laptop.send_text(notes, "one").await;
    assert_eq!(phone.message_added(Direction::Outgoing).await, "one");
    phone.send_text(notes, "two").await;
    assert_eq!(laptop.message_added(Direction::Outgoing).await, "two");
    laptop.send_text(notes, "three").await;
    assert_eq!(phone.message_added(Direction::Outgoing).await, "three");

    // Sealed for the phone's current session while it is offline; then the phone loses it.
    let phone_offline = phone.stop().await;
    laptop.send_text(notes, "four").await;
    assert!(phone_offline.sql("DELETE FROM olm_sessions") > 0);

    let mut phone = phone_offline.start();
    phone
        .wait_texts(notes, &["one", "two", "three", "four"])
        .await;
    // And the devices keep talking afterwards, in both directions.
    phone.send_text(notes, "five").await;
    laptop
        .wait_texts(notes, &["one", "two", "three", "four", "five"])
        .await;
    laptop.send_text(notes, "six").await;
    phone
        .wait_texts(notes, &["one", "two", "three", "four", "five", "six"])
        .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_contact_that_lost_its_sessions_still_gets_the_message() {
    let mut alice = TestNode::spawn("lost-session-alice");
    let mut bob = TestNode::spawn("lost-session-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;
    bob.send_text(alice_key, "hi").await;
    assert_eq!(alice.received_text().await, "hi");
    let first = alice.send_text(bob_key, "hello").await;
    alice.delivered(first).await;

    let bob_offline = bob.stop().await;
    let queued = alice.send_text(bob_key, "while you were away").await;
    assert!(bob_offline.sql("DELETE FROM olm_sessions") > 0);

    let mut bob = bob_offline.start();
    assert_eq!(bob.received_text().await, "while you were away");
    alice.delivered(queued).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn notes_through_the_mailbox_arrive_once_and_in_order() {
    let (_relay, relays) = local_relay().await;
    let (mut laptop, phone, notes) = linked_pair("mailbox-notes", Some(relays)).await;
    let expected = ["a", "b", "c", "d", "e"];

    // The phone is offline: every note goes to its mailbox; then the laptop leaves too.
    let phone_offline = phone.stop().await;
    for text in expected {
        laptop.send_text(notes, text).await;
    }
    // Linking may have left envelopes for the phone queued as well: wait until all are posted.
    let all_mailboxed = format!(
        "SELECT count(*) >= {} AND min(mailboxed) = 1 FROM outbox",
        expected.len()
    );
    let deadline = tokio::time::Instant::now() + common::EVENT_TIMEOUT;
    while laptop.sql_number(&all_mailboxed) == 0 {
        let posted = laptop.sql_number("SELECT count(*) FROM outbox WHERE mailboxed = 1");
        assert!(
            tokio::time::Instant::now() < deadline,
            "only {posted} queued envelopes (with {} notes) reached the mailbox",
            expected.len()
        );
        tokio::time::sleep(MAILBOX_POLL).await;
    }
    let laptop_offline = laptop.stop().await;

    // The phone reads them from the relay alone...
    let mut phone = phone_offline.start();
    phone.wait_texts(notes, &expected).await;

    // ...and with the laptop back (direct retries + consistency rounds), nothing is doubled.
    let mut laptop = laptop_offline.start();
    laptop.ready().await;
    tokio::time::sleep(TEST_RECONCILE_INTERVAL * SETTLE_ROUNDS).await;
    phone.wait_texts(notes, &expected).await;
    laptop.wait_texts(notes, &expected).await;
}

/// Own-device rounds only when contact triggers them, never from the periodic tick.
const RARE_ROUNDS: Duration = Duration::from_secs(60 * 60);
/// Longer than the transport's connect timeout (5 s): a digest to an offline device has failed.
const STARTUP_ROUND_FAILED: Duration = Duration::from_secs(8);
/// How long the receiver below fails to store the message.
const LOCAL_FAILURE: Duration = Duration::from_secs(3);

/// A receiver that fails locally answers `TryLater`; the retried ciphertext must then be
/// applied, not acked as already seen (its first decryption used up the message key).
#[tokio::test(flavor = "multi_thread")]
async fn a_message_the_receiver_failed_to_store_is_stored_on_the_retry() {
    let mut alice = TestNode::spawn("try-later-alice");
    let mut bob = TestNode::spawn("try-later-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;
    bob.send_text(alice_key, "hi").await;
    assert_eq!(alice.received_text().await, "hi");

    let bob_offline = bob.stop().await;
    let text = "while your disk was full";
    bob_offline.refuse_to_store(
        text,
        Some(common::now_ms() + LOCAL_FAILURE.as_millis() as u64),
    );
    let mut bob = bob_offline.start();
    bob.ready().await;
    let sent = alice.send_text(bob_key, text).await;
    alice.delivered(sent).await;
    assert_eq!(bob.received_text().await, text);
}

/// The phone holds a note the laptop lacks, and the laptop has an envelope for the phone that
/// stays queued (the phone answers it with `TryLater`). The phone starts while the laptop is
/// offline, so its startup round goes nowhere. Its next round must start as soon as the laptop
/// shows up (a frame the phone cannot accept still shows that), and the laptop must answer it
/// despite its queue (the asking side would never learn that its digest was ignored).
#[tokio::test(flavor = "multi_thread")]
async fn a_note_only_one_device_has_is_repaired_while_the_other_has_mail_queued() {
    let (mut laptop, mut phone, notes) = linked_pair("queued-answer", None).await;
    let one = laptop.send_text(notes, "one").await;
    assert_eq!(phone.message_added(Direction::Outgoing).await, "one");
    laptop.delivered(one).await;

    // The phone writes a note the laptop never gets.
    let laptop_offline = laptop.stop().await;
    phone.send_text(notes, "from the phone").await;
    let phone_offline = phone.stop().await;
    assert_eq!(phone_offline.sql("DELETE FROM outbox"), 1);

    // The laptop writes one the phone cannot store, so it stays queued for the phone.
    let mut laptop = laptop_offline.start_reconciling_every(RARE_ROUNDS);
    laptop.ready().await;
    laptop.send_text(notes, "from the laptop").await;
    let laptop_offline = laptop.stop().await;
    phone_offline.refuse_to_store("from the laptop", None);

    let mut phone = phone_offline.start_reconciling_every(RARE_ROUNDS);
    phone.ready().await;
    tokio::time::sleep(STARTUP_ROUND_FAILED).await;
    let mut laptop = laptop_offline.start_reconciling_every(RARE_ROUNDS);
    laptop
        .wait_texts(notes, &["one", "from the phone", "from the laptop"])
        .await;
    drop(phone);
}

/// Notes written in a burst share no timestamp, so every device shows them in writing order
/// (a tie would fall back to each device's own arrival order).
#[tokio::test(flavor = "multi_thread")]
async fn notes_written_in_a_burst_keep_their_order_everywhere() {
    const BURST: usize = 20;
    let (mut laptop, mut phone, notes) = linked_pair("burst", None).await;
    let written: Vec<String> = (0..BURST).map(|n| format!("note {n}")).collect();
    for text in &written {
        laptop.send_text(notes, text).await;
    }
    assert_eq!(
        laptop.sql_number("SELECT count(DISTINCT sent_at_ms) FROM messages"),
        BURST as i64,
        "every note has its own timestamp"
    );
    let expected: Vec<&str> = written.iter().map(String::as_str).collect();
    phone.wait_texts(notes, &expected).await;
}

/// The laptop has an envelope the phone keeps refusing (`TryLater`), and a note whose envelope
/// got lost. The refused envelope must not stop the consistency check for good: once it was
/// refused a few times, the round runs and the lost note reaches the phone, although the
/// repair carries the unstorable note too (one bad item must not keep its chunk out).
#[tokio::test(flavor = "multi_thread")]
async fn the_check_runs_past_an_envelope_the_other_device_keeps_refusing() {
    let (mut laptop, phone, notes) = linked_pair("refused-check", None).await;
    let phone_offline = phone.stop().await;
    phone_offline.refuse_to_store("poison", None);
    // The lowest id: it comes first in the repair, ahead of the note that must get through.
    laptop.send(Command::SendText {
        conversation: ConversationId::Direct(notes),
        text: "poison".into(),
        id: Some([0; 16]),
    });
    laptop.message_added(Direction::Outgoing).await;
    let lost = laptop.send_text(notes, "lost on the way").await;
    let laptop_offline = laptop.stop().await;
    let lost_hex: String = lost.iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(
        laptop_offline.sql(&format!(
            "DELETE FROM outbox WHERE hex(envelope_id) = upper('{lost_hex}')"
        )),
        1,
        "the note's transcript"
    );

    let _laptop = laptop_offline.start();
    let mut phone = phone_offline.start();
    phone.wait_texts(notes, &["lost on the way"]).await;
}
