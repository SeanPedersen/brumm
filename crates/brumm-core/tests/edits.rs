//! Editing sent messages: the new text reaches the contact and our other devices, the ticks
//! restart until the edit is delivered, an offline contact gets it through the mailbox, and
//! nobody can edit a message they did not write.

mod common;

use brumm_core::api::{Command, ConversationId, DeliveryStatus, Direction, Event};
use common::{TestNode, local_relay};

fn edit(contact: [u8; 32], id: [u8; 16], text: &str) -> Command {
    Command::EditMessage {
        conversation: ConversationId::Direct(contact),
        id,
        text: text.into(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_reaches_the_contact_and_the_ticks_restart() {
    let mut alice = TestNode::spawn("edit-alice");
    let mut bob = TestNode::spawn("edit-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;

    let id = alice.send_text(bob_key, "helo").await;
    assert_eq!(bob.received_text().await, "helo");
    alice.delivered(id).await;

    alice.send(edit(bob_key, id, "hello"));
    alice.status(id, DeliveryStatus::Pending).await;
    alice.delivered(id).await;
    bob.expect(|event| match event {
        Event::MessageEdited { text, .. } if text == "hello" => Some(()),
        _ => None,
    })
    .await;

    for (node, contact) in [(&mut alice, bob_key), (&mut bob, alice_key)] {
        let messages = node.conversation(contact).await;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "hello");
        assert!(messages[0].edited);
    }

    // Bob did not write it, so he cannot edit it.
    bob.send(edit(alice_key, id, "mine now"));
    bob.expect_error().await;
    // Same text: nothing is sent and nothing is marked edited again.
    alice.send(edit(bob_key, id, "hello"));
    alice.send(edit(bob_key, id, "hello there"));
    bob.expect(|event| match event {
        Event::MessageEdited { text, .. } if text == "hello there" => Some(()),
        _ => None,
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_offline_contact_gets_the_original_and_the_edit_through_the_mailbox() {
    let (_relay, relays) = local_relay().await;
    let mut alice = TestNode::spawn_with("edit-mail-alice", relays.clone());
    let mut bob = TestNode::spawn_with("edit-mail-bob", relays);
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;

    let bob_offline = bob.stop().await;
    let id = alice.send_text(bob_key, "see you at 5").await;
    alice.status(id, DeliveryStatus::Sent).await;
    alice.send(edit(bob_key, id, "see you at 6"));
    alice.status(id, DeliveryStatus::Pending).await;
    alice.status(id, DeliveryStatus::Sent).await;
    let _alice_offline = alice.stop().await;

    let mut bob = bob_offline.start();
    bob.ready().await;
    bob.wait_texts(alice_key, &["see you at 6"]).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_syncs_to_our_other_devices_and_notes() {
    let mut laptop = TestNode::spawn("edit-laptop");
    let alice_key = laptop.create_identity("Alice").await;
    let mut phone = TestNode::spawn("edit-phone");
    laptop.link(&mut phone, 2).await;

    // Notes: the other device gets the edit, and the tick waits for it.
    let note = laptop.send_text(alice_key, "buy milk").await;
    assert_eq!(phone.message_added(Direction::Outgoing).await, "buy milk");
    laptop.delivered(note).await;
    phone.send(edit(alice_key, note, "buy oat milk"));
    phone.status(note, DeliveryStatus::Pending).await;
    phone.delivered(note).await;
    laptop
        .expect(|event| match event {
            Event::MessageEdited { text, .. } if text == "buy oat milk" => Some(()),
            _ => None,
        })
        .await;
    assert!(laptop.conversation(alice_key).await[0].edited);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_quotes_the_live_original_in_both_directions() {
    use brumm_core::api::ReplyState;
    let mut alice = TestNode::spawn("reply-alice");
    let mut bob = TestNode::spawn("reply-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;

    let question = alice.send_text(bob_key, "lunch at noon?").await;
    assert_eq!(bob.received_text().await, "lunch at noon?");
    alice.delivered(question).await;

    // Bob answers Alice's message; Alice answers her own reply target again via Bob's answer.
    bob.send(Command::SendReply {
        conversation: ConversationId::Direct(alice_key),
        text: "sure".into(),
        reply_to: question,
    });
    assert_eq!(alice.received_text().await, "sure");
    let seen = alice.conversation(bob_key).await;
    let reply = seen[1].reply.as_ref().expect("quote");
    assert_eq!((reply.id, reply.state), (question, ReplyState::Live));
    assert_eq!(
        (reply.author.as_str(), reply.text.as_str()),
        ("You", "lunch at noon?")
    );
    let on_bob = bob.conversation(alice_key).await;
    assert_eq!(on_bob[1].reply.as_ref().expect("quote").author, "Alice");

    // The quote follows an edit of the original.
    alice.send(edit(bob_key, question, "lunch at one?"));
    bob.expect(|event| matches!(event, Event::MessageEdited { .. }).then_some(()))
        .await;
    assert_eq!(
        bob.conversation(alice_key).await[1]
            .reply
            .as_ref()
            .unwrap()
            .text,
        "lunch at one?"
    );

    // Deleted for everyone: the quote says so and keeps no text.
    alice.send(Command::DeleteMessages {
        conversation: ConversationId::Direct(bob_key),
        ids: vec![question],
        for_everyone: true,
    });
    bob.expect(|event| matches!(event, Event::MessagesDeleted { .. }).then_some(()))
        .await;
    let gone = bob.conversation(alice_key).await;
    let quote = gone[0].reply.as_ref().expect("the reply stays");
    assert_eq!(
        (quote.state, quote.text.as_str()),
        (ReplyState::Deleted, "")
    );

    // A reply to a message that is gone is refused.
    bob.send(Command::SendReply {
        conversation: ConversationId::Direct(alice_key),
        text: "too late".into(),
        reply_to: question,
    });
    bob.expect_error().await;
}
