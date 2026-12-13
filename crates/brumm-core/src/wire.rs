//! Wire protocol `brumm/3`: request/response frames exchanged over one QUIC bi-stream each,
//! serialized with postcard. Everything except acks and one-time secrets travels inside Olm
//! ciphertext ([`Sealed`]); the plaintext of `Frame::Sealed` is an [`Envelope`]. SPEC.md §6.1.

use data_encoding::BASE32_NOPAD;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::{
    conversation::GroupId,
    crypto::Sealed,
    group,
    identity::{DeviceList, Profile, UserKey},
    retention::Retention,
};

pub const ALPN: &[u8] = b"brumm/3";
/// Largest sealed frame. Sized for a maximal file plus Olm and framing overhead.
pub const MAX_FRAME_BYTES: usize = 20 * 1024 * 1024;
/// Largest text body. A whole Markdown document fits, and the encoded group unit stays under
/// `group::message::MAX_WIRE_BYTES` (64 KiB). The mailbox carries it to an offline device in
/// letter parts. Receivers never check it, so raising it stays wire compatible.
pub const MAX_TEXT_BYTES: usize = 56 * 1024;
/// Files travel inline in one sealed envelope (larger transfers wait for iroh-blobs, M4).
/// Anything above `mailbox::MAX_MAILBOX_BYTES` (1.5 MiB) is only delivered while both are online.
pub const MAX_FILE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_FILE_NAME_CHARS: usize = 255;
/// Small enough to also fit into a Nostr mailbox letter.
pub const MAX_AVATAR_BYTES: usize = 24 * 1024;
pub const MAX_DELETE_IDS: usize = 256;
pub const MAX_REACTION_BYTES: usize = 32;
/// A reply quotes this many characters of the original.
pub const MAX_REPLY_SNIPPET_CHARS: usize = 100;
const FILE_SNIPPET_PREFIX: &str = "📎 ";
const CONTACT_SNIPPET_PREFIX: &str = "👤 ";
const CALL_SNIPPET: &str = "Call";
const RETENTION_SNIPPET: &str = "Disappearing messages";
const TRUNCATION_MARK: char = '…';
/// Plaintext budget per history chunk, leaving room for Olm + framing overhead.
pub const HISTORY_CHUNK_BYTES: usize = 32 * 1024;

