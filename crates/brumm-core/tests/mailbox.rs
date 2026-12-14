//! Offline delivery through a (local, in-memory) Nostr relay: sender and recipient are never
//! online at the same time, yet the message arrives and the sender later learns it was delivered.

mod common;

use brumm_core::{
    api::{Command, DeliveryStatus, Direction, Event},
    crypto::Sealed,
    mailbox::{self, Mailbox},
};
use common::{TestNode, local_relay};

#[tokio::test(flavor = "multi_thread")]
async fn never_online_together() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("mailbox-alice", relays.clone());
    let mut bob = TestNode::spawn_with("mailbox-bob", relays);
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;

    // Bob goes offline; Alice's message lands in his mailbox; then Alice goes offline too.
    let bob_offline = bob.stop().await;
    let sent = alice.send_text(bob_key, "waiting for you on nostr").await;
    alice.status(sent, DeliveryStatus::Sent).await;
    let alice_offline = alice.stop().await;

    // Bob comes back alone and reads it from the relay.
    let mut bob = bob_offline.start();
    bob.ready().await;
    assert_eq!(bob.received_text().await, "waiting for you on nostr");

    // Bob replies while Alice is still offline, then leaves.
    let reply = bob.send_text(alice_key, "got it!").await;
    bob.status(reply, DeliveryStatus::Sent).await;
    let _bob_offline = bob.stop().await;

    // Alice comes back alone: she gets Bob's reply and the receipt for her message.
    let mut alice = alice_offline.start();
    alice.ready().await;
    assert_eq!(alice.received_text().await, "got it!");
    alice.delivered(sent).await;
}

/// Waits until our Hello for `inviter` sits in its mailbox.
async fn hello_posted(node: &mut TestNode, inviter: brumm_core::identity::UserKey) {
    node.expect(|event| match event {
        Event::PendingContacts(pending) => pending
            .iter()
            .any(|contact| contact.user_key == inviter && contact.posted)
            .then_some(()),
        _ => None,
    })
    .await;
}

/// The inviter is offline when its invite is accepted: the Hello waits in its mailbox, and its
/// answer reaches the invitee once the inviter is back.
#[tokio::test(flavor = "multi_thread")]
async fn invite_accepted_while_the_inviter_is_offline() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("hello-alice", relays.clone());
    let mut bob = TestNode::spawn_with("hello-bob", relays);
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    let alice_offline = alice.stop().await;

    bob.send(Command::AcceptInvite { link });
    hello_posted(&mut bob, alice_key).await;

    let mut alice = alice_offline.start();
    assert_eq!(alice.contact_added().await.user_key, bob_key);
    assert_eq!(bob.contact_added().await.user_key, alice_key);
    bob.expect(|event| {
        matches!(event, Event::PendingContacts(pending) if pending.is_empty()).then_some(())
    })
    .await;

    let to_alice = bob.send_text(alice_key, "found you").await;
    assert_eq!(alice.received_text().await, "found you");
    bob.delivered(to_alice).await;
    let to_bob = alice.send_text(bob_key, "hi bob").await;
    assert_eq!(bob.received_text().await, "hi bob");
    alice.delivered(to_bob).await;
}

/// Neither side is online at the same time: Hello and answer both go by mailbox, and Bob's
/// pending accept survives his restart.
#[tokio::test(flavor = "multi_thread")]
async fn invite_completes_without_both_online() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("hello2-alice", relays.clone());
    let mut bob = TestNode::spawn_with("hello2-bob", relays);
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    let alice_offline = alice.stop().await;

    bob.send(Command::AcceptInvite { link });
    hello_posted(&mut bob, alice_key).await;
    let bob_offline = bob.stop().await;

    let mut alice = alice_offline.start();
    assert_eq!(alice.contact_added().await.user_key, bob_key);
    let hi = alice.send_text(bob_key, "welcome").await;
    alice.status(hi, DeliveryStatus::Sent).await;
    let alice_offline = alice.stop().await;

    let mut bob = bob_offline.start();
    assert_eq!(bob.contact_added().await.user_key, alice_key);
    assert_eq!(bob.received_text().await, "welcome");
    let _bob_offline = bob.stop().await;

    let mut alice = alice_offline.start();
    alice.delivered(hi).await;
}

