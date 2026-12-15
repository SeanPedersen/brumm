//! Public boundary between the core and any UI: commands in, events out.
//! Views are plain data so a UI can mirror state without touching storage or networking.
//! Commands and events are serde types: the browser build moves them between the UI thread and
//! the Web Worker that runs the core.

use std::{path::PathBuf, sync::Arc};

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

pub use crate::{
    call::session::Phase as CallPhase,
    wire::{CallId, CallOutcome},
};
pub use crate::{
    conversation::{ConversationId, GroupId},
    group::Role,
    retention::Retention,
};
use crate::{identity::UserKey, wire::MessageId};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    CreateIdentity {
        display_name: String,
    },
    RestoreIdentity {
        phrase: String,
        display_name: String,
    },
    /// Fresh install: become a new device of an existing identity (shows a link ticket).
    StartLinking,
    CreateInvite,
    AcceptInvite {
        link: String,
    },
    /// Add the device that shows `link` to our identity.
    LinkDevice {
        link: String,
    },
    RemoveDevice {
        device_id: DeviceId,
    },
    /// The newest `limit` messages of a chat (all if `None`). Answered with [`Event::Conversation`].
    LoadConversation {
        conversation: ConversationId,
        limit: Option<u32>,
    },
    /// Up to `limit` messages older than `before` (all if `None`), for scrolling up.
    /// Answered with [`Event::OlderMessages`].
    LoadOlder {
        conversation: ConversationId,
        before: MessageId,
        limit: Option<u32>,
    },
    /// Up to `limit` messages (all if `None`) that arrived on this device after the cursor
    /// `after` (from the first if `None`), in arrival order: a read cursor for programs. A late
    /// message with an old timestamp still comes after the cursor. Answered with
    /// [`Event::NewerMessages`].
    LoadNewer {
        conversation: ConversationId,
        after: Option<u64>,
        limit: Option<u32>,
    },
    /// The `limit` messages that arrived last (0: none) and the cursor after them, to follow a
    /// chat from now on. Answered with [`Event::LatestMessages`].
    LoadLatest {
        conversation: ConversationId,
        limit: u32,
    },
    /// One message (e.g. its current status). Answered with [`Event::Message`].
    LoadMessage {
        conversation: ConversationId,
        id: MessageId,
    },
    /// Remembers which chat was open on this device. A single meta-row write; it does not load history.
    RememberOpenChat {
        conversation: ConversationId,
    },
    /// `id` lets the caller pick the message id (random if `None`). A send with an id already
    /// stored or deleted in the conversation does nothing, so a retry never sends twice.
    SendText {
        conversation: ConversationId,
        text: String,
        id: Option<MessageId>,
    },
    /// See [`Command::SendText`] for `id`.
    SendFile {
        conversation: ConversationId,
        name: String,
        data: Vec<u8>,
        id: Option<MessageId>,
    },
    /// `for_everyone` additionally asks the contact's devices to remove our own messages.
    DeleteMessages {
        conversation: ConversationId,
        ids: Vec<MessageId>,
        for_everyone: bool,
    },
    /// Sends `text` as an answer to the message `reply_to` of the same conversation (the
    /// quote is taken from the stored original).
    SendReply {
        conversation: ConversationId,
        text: String,
        reply_to: MessageId,
    },
    /// Replaces the text of one of our own text messages and sends the new text to the
    /// conversation and our other devices. Answered with [`Event::MessageEdited`].
    EditMessage {
        conversation: ConversationId,
        id: MessageId,
        text: String,
    },
    /// Replaces our profile photo (empty `image` removes it) and shares it with contacts.
    SetAvatar {
        image: Vec<u8>,
    },
    /// Fetches a file message so the UI can show a preview. A stored preview is returned when
    /// it was built for at least `max_edge` physical pixels; otherwise the original bytes are
    /// sent and the UI scales them down off the UI thread.
    LoadAttachment {
        conversation: ConversationId,
        id: MessageId,
        max_edge: u32,
    },
    /// Remembers a bubble-sized preview so the next open does not decode the original again.
    StoreImagePreview {
        conversation: ConversationId,
        id: MessageId,
        width: u32,
        height: u32,
        max_edge: u32,
        bytes: Vec<u8>,
    },
    /// Writes a file message to `path` from the database. The bytes are dropped after the write.
    SaveAttachment {
        conversation: ConversationId,
        id: MessageId,
        path: PathBuf,
    },
    /// Sets our reaction to a message (empty `emoji` removes it).
    React {
        conversation: ConversationId,
        id: MessageId,
        emoji: String,
    },
    /// Removes this device from the identity (other devices and contacts are told), then
    /// erases every local row, keys and seed phrase included. Ends with [`Event::LoggedOut`].
    LogOut,
    /// Creates a group with us as owner and invites `members` (contacts). SPEC.md §14.
    CreateGroup {
        name: String,
        announcement: bool,
        members: Vec<UserKey>,
    },
    /// Sends contacts an invitation; they join once they accept (owner/admin only).
    InviteToGroup {
        group: GroupId,
        users: Vec<UserKey>,
    },
    AcceptGroupInvitation {
        group: GroupId,
    },
    DeclineGroupInvitation {
        group: GroupId,
    },
    /// Kicks a member (admins kick members, the owner kicks anyone).
    RemoveMember {
        group: GroupId,
        user: UserKey,
    },
    /// Owner only: promote to admin or demote to member.
    SetRole {
        group: GroupId,
        user: UserKey,
        admin: bool,
    },
    RenameGroup {
        group: GroupId,
        name: String,
    },
    /// Owner only: only owner and admins may post while it is on.
    SetAnnouncement {
        group: GroupId,
        on: bool,
    },
    /// Our wish for how long a chat keeps its messages. 1:1 chats: `None` follows our default, and
    /// the shorter of both sides' wishes applies. Groups (owner/admin only) need `Some`.
    /// Answered with [`Event::RetentionChanged`].
    SetRetention {
        conversation: ConversationId,
        retention: Option<Retention>,
    },
    /// Our default for 1:1 chats without a choice of their own. Answered with
    /// [`Event::DefaultRetention`].
    SetDefaultRetention {
        retention: Retention,
    },
    /// Owner/admin: newcomers get the last days of history from the admin who adds them.
    SetHistorySharing {
        group: GroupId,
        on: bool,
    },
    /// Owner/admin: the group photo (empty removes it).
    SetGroupAvatar {
        group: GroupId,
        image: Vec<u8>,
    },
    LeaveGroup {
        group: GroupId,
    },
    /// A page of the member list, filtered by name. Answered with [`Event::Members`].
    LoadMembers {
        group: GroupId,
        query: String,
        offset: u32,
        limit: u32,
    },
    /// Replaces the group key now (heals after a suspected compromise; rate limited).
    RefreshGroupKeys {
        group: GroupId,
    },
    /// The app came back (browser tab visible again, network online): reconnect the mailbox
    /// relays, fetch letters missed meanwhile, and retry the outbox.
    Resume,
    /// Rings every device of a contact (SPEC.md §16). Answered with [`Event::CallChanged`].
    StartCall {
        contact: UserKey,
    },
    AcceptCall {
        call: CallId,
    },
    DeclineCall {
        call: CallId,
    },
    /// Ends the call in any phase (cancels a ringing outgoing call).
    HangUp {
        call: CallId,
    },
    SetCallMuted {
        call: CallId,
        muted: bool,
    },
    /// Registers or disables direct-message alerts for this installation.
    RegisterPush {
        token: Option<String>,
    },
    /// Pins a chat to the top of the chat list or unpins it. Local to this device. Answered with
    /// [`Event::PinnedChats`].
    SetPinned {
        conversation: ConversationId,
        pinned: bool,
    },
    /// Stops waiting for an inviter whose invite we accepted; a late answer is then ignored.
    /// Answered with [`Event::PendingContacts`].
    CancelPendingContact {
        user_key: UserKey,
    },
    /// Shares our contact `contact` in the 1:1 chat `conversation` (a contact card, SPEC.md §5.2).
    ShareContact {
        conversation: ConversationId,
        contact: UserKey,
    },
    /// Asks the person on the contact card `id` in `conversation` to become our contact.
    /// Answered with [`Event::PendingContacts`]; [`Event::ContactAdded`] once they accept.
    RequestContact {
        conversation: ConversationId,
        id: MessageId,
    },
    AcceptContactRequest {
        user_key: UserKey,
    },
    DeclineContactRequest {
        user_key: UserKey,
    },
    /// The app goes to the background, where the OS may suspend it any moment (iOS): what is
    /// not delivered yet goes to the mailboxes now instead of after a failed direct attempt.
    Background,
    /// A UI attached to an already running core (desktop window of `brumm --background`): emits
    /// the startup snapshot again ([`Event::Ready`] and the events sent right after it, plus the
    /// running call). Reads only; nothing is sent to the network.
    Resync,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    /// First event after start. `profile` is `None` until an identity exists.
    Ready {
        profile: Option<ProfileView>,
        contacts: Vec<ContactView>,
        /// Latest message per conversation, for chat-list ordering and previews; full
        /// conversations are loaded on demand with [`Command::LoadConversation`].
        previews: Vec<ConversationPreview>,
        /// Chat this device had open last time. One meta-row read; the history itself is not loaded yet.
        last_opened: Option<ConversationId>,
        /// Groups we are or were in (their cached state, no op log).
        groups: Vec<GroupView>,
        invitations: Vec<GroupInvitationView>,
        /// Our default for 1:1 chats.
        default_retention: Retention,
    },
    /// `seed_phrase` is set only for brand-new identities (to show once for backup).
    IdentityCreated {
        profile: ProfileView,
        seed_phrase: Option<String>,
    },
    /// Shown on a device waiting to be linked.
    LinkTicket {
        link: String,
    },
    Devices(Vec<DeviceView>),
    /// Another device of ours removed this one; it no longer sends or receives.
    DeviceRevoked,
    InviteCreated {
        link: String,
    },
    ContactAdded(ContactView),
    /// The newest messages of a chat, oldest first; `has_older` if more are stored.
    Conversation {
        conversation: ConversationId,
        messages: Vec<MessageView>,
        has_older: bool,
        /// How long this chat keeps its messages, and whose wish decided it.
        retention: RetentionView,
    },
    /// Messages right before the oldest one the UI has, oldest first.
    OlderMessages {
        conversation: ConversationId,
        messages: Vec<MessageView>,
        has_older: bool,
    },
    /// Answer to [`Command::LoadNewer`], in arrival order. `cursor` goes into the next
    /// request's `after`.
    NewerMessages {
        conversation: ConversationId,
        after: Option<u64>,
        messages: Vec<MessageView>,
        /// Each message's arrival number (same order), a cursor right after that message.
        arrivals: Vec<u64>,
        cursor: u64,
        has_newer: bool,
    },
    /// Answer to [`Command::LoadLatest`], in arrival order.
    LatestMessages {
        conversation: ConversationId,
        limit: u32,
        messages: Vec<MessageView>,
        arrivals: Vec<u64>,
        cursor: u64,
    },
    /// Answer to [`Command::LoadMessage`]; `None` if it is not stored.
    Message {
        conversation: ConversationId,
        id: MessageId,
        message: Option<MessageView>,
    },
    /// The last message of a conversation changed (e.g. after a bulk delete or history sync).
    PreviewChanged {
        conversation: ConversationId,
        last: Option<MessageView>,
    },
    MessageAdded(MessageView),
    /// Bulk change (history sync): reload these conversations if shown.
    ConversationsChanged(Vec<ConversationId>),
    MessageStatusChanged {
        conversation: ConversationId,
        id: MessageId,
        status: DeliveryStatus,
    },
    MessagesDeleted {
        conversation: ConversationId,
        ids: Vec<MessageId>,
    },
    /// A text message got new text (ours or another's). Our own edit also sets the status back
    /// to pending via [`Event::MessageStatusChanged`] until the edit is delivered.
    MessageEdited {
        conversation: ConversationId,
        id: MessageId,
        text: String,
    },
    /// A profile photo changed (own or a contact's); `None` means it was removed.
    AvatarChanged {
        user: UserKey,
        image: Option<Vec<u8>>,
    },
    Attachment {
        conversation: ConversationId,
        id: MessageId,
        data: Arc<Vec<u8>>,
    },
    /// Bubble preview already encoded. The UI shows it without decoding the original.
    ImagePreview {
        conversation: ConversationId,
        id: MessageId,
        /// Source pixel size, used for the bubble's aspect ratio.
        width: u32,
        height: u32,
        bytes: Arc<Vec<u8>>,
    },
    ReactionsChanged {
        conversation: ConversationId,
        id: MessageId,
        reactions: ReactionsView,
    },
    Error(String),
    /// The local data is erased; the device is fresh again (onboarding).
    LoggedOut,
    /// Chats whose initial history is still arriving on this freshly linked device.
    /// Empty once everything arrived.
    HistorySync(Vec<HistorySyncView>),
    /// Browser only: the bytes of a file message the user asked to save. The UI hands them to
    /// the browser as a download (there is no path to write to).
    FileExport {
        name: String,
        data: Arc<Vec<u8>>,
    },
    /// A group was created, joined or changed (name, roles, our status, …).
    GroupChanged(GroupView),
    /// A chat's disappearing-message wishes or outcome changed (ours, the other side's, an admin's).
    RetentionChanged {
        conversation: ConversationId,
        retention: RetentionView,
    },
    /// Our default for 1:1 chats.
    DefaultRetention(Retention),
    /// Pending group invitations, newest first (replaces the previous list).
    GroupInvitations(Vec<GroupInvitationView>),
    Members {
        group: GroupId,
        query: String,
        offset: u32,
        members: Vec<MemberView>,
        /// Members matching `query`.
        total: u32,
    },
    /// The call ringing or running changed. After a [`CallPhase::Ended`] there is no call.
    CallChanged(CallView),
    /// The chats pinned on this device (replaces the previous set). Sent right after
    /// [`Event::Ready`] and after every [`Command::SetPinned`].
    PinnedChats(Vec<ConversationId>),
    /// Invites we accepted whose inviter has not answered yet, oldest first (replaces the
    /// previous list). Sent right after [`Event::Ready`] and whenever it changes.
    PendingContacts(Vec<PendingContactView>),
    /// Contact requests through an introduction, waiting for Accept or Decline, oldest first
    /// (replaces the previous list). Sent right after [`Event::Ready`] and whenever it changes.
    ContactRequests(Vec<ContactRequestView>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupStatus {
    Active,
    /// We left.
    Left,
    /// An admin removed us.
    Removed,
}

/// A chat's retention. 1:1 chats: `mine` is our choice for it (`None`: our default), `theirs` the
/// contact's wish (`None`: never said, the standard default). Groups and Notes: both `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionView {
    pub effective: Retention,
    pub mine: Option<Retention>,
    pub theirs: Option<Retention>,
    /// The contact's wish was shorter than ours and decided it.
    pub by_them: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupView {
    pub id: GroupId,
    pub name: String,
    pub status: GroupStatus,
    /// `None` once we are no longer a member.
    pub my_role: Option<Role>,
    pub announcement: bool,
    pub history_sharing: bool,
    pub member_count: u32,
    pub owner: Option<UserKey>,
}

impl GroupView {
    /// Whether we may write in the group now.
    pub fn may_post(&self) -> bool {
        match self.my_role {
            None => false,
            Some(Role::Member) => !self.announcement,
            Some(_) => true,
        }
    }

    pub fn is_admin(&self) -> bool {
        matches!(self.my_role, Some(Role::Owner | Role::Admin))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupInvitationView {
    pub group: GroupId,
    pub name: String,
    pub inviter: UserKey,
    pub inviter_name: String,
    pub member_count: u32,
    pub stage: InvitationStage,
}

/// Where an invitation is on the way to membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InvitationStage {
    /// Not answered yet.
    Open,
    /// Accepted; waiting for the inviter (who may be offline) to add us.
    Accepted,
    /// Added; the member list and history are still being fetched.
    Loading,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberView {
    pub user_key: UserKey,
    pub display_name: String,
    pub role: Role,
}

/// Author of a group message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderView {
    pub user_key: UserKey,
    pub display_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistorySyncView {
    pub conversation: ConversationId,
    pub received: u32,
    pub expected: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileView {
    pub user_key: UserKey,
    pub display_name: String,
    pub fingerprint: String,
}

pub type DeviceId = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceView {
    pub device_id: DeviceId,
    pub label: String,
    pub added_at_ms: u64,
    pub this_device: bool,
    /// When this device last heard from it (`None`: never, or it is this device).
    pub last_seen_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactView {
    pub user_key: UserKey,
    pub display_name: String,
    pub fingerprint: String,
    pub trust: Trust,
    pub added_at_ms: u64,
}

/// Someone we are waiting for: an inviter (until it is online) or the subject of a contact
/// request (until it accepts).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingContactView {
    pub user_key: UserKey,
    pub display_name: String,
    pub since_ms: u64,
    /// Handed over: the Hello waits in a mailbox, or the request for the user's decision;
    /// `false` while still trying.
    pub posted: bool,
    /// A contact request with a card (it waits for Accept), else an invite we accepted.
    pub request: bool,
}

/// The current call, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallView {
    pub id: CallId,
    pub peer: UserKey,
    pub outgoing: bool,
    pub phase: CallPhase,
    pub muted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub id: MessageId,
    pub conversation: ConversationId,
    pub direction: Direction,
    /// Empty for file messages.
    pub text: String,
    pub attachment: Option<AttachmentView>,
    pub reactions: ReactionsView,
    pub sent_at_ms: u64,
    pub status: DeliveryStatus,
    /// The text was replaced after sending.
    pub edited: bool,
    /// The message this one answers, as it is now.
    pub reply: Option<ReplyView>,
    /// Groups: who wrote an incoming message.
    pub sender: Option<SenderView>,
    /// Groups: a line about the group itself ("Bob joined"), not a message.
    pub system: bool,
    /// A voice call line (`text` is empty); the outcome as the caller saw it.
    pub call: Option<CallOutcome>,
    /// A line about a new disappearing-message setting (`text` is empty, `system` is set).
    pub retention: Option<Retention>,
    /// A shared contact (`text` is empty).
    pub contact: Option<ContactCardView>,
}

/// Someone a contact introduced us to, asking to become our contact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactRequestView {
    pub user_key: UserKey,
    pub display_name: String,
    pub fingerprint: String,
    /// Our contact who introduced them.
    pub introducer_name: String,
    pub received_at_ms: u64,
}

/// A contact card in a chat, as the UI shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactCardView {
    pub user_key: UserKey,
    pub display_name: String,
    pub fingerprint: String,
    /// Whom the sender introduced: only that user can send a request with the card.
    pub introducee: UserKey,
}

impl ContactCardView {
    pub fn of(card: &crate::intro::ContactCard) -> Self {
        let user_key = card.profile.user_key();
        Self {
            user_key,
            display_name: card.profile.display_name.clone(),
            fingerprint: crate::identity::fingerprint(&user_key),
            introducee: card.intro.introducee,
        }
    }
}

/// The quote above a reply. It follows the original: an edit shows up here, a deleted original
/// turns it into [`ReplyState::Deleted`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplyView {
    pub id: MessageId,
    /// Who wrote the original ("You" for our own messages); empty if unknown.
    pub author: String,
    /// First line of the original, or the file name. Empty once deleted.
    pub text: String,
    pub state: ReplyState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReplyState {
    /// The original is stored here: the quote shows its current text and can jump to it.
    Live,
    /// The original was deleted.
    Deleted,
    /// The original never arrived (or was pruned); the quote is what the sender saw.
    Unavailable,
}

/// Latest message of one conversation, used for the chat list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConversationPreview {
    pub conversation: ConversationId,
    pub last: Option<MessageView>,
}