pub type MessageId = [u8; 16];
pub type EnvelopeId = [u8; 16];
pub type InviteSecret = [u8; 16];
pub type LinkSecret = [u8; 16];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Frame {
    /// Pre-key message opening a contact session; plaintext is the sender's [`Profile`].
    Hello {
        invite_secret: InviteSecret,
        sealed: Sealed,
    },
    /// Pre-key message to a device being linked; plaintext is a [`crate::link::LinkBundle`].
    Link {
        link_secret: LinkSecret,
        sealed: Sealed,
    },
    /// Plaintext is an [`Envelope`].
    Sealed(Sealed),
    /// Group catch-up (SPEC.md §14.4): one step of range-based reconciliation over a group's
    /// log, or a fetch of log entries by id. Only member devices are answered.
    GroupLog(GroupLogRequest),
    /// Part of a stored blob (rekey slots, group files, group photos).
    BlobGet {
        hash: [u8; 32],
        offset: u64,
        len: u64,
    },
    /// Pre-key message (from our fallback key) asking to become a contact; plaintext is a
    /// [`crate::intro::ContactRequest`]. Answered with [`Reply::RequestReceived`].
    Introduce { sealed: Sealed },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GroupLogRequest {
    Reconcile {
        group: GroupId,
        since_ms: u64,
        ranges: Vec<group::sync::Range>,
    },
    Fetch {
        group: GroupId,
        ids: Vec<group::sync::ItemId>,
    },
    /// The ops after `checkpoint` (a newcomer building its log), from the `skip`th on.
    Ops {
        group: GroupId,
        checkpoint: Option<group::BlobHash>,
        skip: u32,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Reply {
    /// Plaintext is the responder's [`Profile`].
    HelloAck {
        sealed: Sealed,
    },
    /// Acknowledges an envelope (or a link, with the link secret as id).
    Ack {
        id: EnvelopeId,
    },
    Rejected(RejectReason),
    /// Answer to [`GroupLogRequest::Reconcile`]: the next ranges (empty: done) and the ids the
    /// asking device lacks.
    GroupLogRanges {
        ranges: Vec<group::sync::Range>,
        you_lack: Vec<group::sync::ItemId>,
    },
    /// Answer to [`GroupLogRequest::Fetch`]: encoded [`group::message::GroupWire`]s.
    GroupLogItems(Vec<Vec<u8>>),
    /// `None`: not stored here.
    Blob(Option<Vec<u8>>),
    /// Answer to [`GroupLogRequest::Ops`]. `checkpoint` is the responder's: when it is not the
    /// one asked about, `ops` is empty and the asker starts again from that one.
    GroupLogOps {
        checkpoint: Option<group::join::BlobRef>,
        ops: Vec<group::GroupOp>,
        more: bool,
    },
    /// A contact request was received (it waits for the user, or was dropped: no difference).
    RequestReceived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RejectReason {
    UnknownInvite,
    InvalidProfile,
    UnknownSender,
    /// Final: the envelope decrypted but its payload is not acceptable.
    InvalidMessage,
    /// No session of the receiver opens this ciphertext (e.g. it dropped the session). Resending
    /// the same bytes cannot help; the sender encrypts the envelope again on a fresh session.
    Undecryptable,
    /// A local failure on the receiver (e.g. storage); the sender retries the same ciphertext.
    TryLater,
}

/// Unit of reliable delivery to one device; acked by `id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: EnvelopeId,
    pub payload: Payload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Payload {
    /// A message from the sender's user to the recipient's user.
    Chat(ChatMessage),
    /// Own-device sync: "I sent `message` to `contact`".
    SentTranscript {
        contact: UserKey,
        message: ChatMessage,
    },
    /// The sender's user published a new device list.
    DeviceList(DeviceList),
    /// Own-device sync: a contact was added or updated.
    ContactSync(ContactRecord),
    /// Own-device sync: a chunk of message history for a freshly linked device.
    History(Vec<HistoryItem>),
    /// "I processed these envelopes" — the ack for envelopes that arrived via the mailbox.
    Receipt(Vec<EnvelopeId>),
    /// The sender's user deleted these messages they had sent ("delete for everyone").
    Delete(Vec<MessageId>),
    /// Own-device sync: remove these messages from the conversation with `contact`.
    DeleteSync {
        contact: UserKey,
        ids: Vec<MessageId>,
    },
    /// A profile photo. From a contact it must describe the contact itself; own devices also
    /// use it to sync contacts' photos to a freshly linked device.
    Avatar(Avatar),
    /// The sender's user reacts to one of the messages in this conversation.
    Reaction(Reaction),
    /// Own-device sync: "I reacted in the conversation with `contact`".
    ReactionSync {
        contact: UserKey,
        reaction: Reaction,
    },
    /// Own-device sync, sent before the [`Payload::History`] chunks for a freshly linked
    /// device: how many history items follow per conversation, so it can show progress.
    HistoryManifest(Vec<HistoryCount>),
    /// Own-device consistency check, step 1: a hash of the message ids per conversation and week.
    SyncDigest(SyncDigest),
    /// Step 2, the answer: this device's ids in every bucket whose hash differed.
    SyncHave(SyncHave),
    /// Step 3: messages the other device lacks (no history-sync progress counting).
    SyncMessages(Vec<HistoryItem>),
    /// From a contact: an invitation to a group (SPEC.md §14.6).
    GroupInvitation(group::join::GroupInvitation),
    /// To the inviter: accept (with consent) or decline.
    GroupInvitationReply(Box<group::join::InvitationReply>),
    /// From the admin who added us: the op log and our first epoch.
    GroupWelcome(Box<group::join::GroupWelcome>),
    /// Own-device sync: a group we created, joined or left, with its keys.
    GroupSync(Box<group::join::GroupSync>),
    /// The sender's user edited the text of one of their messages.
    Edit(Edit),
    /// Own-device sync: "I edited a message in the conversation with `contact`" (Notes: our own key).
    EditSync { contact: UserKey, edit: Edit },
    /// Voice call signalling between a caller's device and the callee's devices (SPEC.md §16).
    /// Sent directly, never queued or mailboxed: a ring that arrives late is worthless.
    Call(CallSignal),
    /// Own-device sync of our disappearing-message choices: the default and per-chat choices
    /// after a change, or all of them (with the contacts' wishes) for a freshly linked device.
    RetentionSync(RetentionSync),
    /// From a contact: how long it wants our 1:1 chat to keep messages (its choice for the chat,
    /// or its default). The shorter of both applies (SPEC.md §6.8).
    RetentionPreference(TimedRetention),
    /// The inviter's answer to a Hello that came by mailbox (SPEC.md §5.1): its profile, on the
    /// session the Hello opened. Only valid from a device whose invite we accepted.
    HelloAck(Profile),
}

/// A retention choice and when it was made (last write wins).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TimedRetention {
    pub retention: Retention,
    pub at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionSync {
    /// Our default for 1:1 chats.
    pub default: Option<TimedRetention>,
    pub chats: Vec<RetentionRecord>,
}

/// One 1:1 chat (Notes: our own key). `mine: None` with a time: we chose to follow our
/// default then. A side whose time is 0 is unknown and changes nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionRecord {
    pub contact: UserKey,
    pub mine: Option<Retention>,
    pub mine_at_ms: u64,
    pub theirs: Option<Retention>,
    pub theirs_at_ms: u64,
}

pub type CallId = [u8; 16];
/// Shared secret of one call, known only to the caller and the rung devices (inside the sealed
/// offer). The answering device presents it on the media connection.
pub type CallToken = [u8; 32];

/// Append-only (wire compatibility).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallSignal {
    /// Caller → each callee device: ring. Answering means dialling the caller on the call ALPN.
    Offer {
        call: CallId,
        token: CallToken,
        sent_at_ms: u64,
    },
    /// Caller → callee devices: stop ringing.
    Cancel { call: CallId, reason: CancelReason },
    /// Callee device → caller: no (`busy`: already in another call).
    Decline { call: CallId, busy: bool },
    /// Callee device → caller: it accepted but gave up before the media connection stood.
    Hangup { call: CallId },
    /// Callee device → caller: it accepted and is dialling; keep the call open past the ring
    /// timeout until it connects or gives up.
    Accepting { call: CallId },
}

impl CallSignal {
    pub fn call(&self) -> CallId {
        match self {
            CallSignal::Offer { call, .. }
            | CallSignal::Cancel { call, .. }
            | CallSignal::Decline { call, .. }
            | CallSignal::Hangup { call }
            | CallSignal::Accepting { call } => *call,
        }
    }
}

/// Append-only (wire compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancelReason {
    /// The caller hung up (or gave up after the ring timeout).
    Cancelled,
    /// Another device of the callee answered.
    AnsweredElsewhere,
    /// Another device of the callee declined.
    DeclinedElsewhere,
}

/// How a call ended, from the caller's side. The caller stores it as a [`Body::Call`] message
/// under the call id and sends it like any message, so both sides (and all their devices) keep
/// one line per call in the chat.
/// Append-only (wire compatibility).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallOutcome {
    Completed {
        duration_ms: u64,
    },
    /// The caller hung up before anyone answered.
    Cancelled,
    /// Nobody answered in time, or no device of the callee was reachable.
    NoAnswer,
    Declined,
    Busy,
    /// Accepted, but the media connection or the audio devices failed.
    Failed,
}