/// A text far over one relay event goes as letter parts and is reassembled by the offline reader.
#[tokio::test(flavor = "multi_thread")]
async fn a_long_text_reaches_an_offline_contact_in_parts() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("parts-alice", relays.clone());
    let mut bob = TestNode::spawn_with("parts-bob", relays);
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;

    let bob_offline = bob.stop().await;
    let line = "## Route\nA line of a long markdown document about a route.\n\n";
    let long = line.repeat(50 * 1024 / line.len()).trim_end().to_owned();
    assert!(long.len() > 40 * 1024 && long.len() <= brumm_core::wire::MAX_TEXT_BYTES);
    let sent = alice.send_text(bob_key, &long).await;
    alice.status(sent, DeliveryStatus::Sent).await;
    let _alice_offline = alice.stop().await;

    let mut bob = bob_offline.start();
    bob.ready().await;
    assert_eq!(bob.received_text().await, long);
}

/// Notes written on one device reach a linked device that was offline, through the relay alone:
/// the writer is gone again before the other device starts (desktop → phone, both directions).
#[tokio::test(flavor = "multi_thread")]
async fn notes_reach_an_offline_own_device_through_the_relay() {
    let (_relay, relays) = local_relay().await;
    let mut laptop = TestNode::spawn_with("notes-relay-laptop", relays.clone());
    let notes = laptop.create_identity("Alice").await;
    let mut phone = TestNode::spawn_with("notes-relay-phone", relays);
    laptop.link(&mut phone, 2).await;

    let phone_offline = phone.stop().await;
    laptop.send_text(notes, "from the laptop").await;
    let _laptop_offline = laptop.stop().await;

    let mut phone = phone_offline.start();
    phone.ready().await;
    phone.wait_texts(notes, &["from the laptop"]).await;
}

/// Quitting right after sending must not strand the message: the shutdown drain posts it to the
/// relay although the direct attempt has not failed yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_message_sent_just_before_quitting_still_reaches_the_offline_contact() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("quit-alice", relays.clone());
    let mut bob = TestNode::spawn_with("quit-bob", relays);
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let link = alice.create_invite().await;
    bob.send(Command::AcceptInvite { link });
    bob.contact_added().await;
    alice.contact_added().await;

    let bob_offline = bob.stop().await;
    alice.send_text(bob_key, "sent on the way out").await;
    let _alice_offline = alice.stop().await;

    let mut bob = bob_offline.start();
    bob.ready().await;
    assert_eq!(bob.received_text().await, "sent on the way out");
}

/// Going to the background hands what is not delivered yet to the relays at once, also the
/// copy for our own offline device: a phone suspended before its direct attempt failed (that
/// takes a connect timeout) would otherwise keep it until it is opened again.
#[tokio::test(flavor = "multi_thread")]
async fn going_to_the_background_hands_undelivered_copies_to_the_relays() {
    /// Shorter than the direct attempt's connect timeout.
    const SUSPENDED_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
    let (_relay, relays) = local_relay().await;
    let mut phone = TestNode::spawn_with("background-phone", relays.clone());
    let notes = phone.create_identity("Alice").await;
    let mut laptop = TestNode::spawn_with("background-laptop", relays);
    phone.link(&mut laptop, 2).await;
    let laptop_offline = laptop.stop().await;

    phone.send_text(notes, "written just before locking the phone").await;
    phone.send(Command::Background);
    tokio::time::sleep(SUSPENDED_AFTER).await;
    phone.freeze();

    let mut laptop = laptop_offline.start();
    assert_eq!(
        laptop.message_added(Direction::Outgoing).await,
        "written just before locking the phone"
    );
}

/// Notes tick like every chat: ✓ once the relay holds it for the other device, ✓✓ once that
/// device has it. A single device has nobody to wait for.
#[tokio::test(flavor = "multi_thread")]
async fn notes_show_sent_then_delivered_like_any_chat() {
    let (_relay, relays) = local_relay().await;
    let mut laptop = TestNode::spawn_with("notes-ticks-laptop", relays.clone());
    let notes = laptop.create_identity("Alice").await;
    let alone = laptop.send_text(notes, "only device").await;
    let stored = laptop.conversation(notes).await;
    assert_eq!(stored[0].id, alone);
    assert_eq!(stored[0].status, DeliveryStatus::Delivered);

    let mut phone = TestNode::spawn_with("notes-ticks-phone", relays);
    laptop.link(&mut phone, 2).await;
    let phone_offline = phone.stop().await;
    let note = laptop.send_text(notes, "wait for the phone").await;
    laptop.status(note, DeliveryStatus::Sent).await;

    let mut phone = phone_offline.start();
    phone.ready().await;
    laptop.delivered(note).await;
}