/// Who reacted with what; each user has at most one reaction per message.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionsView {
    pub mine: Option<String>,
    pub theirs: Option<String>,
    /// Groups: everyone else's reactions, counted per emoji (oldest first).
    pub others: Vec<(String, u32)>,
}

/// Metadata of a file message. A preview is fetched with `Command::LoadAttachment`.
/// Saving the original uses `Command::SaveAttachment`, which reads the database and does not
/// keep the bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentView {
    pub name: String,
    pub size: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Trust {
    /// Keys exchanged in person or via invite link.
    Verified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Direction {
    Incoming,
    Outgoing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeliveryStatus {
    /// Not yet accepted anywhere.
    Pending,
    /// Stored in the recipient's Nostr mailbox (recipient offline).
    Sent,
    /// Acknowledged by at least one device of the recipient.
    Delivered,
    Failed,
}

/// Event channel plus a wake-up hook so immediate-mode UIs repaint when something arrives.
#[derive(Clone)]
pub struct EventSink {
    tx: mpsc::UnboundedSender<Event>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl EventSink {
    pub fn new(tx: mpsc::UnboundedSender<Event>, wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            tx,
            wake: Arc::new(wake),
        }
    }

    pub fn emit(&self, event: Event) {
        if self.tx.send(event).is_ok() {
            (self.wake)();
        }
    }
}

/// Browser build: what the UI thread posts to the Web Worker that runs the core.
/// Messages are postcard bytes; the worker answers with [`FromWorker`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ToWorker {
    /// Opens the profile's database and starts the node. Sent once, after [`FromWorker::Listening`].
    Start {
        profile: String,
    },
    Command(Command),
}

// `Listening` is sent once per worker; boxing every `Event` would only add an allocation.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FromWorker {
    /// The worker installed its message handler. Anything posted earlier would have been dropped.
    Listening,
    Event(Event),
}
