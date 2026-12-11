//! Own-device consistency check (anti-entropy), the pure part: which messages two devices of
//! the same user disagree on. Delivery is reliable, but a lost envelope (a bug, a wiped session,
//! a relay that dropped a letter) would otherwise leave a permanent gap. This makes every pair
//! of own devices converge on the same set of messages, whatever the cause.
//!
//! Three steps, each one envelope (see `node::reconcile` for the transport):
//! 1. A → B [`SyncDigest`]: per (conversation, week) a hash over the sorted message ids.
//! 2. B → A [`SyncHave`]: for every bucket whose hash differs, all ids B holds there.
//! 3. A → B the messages B lacks ([`Repair::send`]). Ids only B holds ([`Repair::they_have`]) are
//!    either deleted on A (A tells B to delete them) or arrive with B's own round.
//!
//! Only ids and edit times are compared, never bodies: message ids are random and the one thing
//! that changes in a message is its text, whose latest edit time is part of the bucket hash.
//! A bucket that differs only by an edit shows equal id sets; the side that sees it sends its
//! edits of that bucket ([`Repair::edited`]) and the newer edit time wins on the receiver.
//! Only 1:1 conversations (Notes included) take part; groups have their own catch-up (SPEC.md §14.4).

use std::collections::BTreeMap;

use crate::{
    conversation::ConversationId,
    retention::Retentions,
    store::IndexedMessage,
    wire::{BucketHash, MessageId, SyncBucket, SyncBucketIds, SyncDigest, SyncHave},
};

/// Bucket width. Recent weeks change, older ones match, so a mismatch stays small.
pub const BUCKET_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const BUCKET_HASH_CONTEXT: &str = "brumm 2026 sync bucket v1";
/// Each chat's compared window ends this far inside its retention, so a message that one side
/// just pruned and the other not yet is never re-sent...
const RETENTION_EDGE_MS: u64 = 24 * 60 * 60 * 1000;
/// ...or this share of a short retention (a 1-day chat keeps 21 h of its window).
const RETENTION_EDGE_DIVISOR: u64 = 8;

type BucketKey = (ConversationId, u32);

/// A message id and when its text was last edited (0: never).
type Entry = (MessageId, u64);

/// Entries sorted by id per bucket of every 1:1 conversation.
fn buckets(index: &[IndexedMessage]) -> BTreeMap<BucketKey, Vec<Entry>> {
    let mut buckets: BTreeMap<BucketKey, Vec<Entry>> = BTreeMap::new();
    for message in index.iter().filter(|m| m.conversation.is_direct()) {
        let week = u32::try_from(message.sent_at_ms / BUCKET_MS).unwrap_or(u32::MAX);
        buckets
            .entry((message.conversation, week))
            .or_default()
            .push((message.id, message.edited_at_ms));
    }
    for entries in buckets.values_mut() {
        entries.sort_unstable();
        entries.dedup_by_key(|(id, _)| *id);
    }
    buckets
}

/// Unedited messages hash exactly their id, so buckets without edits match older builds.
fn bucket_hash(entries: &[Entry]) -> BucketHash {
    let mut hasher = blake3::Hasher::new_derive_key(BUCKET_HASH_CONTEXT);
    for (id, edited_at_ms) in entries {
        hasher.update(id);
        if *edited_at_ms != 0 {
            hasher.update(&edited_at_ms.to_le_bytes());
        }
    }
    let mut hash = BucketHash::default();
    let width = hash.len();
    hash.copy_from_slice(&hasher.finalize().as_bytes()[..width]);
    hash
}

/// The messages of `index` that both sides compare at `reference_ms`: per chat, those its
/// retention keeps, minus the edge (Notes and other chats kept forever: all).
pub fn window(
    index: Vec<IndexedMessage>,
    retentions: &Retentions,
    reference_ms: u64,
) -> Vec<IndexedMessage> {
    index
        .into_iter()
        .filter(|message| {
            retentions
                .of(&message.conversation)
                .duration_ms()
                .is_none_or(|duration| {
                    let edge = RETENTION_EDGE_MS.min(duration / RETENTION_EDGE_DIVISOR);
                    message.sent_at_ms >= reference_ms.saturating_sub(duration - edge)
                })
        })
        .collect()
}