/// The messages each chat still keeps at `reference_ms` (its retention window), summarized per
/// bucket. Both sides compare the same windows: the receiver builds its own buckets with the
/// sender's `reference_ms`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDigest {
    pub reference_ms: u64,
    pub buckets: Vec<SyncBucket>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBucket {
    pub contact: UserKey,
    /// `sent_at_ms` / one week.
    pub week: u32,
    pub hash: BucketHash,
}

pub type BucketHash = [u8; 16];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncHave {
    pub reference_ms: u64,
    pub buckets: Vec<SyncBucketIds>,
}

/// All ids one device holds in a bucket (empty if it has none there).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncBucketIds {
    pub contact: UserKey,
    pub week: u32,
    pub ids: Vec<MessageId>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCount {
    pub contact: UserKey,
    pub messages: u32,
}

/// One user's reaction to a message; at most one per user and message (last write wins).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub message_id: MessageId,
    /// A single emoji; empty removes the reaction.
    pub emoji: String,
    pub at_ms: u64,
}

impl Reaction {
    pub fn is_valid(&self) -> bool {
        self.emoji.len() <= MAX_REACTION_BYTES
            && !self
                .emoji
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
    }
}

/// New text of an existing text message; the latest `edited_at_ms` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub message_id: MessageId,
    pub text: String,
    pub edited_at_ms: u64,
}

