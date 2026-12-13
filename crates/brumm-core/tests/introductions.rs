//! Contact cards (SPEC.md §5.2): Alice shares Bob with Carol, Carol asks Bob, Bob accepts or
//! declines. Over direct connections, and offline: the card and the request wait in mailboxes.

mod common;

use brumm_core::{
    api::{Command, ConversationId, DeliveryStatus, Event},
    identity::UserKey,
    wire::MessageId,
};
use common::{TestNode, local_relay};

/// The id of the contact card for `subject` that arrives in `node`'s chats.
async fn card_received(node: &mut TestNode, subject: UserKey) -> MessageId {
    node.expect(|event| match event {
        Event::MessageAdded(view)
            if view
                .contact
                .as_ref()
                .is_some_and(|card| card.user_key == subject) =>
        {
            Some(view.id)
        }
        _ => None,
    })
    .await
}

async fn request_shown(node: &mut TestNode, from: UserKey, introducer: &str) {
    node.expect(|event| match event {
        Event::ContactRequests(requests) => requests
            .iter()
            .any(|request| request.user_key == from && request.introducer_name == introducer)
            .then_some(()),
        _ => None,
    })
    .await;
}

async fn became_contact(node: &mut TestNode, user: UserKey) {
    node.expect(|event| match event {
        Event::ContactAdded(contact) if contact.user_key == user => Some(()),
        _ => None,
    })
    .await;
}

struct Trio {
    alice: TestNode,
    bob: TestNode,
    carol: TestNode,
    alice_key: UserKey,
    bob_key: UserKey,
    carol_key: UserKey,
}

/// Alice knows Bob and Carol, who do not know each other; Alice shares Bob with Carol.
async fn introduce(name: &str, relays: Vec<String>) -> (Trio, MessageId) {
    let mut alice = TestNode::spawn_with(&format!("{name}-alice"), relays.clone());
    let mut bob = TestNode::spawn_with(&format!("{name}-bob"), relays.clone());
    let mut carol = TestNode::spawn_with(&format!("{name}-carol"), relays);
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let carol_key = carol.create_identity("Carol").await;
    alice.befriend(&mut bob).await;
    alice.befriend(&mut carol).await;
    alice.send(Command::ShareContact {
        conversation: ConversationId::Direct(carol_key),
        contact: bob_key,
    });
    let card = card_received(&mut carol, bob_key).await;
    let trio = Trio {
        alice,
        bob,
        carol,
        alice_key,
        bob_key,
        carol_key,
    };
    (trio, card)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shared_contact_becomes_a_contact_once_accepted() {
    let (relay, relays) = local_relay().await;
    let (mut trio, card) = introduce("intro", relays).await;
    trio.carol.send(Command::RequestContact {
        conversation: ConversationId::Direct(trio.alice_key),
        id: card,
    });
    request_shown(&mut trio.bob, trio.carol_key, "Alice").await;
    trio.bob.send(Command::AcceptContactRequest {
        user_key: trio.carol_key,
    });
    became_contact(&mut trio.carol, trio.bob_key).await;
    became_contact(&mut trio.bob, trio.carol_key).await;

    let hi = trio.carol.send_text(trio.bob_key, "thanks Alice!").await;
    trio.bob
        .wait_texts(trio.carol_key, &["thanks Alice!"])
        .await;
    trio.carol.delivered(hi).await;
    drop(relay);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_waits_in_the_mailbox_and_can_be_declined() {
    let (_relay, relays) = local_relay().await;
    let (mut trio, card) = introduce("intro-offline", relays).await;
    let bob_offline = trio.bob.stop().await;
    trio.carol.send(Command::RequestContact {
        conversation: ConversationId::Direct(trio.alice_key),
        id: card,
    });
    trio.carol
        .expect(|event| match event {
            Event::PendingContacts(pending) => pending
                .iter()
                .any(|contact| contact.request && contact.posted)
                .then_some(()),
            _ => None,
        })
        .await;

    let mut bob = bob_offline.start();
    request_shown(&mut bob, trio.carol_key, "Alice").await;
    bob.send(Command::DeclineContactRequest {
        user_key: trio.carol_key,
    });
    bob.expect(|event| {
        matches!(event, Event::ContactRequests(requests) if requests.is_empty()).then_some(())
    })
    .await;
    assert!(bob.conversation(trio.carol_key).await.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_card_works_only_for_whom_it_was_shared_with() {
    let (_relay, relays) = local_relay().await;
    let (mut trio, card) = introduce("intro-misuse", relays).await;
    // Alice cannot use her own card on Carol's behalf: it introduces Carol, not her.
    trio.alice.send(Command::RequestContact {
        conversation: ConversationId::Direct(trio.carol_key),
        id: card,
    });
    let error = trio.alice.expect_error().await;
    assert!(error.contains("not for you"), "unexpected error: {error}");
}

/// Carol is offline when Alice shares Bob: the card waits in Carol's mailbox like any message.
#[tokio::test(flavor = "multi_thread")]
async fn a_card_reaches_an_offline_recipient() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("card-offline-alice", relays.clone());
    let mut bob = TestNode::spawn_with("card-offline-bob", relays.clone());
    let mut carol = TestNode::spawn_with("card-offline-carol", relays);
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    let carol_key = carol.create_identity("Carol").await;
    alice.befriend(&mut bob).await;
    alice.befriend(&mut carol).await;
    let carol_offline = carol.stop().await;

    alice.send(Command::ShareContact {
        conversation: ConversationId::Direct(carol_key),
        contact: bob_key,
    });
    let card = card_received(&mut alice, bob_key).await;
    alice.status(card, DeliveryStatus::Sent).await;
    let _alice_offline = alice.stop().await;

    let mut carol = carol_offline.start();
    card_received(&mut carol, bob_key).await;
}