/// Step 1. `index` must be the [`window`] at `reference_ms`.
pub fn digest(reference_ms: u64, index: &[IndexedMessage]) -> SyncDigest {
    SyncDigest {
        reference_ms,
        buckets: buckets(index)
            .into_iter()
            .filter_map(|((conversation, week), entries)| {
                Some(SyncBucket {
                    contact: conversation.direct()?,
                    week,
                    hash: bucket_hash(&entries),
                })
            })
            .collect(),
    }
}

/// Step 2: our ids for every bucket that differs from `theirs` (also buckets only one side
/// has). `None` when both hold the same messages. `index` must be the [`window`] at `theirs.reference_ms`.
pub fn answer(theirs: &SyncDigest, index: &[IndexedMessage]) -> Option<SyncHave> {
    let mut ours = buckets(index);
    let mut differing = Vec::new();
    for bucket in &theirs.buckets {
        let key = (ConversationId::Direct(bucket.contact), bucket.week);
        let entries = ours.remove(&key).unwrap_or_default();
        if bucket_hash(&entries) != bucket.hash {
            differing.extend(bucket_ids(key, entries));
        }
    }
    // Buckets they do not have at all.
    differing.extend(
        ours.into_iter()
            .filter_map(|(key, entries)| bucket_ids(key, entries)),
    );
    (!differing.is_empty()).then_some(SyncHave {
        reference_ms: theirs.reference_ms,
        buckets: differing,
    })
}

fn bucket_ids((conversation, week): BucketKey, entries: Vec<Entry>) -> Option<SyncBucketIds> {
    Some(SyncBucketIds {
        contact: conversation.direct()?,
        week,
        ids: entries.into_iter().map(|(id, _)| id).collect(),
    })
}

/// Step 3: what to do about the buckets the other device reported.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Repair {
    /// Ours, missing there: send them.
    pub send: Vec<(ConversationId, Vec<MessageId>)>,
    /// Theirs, missing here: deleted here (they must delete too), or new to us.
    pub they_have: Vec<(ConversationId, Vec<MessageId>)>,
    /// Ours that were edited, in the reported buckets: send their edits, the newer one wins there.
    pub edited: Vec<(ConversationId, Vec<MessageId>)>,
}

