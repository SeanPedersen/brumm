//! Disappearing messages (SPEC.md §6.8): a chat's setting reaches everyone in it and prunes what
//! it no longer keeps, Notes keep everything by default, a linked device gets the settings even
//! when their messages are gone, and in groups only admins change it.

mod common;

use brumm_core::api::{Command, ConversationId, Direction, Event, MessageView, Retention};
use common::{TestNode, texts};

const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const ONE_DAY: Retention = Retention::PRESETS[0];
const ONE_WEEK: Retention = Retention::PRESETS[1];
const ONE_YEAR: Retention = Retention::PRESETS[5];

fn set(conversation: ConversationId, retention: Retention) -> Command {
    Command::SetRetention {
        conversation,
        retention,
    }
}

/// The whole stored chat and its setting.
async fn chat(node: &mut TestNode, conversation: ConversationId) -> (Vec<MessageView>, Retention) {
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

async fn retention_changed(node: &mut TestNode, conversation: ConversationId, wanted: Retention) {
    node.expect(|event| match event {
        Event::RetentionChanged {
            conversation: changed,
            retention,
        } if *changed == conversation && *retention == wanted => Some(()),
        _ => None,
    })
    .await;
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_setting_reaches_the_contact_and_prunes_older_messages() {
    let mut alice = TestNode::spawn("retention-alice");
    let mut bob = TestNode::spawn("retention-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    let (with_bob, with_alice) = (
        ConversationId::Direct(bob_key),
        ConversationId::Direct(alice_key),
    );
    assert_eq!(chat(&mut alice, with_bob).await.1, Retention::DEFAULT);
    assert_eq!(
        chat(&mut alice, ConversationId::Direct(alice_key)).await.1,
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

    alice.send(set(with_bob, ONE_DAY));
    retention_changed(&mut alice, with_bob, ONE_DAY).await;
    retention_changed(&mut bob, with_alice, ONE_DAY).await;
    let (messages, retention) = chat(&mut bob, with_alice).await;
    assert_eq!(retention, ONE_DAY);
    let chat_texts: Vec<MessageView> = messages.iter().filter(|m| !m.system).cloned().collect();
    assert_eq!(texts(&chat_texts), ["new"]);
    let line = messages.last().expect("the setting line");
    assert!(line.system && line.direction == Direction::Incoming);
    assert_eq!(line.retention, Some(ONE_DAY));

    // Either side may change it; the newest setting wins on both.
    bob.send(set(with_alice, Retention::Forever));
    retention_changed(&mut alice, with_bob, Retention::Forever).await;
    assert_eq!(chat(&mut bob, with_alice).await.1, Retention::Forever);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_linked_device_gets_the_settings_without_their_messages() {
    let mut alice = TestNode::spawn("retention-link-alice");
    let mut bob = TestNode::spawn("retention-link-bob");
    let alice_key = alice.create_identity("Alice").await;
    let bob_key = bob.create_identity("Bob").await;
    alice.befriend(&mut bob).await;
    let (with_bob, notes) = (
        ConversationId::Direct(bob_key),
        ConversationId::Direct(alice_key),
    );
    alice.send(set(with_bob, ONE_WEEK));
    retention_changed(&mut alice, with_bob, ONE_WEEK).await;
    alice.send(set(notes, ONE_YEAR));
    retention_changed(&mut alice, notes, ONE_YEAR).await;

    // The setting messages are gone (as if pruned); only the settings remain.
    let stopped = alice.stop().await;
    let setting_tag = 4;
    assert_eq!(
        stopped.sql(&format!(
            "DELETE FROM messages WHERE substr(body, 1, 1) = x'{}'",
            hex(&[setting_tag])
        )),
        2
    );
    let mut alice = stopped.start();
    alice.ready().await;

    let mut laptop = TestNode::spawn("retention-link-laptop");
    alice.link(&mut laptop, 2).await;
    retention_changed(&mut laptop, with_bob, ONE_WEEK).await;
    retention_changed(&mut laptop, notes, ONE_YEAR).await;
    assert_eq!(chat(&mut laptop, with_bob).await.1, ONE_WEEK);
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
    retention_changed(&mut alice, conversation, ONE_WEEK).await;
    retention_changed(&mut bob, conversation, ONE_WEEK).await;
    bob.expect(|event| match event {
        Event::MessageAdded(line)
            if line.system && line.text == "Alice set messages to disappear after 1 week" =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    assert_eq!(chat(&mut bob, conversation).await.1, ONE_WEEK);
}