impl Edit {
    pub fn is_valid(&self) -> bool {
        Body::Text(self.text.clone()).is_valid()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Avatar {
    pub subject: UserKey,
    /// Encoded image (PNG/JPEG/WebP); empty removes the photo.
    pub image: Vec<u8>,
}

impl Avatar {
    pub fn is_valid(&self) -> bool {
        self.image.len() <= MAX_AVATAR_BYTES
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: MessageId,
    pub sent_at_ms: u64,
    pub body: Body,
}

/// The message a reply answers. `snippet` (and `author`) are what the sender saw when replying;
/// receivers show the live original when they have it and this only as a fallback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyRef {
    pub message_id: MessageId,
    /// Who wrote the quoted message.
    pub author: UserKey,
    /// First characters of its text, or the file name.
    pub snippet: String,
}

/// Append-only (wire compatibility).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Body {
    Text(String),
    File {
        name: String,
        data: Vec<u8>,
    },
    /// A text that answers another message. Stored as plain text plus a row in `message_replies`.
    Reply {
        text: String,
        reply_to: ReplyRef,
    },
    /// A voice call log line (SPEC.md §16); the message id is the call id.
    Call(CallOutcome),
    /// A 1:1 chat's line about its new retention (SPEC.md §6.8). Written locally by each device
    /// (same id on all of them), never sent to a contact; `Outgoing` when our wish decided it.
    Retention(Retention),
    /// A contact shared by the sender (SPEC.md §5.2).
    ContactCard(Box<crate::intro::ContactCard>),
}

impl Body {
    /// The text of a text message or reply.
    pub fn text(&self) -> Option<&str> {
        match self {
            Body::Text(text) | Body::Reply { text, .. } => Some(text),
            Body::File { .. } | Body::Call(_) | Body::Retention(_) | Body::ContactCard(_) => None,
        }
    }

    /// What a quote shows of this message: its first line, or the file name, cut short.
    pub fn snippet(&self) -> String {
        let (line, prefix) = match self {
            Body::File { name, .. } if crate::voice::is_voice_name(name) => {
                (crate::voice::SNIPPET, "")
            }
            Body::File { name, .. } => (name.as_str(), FILE_SNIPPET_PREFIX),
            Body::Call(_) => (CALL_SNIPPET, ""),
            Body::Retention(_) => (RETENTION_SNIPPET, ""),
            Body::ContactCard(card) => (card.profile.display_name.as_str(), CONTACT_SNIPPET_PREFIX),
            other => (
                other
                    .text()
                    .and_then(|text| text.trim().lines().next())
                    .unwrap_or_default(),
                "",
            ),
        };
        let length = prefix.chars().count() + line.chars().count();
        let mut snippet: String = prefix
            .chars()
            .chain(line.chars())
            .take(MAX_REPLY_SNIPPET_CHARS)
            .collect();
        if length > MAX_REPLY_SNIPPET_CHARS {
            snippet.pop();
            snippet.push(TRUNCATION_MARK);
        }
        snippet
    }