/// `index` must be the [`window`] at `theirs.reference_ms`.
pub fn repair(theirs: &SyncHave, index: &[IndexedMessage]) -> Repair {
    let ours = buckets(index);
    let mut send: BTreeMap<ConversationId, Vec<MessageId>> = BTreeMap::new();
    let mut they_have: BTreeMap<ConversationId, Vec<MessageId>> = BTreeMap::new();
    let mut edited: BTreeMap<ConversationId, Vec<MessageId>> = BTreeMap::new();
    for bucket in &theirs.buckets {
        let conversation = ConversationId::Direct(bucket.contact);
        let mine = ours
            .get(&(conversation, bucket.week))
            .map_or(&[][..], Vec::as_slice);
        let missing_there = mine
            .iter()
            .map(|(id, _)| id)
            .filter(|id| !bucket.ids.contains(id));
        send.entry(conversation).or_default().extend(missing_there);
        let missing_here = bucket
            .ids
            .iter()
            .filter(|id| mine.binary_search_by_key(id, |(mine, _)| mine).is_err());
        they_have
            .entry(conversation)
            .or_default()
            .extend(missing_here);
        let ours_edited = mine
            .iter()
            .filter(|(id, edited_at_ms)| *edited_at_ms != 0 && bucket.ids.contains(id))
            .map(|(id, _)| id);
        edited.entry(conversation).or_default().extend(ours_edited);
    }
    let non_empty = |map: BTreeMap<ConversationId, Vec<MessageId>>| {
        map.into_iter().filter(|(_, ids)| !ids.is_empty()).collect()
    };
    Repair {
        send: non_empty(send),
        they_have: non_empty(they_have),
        edited: non_empty(edited),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::UserKey;

    const NOTES: ConversationId = ConversationId::Direct([1; 32]);
    const BOB: ConversationId = ConversationId::Direct([2; 32]);
    const NOTES_KEY: UserKey = [1; 32];

    fn at(conversation: ConversationId, id: u8, sent_at_ms: u64) -> IndexedMessage {
        IndexedMessage {
            conversation,
            id: [id; 16],
            sent_at_ms,
            edited_at_ms: 0,
        }
    }

    /// Runs steps 1–3 from `a` to `b`; returns what `a` sends and what only `b` has.
    fn round(a: &[IndexedMessage], b: &[IndexedMessage]) -> Repair {
        match answer(&digest(0, a), b) {
            Some(have) => repair(&have, a),
            None => Repair::default(),
        }
    }

    #[test]
    fn equal_sets_need_no_answer_whatever_the_order() {
        let a = vec![at(NOTES, 1, 5), at(NOTES, 2, 6), at(BOB, 3, BUCKET_MS * 3)];
        let mut b = a.clone();
        b.reverse();
        assert_eq!(answer(&digest(0, &a), &b), None);
    }

    #[test]
    fn a_missing_message_is_found_in_its_bucket_only() {
        let old = (0..50).map(|id| at(NOTES, id, u64::from(id)));
        let a: Vec<_> = old.clone().chain([at(NOTES, 99, BUCKET_MS * 10)]).collect();
        let b: Vec<_> = old.collect();
        let have = answer(&digest(0, &a), &b).expect("they differ");
        assert_eq!(
            have.buckets,
            vec![SyncBucketIds {
                contact: NOTES_KEY,
                week: 10,
                ids: vec![],
            }],
            "the old, matching week is not listed"
        );
        assert_eq!(
            repair(&have, &a),
            Repair {
                send: vec![(NOTES, vec![[99; 16]])],
                they_have: vec![],
                ..Repair::default()
            }
        );
    }

    #[test]
    fn both_sides_missing_something_in_the_same_bucket() {
        let a = vec![at(BOB, 1, 10), at(BOB, 2, 20)];
        let b = vec![at(BOB, 2, 20), at(BOB, 3, 30)];
        assert_eq!(
            round(&a, &b),
            Repair {
                send: vec![(BOB, vec![[1; 16]])],
                they_have: vec![(BOB, vec![[3; 16]])],
                ..Repair::default()
            }
        );
        // The reverse round finds the mirror image.
        assert_eq!(
            round(&b, &a),
            Repair {
                send: vec![(BOB, vec![[3; 16]])],
                they_have: vec![(BOB, vec![[1; 16]])],
                ..Repair::default()
            }
        );
    }

    #[test]
    fn a_bucket_only_the_answering_side_has_is_reported() {
        let a = vec![at(NOTES, 1, 10)];
        let b = vec![at(NOTES, 1, 10), at(BOB, 7, BUCKET_MS * 2)];
        assert_eq!(
            round(&a, &b),
            Repair {
                send: vec![],
                they_have: vec![(BOB, vec![[7; 16]])],
                ..Repair::default()
            }
        );
    }

    #[test]
    fn same_ids_in_different_chats_are_different_messages() {
        let a = vec![at(NOTES, 1, 10)];
        let b = vec![at(BOB, 1, 10)];
        assert_eq!(
            round(&a, &b),
            Repair {
                send: vec![(NOTES, vec![[1; 16]])],
                they_have: vec![(BOB, vec![[1; 16]])],
                ..Repair::default()
            }
        );
    }

    /// Repeated rounds in both directions, applying each repair, always end in equal sets.
    #[test]
    fn rounds_in_both_directions_converge() {
        let mut a: Vec<IndexedMessage> = (0..40u8)
            .filter(|id| id % 3 != 0)
            .map(|id| {
                at(
                    if id % 2 == 0 { NOTES } else { BOB },
                    id,
                    u64::from(id) * BUCKET_MS / 4,
                )
            })
            .collect();
        let mut b: Vec<IndexedMessage> = (0..40u8)
            .filter(|id| id % 5 != 0)
            .map(|id| {
                at(
                    if id % 2 == 0 { NOTES } else { BOB },
                    id,
                    u64::from(id) * BUCKET_MS / 4,
                )
            })
            .collect();
        let lookup = |all: &[IndexedMessage], conversation: ConversationId, id: MessageId| {
            *all.iter()
                .find(|m| m.conversation == conversation && m.id == id)
                .expect("sender has it")
        };
        for from_a in [true, false] {
            let (src, dst) = if from_a { (&a, &b) } else { (&b, &a) };
            let fix = round(src, dst);
            let arriving: Vec<IndexedMessage> = fix
                .send
                .iter()
                .flat_map(|(conversation, ids)| {
                    ids.iter().map(|id| lookup(src, *conversation, *id))
                })
                .collect();
            if from_a {
                b.extend(arriving)
            } else {
                a.extend(arriving)
            }
        }
        assert_eq!(answer(&digest(0, &a), &b), None);
        assert_eq!(answer(&digest(0, &b), &a), None);
    }

    #[test]
    fn an_edit_only_one_side_has_is_found_although_the_ids_match() {
        let plain = vec![at(BOB, 1, 10), at(BOB, 2, 20)];
        let mut edited = plain.clone();
        edited[1].edited_at_ms = 500;
        let have = answer(&digest(0, &plain), &edited).expect("the hashes differ");
        assert_eq!(
            repair(&have, &edited),
            Repair {
                edited: vec![(BOB, vec![[2; 16]])],
                ..Repair::default()
            },
            "the editing side offers its edits"
        );
        // Without edits the hash is the one of older builds, which hashed ids only.
        assert_eq!(digest(0, &plain).buckets[0].hash, {
            let mut hasher = blake3::Hasher::new_derive_key(BUCKET_HASH_CONTEXT);
            hasher.update(&[1; 16]).update(&[2; 16]);
            let mut hash = BucketHash::default();
            hash.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
            hash
        });
    }

    #[test]
    fn group_messages_are_left_out() {
        let group = ConversationId::Group([9; 32]);
        let a = vec![at(BOB, 1, 10), at(group, 2, 10)];
        let b = vec![at(BOB, 1, 10)];
        assert_eq!(digest(0, &a).buckets.len(), 1);
        assert_eq!(answer(&digest(0, &a), &b), None);
        assert_eq!(answer(&digest(0, &b), &a), None);
    }

    #[test]
    fn the_window_keeps_what_each_chat_retains_minus_the_edge() {
        use crate::retention::Retention;
        const DAY: u64 = 24 * 60 * 60 * 1000;
        let carol = ConversationId::Direct([3; 32]);
        let one_day = crate::retention::DirectChoices {
            mine: Some(Retention::PRESETS[0]),
            theirs: None,
        };
        let retentions = Retentions::new(
            NOTES,
            Retention::DEFAULT,
            std::collections::HashMap::from([(carol, one_day)]),
            std::collections::HashMap::new(),
        );
        let now = 100 * DAY;
        let index = vec![
            at(NOTES, 1, 0),
            at(BOB, 2, now - 13 * DAY),
            at(BOB, 3, now - 14 * DAY + DAY / 2),
            at(carol, 4, now - DAY / 2),
            at(carol, 5, now - DAY + DAY / 16),
        ];
        let kept: Vec<u8> = window(index, &retentions, now)
            .iter()
            .map(|message| message.id[0])
            .collect();
        assert_eq!(kept, [1, 2, 4]);
    }
}
