//! Disappearing messages (SPEC.md §6.8): in a 1:1 chat the shorter of both sides' wishes applies
//! and prunes older messages, a default covers chats without a choice (and reaches new contacts),
//! Notes keep everything by default, a linked device gets every wish, and in groups only admins
//! change it.

mod common;

use brumm_core::api::{
    Command, ConversationId, Direction, Event, MessageView, Retention, RetentionView,
};
use common::{TestNode, texts};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const ONE_DAY: Retention = Retention::PRESETS[0];
const ONE_WEEK: Retention = Retention::PRESETS[1];
const ONE_MONTH: Retention = Retention::PRESETS[3];
const ONE_YEAR: Retention = Retention::PRESETS[5];

fn set(conversation: ConversationId, retention: Retention) -> Command {
    Command::SetRetention {
        conversation,
        retention: Some(retention),
    }
}

/// The whole stored chat and its retention.
async fn chat(
    node: &mut TestNode,
    conversation: ConversationId,
) -> (Vec<MessageView>, RetentionView) {
    node.send(Command::LoadConversation {
        conversation,
        limit: None,
    });
    node.expect(|event| match event {
        Event::Conversation {
            conversation: loaded,
            messages,
            retention,
            ..
        } if *loaded == conversation => Some((messages.clone(), *retention)),
        _ => None,
    })
    .await
}

/// Waits until the chat's outcome is `effective`, decided by the contact's wish or ours.
async fn decided(
    node: &mut TestNode,
    conversation: ConversationId,
    effective: Retention,
    by_them: bool,
) -> RetentionView {
    node.expect(|event| match event {
        Event::RetentionChanged {
            conversation: changed,
            retention,
        } if *changed == conversation
            && retention.effective == effective
            && retention.by_them == by_them =>
        {
            Some(*retention)
        }
        _ => None,
    })
    .await
}