    /// Splits a reply into the body that is stored and the quote kept next to it.
    pub fn into_stored(self) -> (Body, Option<ReplyRef>) {
        match self {
            Body::Reply { text, reply_to } => (Body::Text(text), Some(reply_to)),
            other => (other, None),
        }
    }

    pub fn is_valid(&self) -> bool {
        match self {
            Body::Reply { text, reply_to } => {
                reply_to.snippet.chars().count() <= MAX_REPLY_SNIPPET_CHARS
                    && Body::Text(text.clone()).is_valid()
            }
            Body::Text(text) => !text.trim().is_empty() && text.len() <= MAX_TEXT_BYTES,
            Body::File { name, data } => {
                !name.trim().is_empty()
                    && name.chars().count() <= MAX_FILE_NAME_CHARS
                    && !data.is_empty()
                    && data.len() <= MAX_FILE_BYTES
            }
            Body::Call(_) | Body::Retention(_) => true,
            Body::ContactCard(card) => {
                crate::identity::is_valid_display_name(&card.profile.display_name)
                    && card.profile.devices.verify()
                    && card.intro.verify()
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRecord {
    pub profile: Profile,
    pub added_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryItem {
    pub contact: UserKey,
    pub outgoing: bool,
    pub message: ChatMessage,
}

pub fn encode<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_stdvec(value).expect("in-memory serialization cannot fail")
}

pub fn decode<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, postcard::Error> {
    postcard::from_bytes(bytes)
}

/// `<prefix><lowercase base32(postcard(value))>`, used for invite and link URIs / QR codes.
pub fn to_uri<T: Serialize>(prefix: &str, value: &T) -> String {
    format!(
        "{prefix}{}",
        BASE32_NOPAD.encode(&encode(value)).to_ascii_lowercase()
    )
}

#[derive(Debug, thiserror::Error)]
pub enum UriError {
    #[error("this is not the expected kind of brumm link")]
    WrongPrefix,
    #[error("link is corrupted")]
    Malformed,
}

pub fn from_uri<T: DeserializeOwned>(prefix: &str, uri: &str) -> Result<T, UriError> {
    let payload = uri
        .trim()
        .strip_prefix(prefix)
        .ok_or(UriError::WrongPrefix)?;
    let bytes = BASE32_NOPAD
        .decode(payload.to_ascii_uppercase().as_bytes())
        .map_err(|_| UriError::Malformed)?;
    decode(&bytes).map_err(|_| UriError::Malformed)
}

/// Splits history into chunks whose encoded size stays within [`HISTORY_CHUNK_BYTES`].
pub fn chunk_history(items: Vec<HistoryItem>) -> Vec<Vec<HistoryItem>> {
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_bytes = 0;
    for item in items {
        let item_bytes = encode(&item).len();
        if !current.is_empty() && current_bytes + item_bytes > HISTORY_CHUNK_BYTES {
            chunks.push(std::mem::take(&mut current));
            current_bytes = 0;
        }
        current_bytes += item_bytes;
        current.push(item);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_chunks_respect_budget() {
        let item = |index: u8| HistoryItem {
            contact: [index; 32],
            outgoing: true,
            message: ChatMessage {
                id: [index; 16],
                sent_at_ms: 1,
                body: Body::Text("x".repeat(10_000)),
            },
        };
        let chunks = chunk_history((0..10).map(item).collect());
        assert!(chunks.len() > 1);
        assert_eq!(chunks.iter().map(Vec::len).sum::<usize>(), 10);
        assert!(
            chunks
                .iter()
                .all(|chunk| encode(chunk).len() <= HISTORY_CHUNK_BYTES + 16)
        );
    }
}
