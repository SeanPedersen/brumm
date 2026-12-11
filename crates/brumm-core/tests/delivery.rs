//! Delivery stays robust when a receiver or a relay misbehaves: an envelope the receiver keeps
//! refusing does not hold up the ones behind it, a letter the receiver failed to store is stored
//! later without the sender's help, and a rate-limiting relay still carries a letter larger than
//! its burst allowance.
//!
//! Receiver failures are simulated with a trigger in the stopped node's database
//! (`Stopped::refuse_to_store`). The local relay limits every connection to 60 events a minute
//! (nostr-sdk's `LocalRelay` default), like public relays do.

mod common;

use std::time::Duration;

use brumm_core::api::{Command, ConversationId};
use common::{TestNode, local_relay};

/// How long the receiver fails to store the letter in the relay-only test.
const LOCAL_FAILURE: Duration = Duration::from_secs(6);
/// More than the relay's burst of 60 events, below the mailbox limit (64 parts of 24 KiB).
const LARGE_FILE_BYTES: usize = 1_520_000;
/// Anything this large is the file above (no other message comes close).
const LARGE_BODY_SQL: &str = "length(body) > 1000000";

/// Alice and Bob, contacts of each other.
async fn contacts(
    name: &str,
    relays: Option<Vec<String>>,
) -> (TestNode, TestNode, [u8; 32], [u8; 32]) {
    let spawn = |who: &str| match &relays {
        Some(relays) => TestNode::spawn_with(&format!("{name}-{who}"), relays.clone()),
        None => TestNode::spawn(&format!("{name}-{who}")),
    };
    let mut alice = spawn("alice");
    let mut bob = spawn("bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;
    (alice, bob, alice_key, bob_key)
}

/// Two envelopes Bob can never store take both delivery slots; the third must still arrive.
#[tokio::test(flavor = "multi_thread")]
async fn envelopes_a_device_keeps_refusing_do_not_hold_up_the_rest() {
    let (mut alice, bob, alice_key, bob_key) = contacts("refused-head", None).await;
    let bob_offline = bob.stop().await;
    bob_offline.refuse_to_store("poison", None);
    alice.send_text(bob_key, "poison one").await;
    alice.send_text(bob_key, "poison two").await;
    let fine = alice.send_text(bob_key, "fine").await;

    let mut bob = bob_offline.start();
    assert_eq!(bob.received_text().await, "fine");
    alice.delivered(fine).await;
    let _ = alice_key;
}

/// Bob gets the letter only from the relay (Alice is never online with him) and fails to store
/// it at first. He must store it on his own once he can, and confirm it to Alice.
#[tokio::test(flavor = "multi_thread")]
async fn a_letter_the_receiver_failed_to_store_is_stored_later_without_the_sender() {
    let (_relay, relays) = local_relay().await;
    let (mut alice, bob, _, bob_key) = contacts("refused-letter", Some(relays)).await;
    let bob_offline = bob.stop().await;
    let text = "stored when the disk had room again";
    let sent = alice.send_text(bob_key, text).await;
    alice
        .wait_sql("SELECT count(*) FROM outbox WHERE mailboxed = 1", 1)
        .await;
    let alice_offline = alice.stop().await;

    bob_offline.refuse_to_store(
        text,
        Some(common::now_ms() + LOCAL_FAILURE.as_millis() as u64),
    );
    let mut bob = bob_offline.start();
    assert_eq!(bob.received_text().await, text);

    // His receipt went to Alice's mailbox: she sees the message delivered when she is back.
    let bob_receipt_posted = "SELECT count(*) = 0 FROM outbox";
    bob.wait_sql(bob_receipt_posted, 1).await;
    let mut alice = alice_offline.start();
    alice.delivered(sent).await;
}

/// A file of more parts than the relay accepts in one burst: posting must slow down to the
/// relay's pace instead of failing on the same part again and again.
#[tokio::test(flavor = "multi_thread")]
async fn a_file_larger_than_the_relays_burst_still_reaches_an_offline_contact() {
    let (_relay, relays) = local_relay().await;
    let (alice, bob, _, bob_key) = contacts("throttled-file", Some(relays)).await;
    let bob_offline = bob.stop().await;
    alice.send(Command::SendFile {
        conversation: ConversationId::Direct(bob_key),
        name: "big.bin".into(),
        data: vec![7; LARGE_FILE_BYTES],
        id: None,
    });
    alice
        .wait_sql(
            "SELECT count(*) FROM outbox WHERE mailboxed = 1 AND length(sealed) > 1000000",
            1,
        )
        .await;
    let _alice_offline = alice.stop().await;

    let bob = bob_offline.start();
    bob.wait_sql(
        &format!("SELECT count(*) FROM messages WHERE {LARGE_BODY_SQL}"),
        1,
    )
    .await;
}

/// Many notes for an offline own device: more posts than run at once, more events than the
/// relay's burst. Every one must reach the relay and then the device.
#[tokio::test(flavor = "multi_thread")]
async fn a_backlog_for_an_offline_device_all_reaches_its_mailbox() {
    const BACKLOG: usize = 40;
    let (_relay, relays) = local_relay().await;
    let mut laptop = TestNode::spawn_with("backlog-laptop", relays.clone());
    let notes = laptop.create_identity("Alice").await;
    let mut phone = TestNode::spawn_with("backlog-phone", relays);
    laptop.link(&mut phone, 2).await;

    let phone_offline = phone.stop().await;
    let written: Vec<String> = (0..BACKLOG).map(|n| format!("note {n}")).collect();
    for text in &written {
        laptop.send_text(notes, text).await;
    }
    laptop
        .wait_sql(
            &format!("SELECT count(*) >= {BACKLOG} AND min(mailboxed) = 1 FROM outbox"),
            1,
        )
        .await;
    let _laptop_offline = laptop.stop().await;

    let mut phone = phone_offline.start();
    let expected: Vec<&str> = written.iter().map(String::as_str).collect();
    phone.wait_texts(notes, &expected).await;
}