async fn pair(name: &str) -> (TestNode, TestNode, [u8; 32], [u8; 32]) {
    let mut alice = TestNode::spawn(&format!("{name}-alice"));
    let mut bob = TestNode::spawn(&format!("{name}-bob"));
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    (alice, bob, alice_key, bob_key)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_shorter_wish_applies_to_both_sides_and_prunes() {
    let (mut alice, mut bob, alice_key, bob_key) = pair("retention-shorter").await;
    let (with_bob, with_alice) = (
        ConversationId::Direct(bob_key),
        ConversationId::Direct(alice_key),
    );
    let initial = chat(&mut alice, with_bob).await.1;
    assert_eq!(
        (initial.effective, initial.by_them),
        (Retention::DEFAULT, false)
    );
    assert_eq!(
        chat(&mut alice, ConversationId::Direct(alice_key))
            .await
            .1
            .effective,
        Retention::Forever,
        "Notes keep everything by default"
    );

    for text in ["old", "new"] {
        let id = alice.send_text(bob_key, text).await;
        assert_eq!(bob.received_text().await, text);
        alice.delivered(id).await;
    }
    // Bob's copy of "old" is three days old.
    let stopped = bob.stop().await;
    stopped.sql(&format!(
        "UPDATE messages SET sent_at_ms = sent_at_ms - {} WHERE sent_at_ms = (SELECT MIN(sent_at_ms) FROM messages)",
        3 * DAY_MS
    ));
    let mut bob = stopped.start();
    bob.ready().await;

    // Alice wants one day: it is shorter than Bob's default, so it applies on both sides.
    alice.send(set(with_bob, ONE_DAY));
    decided(&mut alice, with_bob, ONE_DAY, false).await;
    let view = decided(&mut bob, with_alice, ONE_DAY, true).await;
    assert_eq!((view.mine, view.theirs), (None, Some(ONE_DAY)));
    let (messages, _) = chat(&mut bob, with_alice).await;
    let chat_texts: Vec<MessageView> = messages.iter().filter(|m| !m.system).cloned().collect();
    assert_eq!(texts(&chat_texts), ["new"]);
    let line = messages.last().expect("the retention line");
    assert!(line.system && line.direction == Direction::Incoming);
    assert_eq!(line.retention, Some(ONE_DAY));

    // Bob asking for longer changes nothing: the shorter wish still wins.
    bob.send(set(with_alice, Retention::Forever));
    alice
        .expect(|event| match event {
            Event::RetentionChanged { retention, .. } => {
                (retention.theirs == Some(Retention::Forever)).then_some(())
            }
            _ => None,
        })
        .await;
    assert_eq!(chat(&mut alice, with_bob).await.1.effective, ONE_DAY);
    assert_eq!(chat(&mut bob, with_alice).await.1.effective, ONE_DAY);

    // Alice lengthens hers: now hers is still the shorter one, at one month.
    alice.send(set(with_bob, ONE_MONTH));
    decided(&mut alice, with_bob, ONE_MONTH, false).await;
    decided(&mut bob, with_alice, ONE_MONTH, true).await;

    // Bob shortens his below hers: his decides, on both sides.
    bob.send(set(with_alice, ONE_WEEK));
    decided(&mut bob, with_alice, ONE_WEEK, false).await;
    decided(&mut alice, with_bob, ONE_WEEK, true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_default_covers_chats_without_a_choice_and_reaches_new_contacts() {
    let (mut alice, mut bob, alice_key, bob_key) = pair("retention-default").await;
    let (with_bob, with_alice, notes) = (
        ConversationId::Direct(bob_key),
        ConversationId::Direct(alice_key),
        ConversationId::Direct(alice_key),
    );
    alice.send(Command::SetDefaultRetention { retention: ONE_DAY });
    alice
        .expect(|event| matches!(event, Event::DefaultRetention(ONE_DAY)).then_some(()))
        .await;
    decided(&mut alice, with_bob, ONE_DAY, false).await;
    decided(&mut bob, with_alice, ONE_DAY, true).await;
    assert_eq!(
        chat(&mut alice, notes).await.1.effective,
        Retention::Forever,
        "the default is for 1:1 chats, not Notes"
    );

    // A choice for this chat replaces the default, but Bob's standard default is shorter.
    alice.send(set(with_bob, ONE_YEAR));
    decided(&mut alice, with_bob, Retention::DEFAULT, true).await;
    decided(&mut bob, with_alice, Retention::DEFAULT, false).await;

    // A new contact hears Alice's default right away.
    let mut carol = TestNode::spawn("retention-default-carol");
    let carol_key = carol.create_identity("Carol").await;
    alice.befriend(&mut carol).await;
    decided(&mut carol, ConversationId::Direct(alice_key), ONE_DAY, true).await;
    assert_eq!(
        chat(&mut alice, ConversationId::Direct(carol_key))
            .await
            .1
            .effective,
        ONE_DAY
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_gets_every_wish() {
    let (mut alice, bob, alice_key, bob_key) = pair("retention-link").await;
    let (with_bob, with_alice) = (
        ConversationId::Direct(bob_key),
        ConversationId::Direct(alice_key),
    );
    alice.send(Command::SetDefaultRetention {
        retention: ONE_YEAR,
    });
    alice.send(set(with_bob, Retention::Forever));
    bob.send(set(with_alice, ONE_MONTH));
    decided(&mut alice, with_bob, ONE_MONTH, true).await;

    let mut laptop = TestNode::spawn("retention-link-laptop");
    alice.link(&mut laptop, 2).await;
    laptop
        .expect(|event| matches!(event, Event::DefaultRetention(ONE_YEAR)).then_some(()))
        .await;
    let view = decided(&mut laptop, with_bob, ONE_MONTH, true).await;
    assert_eq!(view.mine, Some(Retention::Forever));
}

#[tokio::test(flavor = "multi_thread")]
async fn only_admins_change_a_groups_setting() {
    let mut alice = TestNode::spawn("retention-group-alice");
    let mut bob = TestNode::spawn("retention-group-bob");
    alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    let group = alice.create_group("Hikers", false, vec![bob_key]).await;
    bob.join_group(group).await;
    alice.group_members(group, 2).await;
    let conversation = ConversationId::Group(group);

    bob.send(set(conversation, ONE_WEEK));
    bob.expect_error().await;

    alice.send(set(conversation, ONE_WEEK));
    decided(&mut alice, conversation, ONE_WEEK, false).await;
    decided(&mut bob, conversation, ONE_WEEK, false).await;
    bob.expect(|event| match event {
        Event::MessageAdded(line)
            if line.system && line.text == "Alice set messages to disappear after 1 week" =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    assert_eq!(chat(&mut bob, conversation).await.1.effective, ONE_WEEK);
}