/// A mailbox started while its relay is unreachable (no network at launch) still hears letters
/// once the relay comes up: nostr-sdk drops a subscription it could not send, so the mailbox
/// has to subscribe again itself.
#[tokio::test(flavor = "multi_thread")]
async fn an_inbox_started_offline_receives_once_the_relay_is_up() {
    /// The reader's relay reconnect and the keeper's check both have to pass.
    const ARRIVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let relays = vec![format!("ws://127.0.0.1:{port}")];
    let reader_secret = [23; 32];
    let (letters_tx, mut letters) = tokio::sync::mpsc::channel(4);
    let (group_tx, _group_letters) = tokio::sync::mpsc::channel(4);
    let _reader = Mailbox::start(&reader_secret, &relays, None, letters_tx, group_tx)
        .await
        .unwrap();

    let relay = nostr_sdk::prelude::LocalRelayBuilder::default()
        .addr(std::net::Ipv4Addr::LOCALHOST.into())
        .port(port)
        .build();
    relay.run().await.unwrap();
    let (writer_tx, _writer_letters) = tokio::sync::mpsc::channel(4);
    let (writer_group_tx, _writer_group) = tokio::sync::mpsc::channel(4);
    let writer = Mailbox::start(&[24; 32], &relays, None, writer_tx, writer_group_tx)
        .await
        .unwrap();
    let to = mailbox::address(&reader_secret, relays.clone());
    let from = iroh::SecretKey::generate().public();
    let sealed = Sealed {
        message_type: 1,
        ciphertext: vec![9; 64],
    };
    writer.post(&to, from, sealed.clone()).await.unwrap();
    let delivery = tokio::time::timeout(ARRIVAL_TIMEOUT, letters.recv())
        .await
        .expect("letter once the relay is up")
        .expect("open channel");
    assert_eq!((delivery.from, delivery.sealed), (from, sealed));
}

/// New group tags (a new epoch) replace the old filter: letters under the new tag arrive.
/// nostr-sdk refuses a subscription id it already knows instead of replacing its filter.
#[tokio::test(flavor = "multi_thread")]
async fn changed_group_tags_hear_the_new_tag() {
    const ARRIVAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
    let (_relay, relays) = local_relay().await;
    let (letters_tx, _letters) = tokio::sync::mpsc::channel(4);
    let (group_tx, mut group_letters) = tokio::sync::mpsc::channel(4);
    let reader = Mailbox::start(&[25; 32], &relays, None, letters_tx, group_tx)
        .await
        .unwrap();
    let old_epoch = nostr_sdk::prelude::Keys::generate();
    let new_epoch = nostr_sdk::prelude::Keys::generate();
    reader.set_group_tags(vec![old_epoch], None).await.unwrap();
    reader
        .set_group_tags(vec![new_epoch.clone()], None)
        .await
        .unwrap();

    let (writer_tx, _writer_letters) = tokio::sync::mpsc::channel(4);
    let (writer_group_tx, _writer_group) = tokio::sync::mpsc::channel(4);
    let writer = Mailbox::start(&[26; 32], &relays, None, writer_tx, writer_group_tx)
        .await
        .unwrap();
    let unit = b"a unit of the new epoch".to_vec();
    writer.post_group(&new_epoch, &unit, &[]).await.unwrap();
    let letter = tokio::time::timeout(ARRIVAL_TIMEOUT, group_letters.recv())
        .await
        .expect("group letter under the new tag")
        .expect("open channel");
    assert_eq!(letter.unit, unit);
}

/// A reconnect (what a browser tab does when it comes back) keeps the inbox subscription alive:
/// a letter posted afterwards still arrives.
#[tokio::test(flavor = "multi_thread")]
async fn inbox_still_receives_after_a_reconnect() {
    let (_relay, relays) = local_relay().await;
    let reader_secret = [21; 32];
    let (letters_tx, mut letters) = tokio::sync::mpsc::channel(4);
    let (group_tx, _group_letters) = tokio::sync::mpsc::channel(4);
    let reader = Mailbox::start(&reader_secret, &relays, None, letters_tx, group_tx)
        .await
        .unwrap();
    reader.reconnect(None).await.unwrap();

    let (writer_tx, _writer_letters) = tokio::sync::mpsc::channel(4);
    let (writer_group_tx, _writer_group) = tokio::sync::mpsc::channel(4);
    let writer = Mailbox::start(&[22; 32], &relays, None, writer_tx, writer_group_tx)
        .await
        .unwrap();
    let to = mailbox::address(&reader_secret, relays.clone());
    let from = iroh::SecretKey::generate().public();
    let sealed = Sealed {
        message_type: 1,
        ciphertext: vec![7; 60 * 1024],
    };
    writer.post(&to, from, sealed.clone()).await.unwrap();
    let delivery = tokio::time::timeout(std::time::Duration::from_secs(10), letters.recv())
        .await
        .expect("letter after reconnect")
        .expect("open channel");
    assert_eq!((delivery.from, delivery.sealed), (from, sealed));
}
