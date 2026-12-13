//! UI-side mirror of core state, updated only by applying core [`Event`]s.
//!
//! Startup stays cheap: the core sends one [`ConversationPreview`] per chat instead of the full
//! history. A conversation's messages are loaded only when it is opened (its newest page; older
//! pages follow on scroll-up), and caches for
//! conversations and file bytes are bounded so long chats cannot grow RAM without limit.
//! Photo bytes are not decoded here. An attachment event is queued and a background thread
//! builds the preview. Voice message bytes skip that thread and are cached as they are.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::Arc,
};

use brumm_core::{
    api::{
        CallView, Command, ContactRequestView, ContactView, ConversationId, DeviceView, Event,
        GroupId, GroupInvitationView, GroupView, MemberView, MessageView, PendingContactView,
        ProfileView, Retention, RetentionView, Trust,
    },
    identity::UserKey,
    wire::MessageId,
};

const MAX_VISIBLE_ERRORS: usize = 3;
/// Messages loaded when a chat opens and per scroll-up page: more than a tall window shows,
/// few enough that opening any chat is instant.
pub const CONVERSATION_PAGE: u32 = 50;
const NOTES_NAME: &str = "Notes";
/// File bytes kept in memory across all chats; older entries are dropped first.
const ATTACHMENT_CACHE_BYTES: usize = 48 * 1024 * 1024;
const ATTACHMENT_CACHE_ENTRIES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Starting,
    Onboarding,
    Main,
    Revoked,
}

/// A profile photo ready for `egui::Image`; the uri changes whenever the bytes do.
#[derive(Clone)]
pub struct AvatarImage {
    pub uri: String,
    pub bytes: Arc<[u8]>,
}

/// Bubble-sized image bytes, fetched on demand, plus the source pixel size.
///
/// A photo larger than the bubble is re-encoded down to that size. The original stays in the
/// database; Save As reads it back and does not leave it in this cache.
#[derive(Clone)]
pub struct LoadedAttachment {
    pub bytes: Arc<[u8]>,
    pub image_size: Option<(u32, u32)>,
}

/// Stable image-cache key for an attachment; matches what the bubble renders.
pub fn attachment_uri(id: &MessageId) -> String {
    format!("bytes://attachment/{}", hex(id))
}

/// One entry of the chat list (a contact, Notes or a group) and what the chat header shows.
#[derive(Clone, Copy)]
pub struct ChatTitle<'a> {
    pub conversation: ConversationId,
    /// Avatar key: the contact's user key or the group id.
    pub key: [u8; 32],
    pub name: &'a str,
    /// Orders chats without messages (contact added / group joined).
    pub since_ms: u64,
}

/// The member list page the group info panel asked for last.
pub struct MembersPage {
    pub group: GroupId,
    pub query: String,
    pub members: Vec<MemberView>,
    pub total: u32,
}

#[derive(Default)]
pub struct AppState {
    pub avatars: HashMap<UserKey, AvatarImage>,
    pub attachments: HashMap<(ConversationId, MessageId), LoadedAttachment>,
    pub(crate) attachment_order: VecDeque<(ConversationId, MessageId)>,
    pub(crate) attachment_bytes: usize,
    pub ready: bool,
    pub profile: Option<ProfileView>,
    pub contacts: Vec<ContactView>,
    pub groups: HashMap<GroupId, GroupView>,
    /// Open group invitations, newest last.
    pub invitations: Vec<GroupInvitationView>,
    pub members: Option<MembersPage>,
    pub selected: Option<ConversationId>,
    /// Chat the user just opened. The app sends [`brumm_core::api::Command::RememberOpenChat`] once.
    pub remember_open: Option<ConversationId>,
    /// Messages of opened chats only: the newest page, plus older pages loaded on scroll-up.
    pub conversations: HashMap<ConversationId, Vec<MessageView>>,
    /// Chats with more stored messages above the loaded ones.
    pub has_older: HashSet<ConversationId>,
    /// Newest message per chat, for the sidebar's preview and ordering.
    pub previews: HashMap<ConversationId, MessageView>,
    pub unread: HashMap<ConversationId, usize>,
    /// Shown once right after identity creation so the user can write it down.
    pub seed_phrase_to_show: Option<String>,
    pub invite_link: Option<String>,
    /// Inviters whose invite we accepted, still to answer (oldest first).
    pub pending_contacts: Vec<PendingContactView>,
    /// Contact requests through an introduction, waiting for Accept or Decline.
    pub contact_requests: Vec<ContactRequestView>,
    /// Shown while this fresh device waits to be linked.
    pub link_ticket: Option<String>,
    pub devices: Vec<DeviceView>,
    pub revoked: bool,
    /// Chats whose initial history is still arriving (freshly linked device): received, expected.
    pub history_sync: HashMap<ConversationId, (u32, u32)>,
    /// `Command::LogOut` was sent; the UI blocks until `Event::LoggedOut`.
    pub logging_out: bool,
    /// Opened conversations changed in bulk; the app reloads them from the core.
    pub stale_conversations: Vec<ConversationId>,
    pub connecting: bool,
    pub errors: Vec<String>,
    /// Originals waiting for the background preview thread. The UI thread does not decode them.
    pub(crate) pending_previews: VecDeque<PendingPreview>,
    /// The call ringing, running or just ended (the call bar clears an ended one).
    pub call: Option<CallView>,
    /// How long each opened (or changed) chat keeps its messages, and whose wish decided it.
    pub retentions: HashMap<ConversationId, RetentionView>,
    /// Our default for 1:1 chats without a choice of their own.
    pub default_retention: Retention,
    /// Chats pinned to the top of the list (local to this device).
    pub pinned: HashSet<ConversationId>,
}

/// One photo whose bytes arrived and still need a bubble-sized preview.
pub(crate) struct PendingPreview {
    pub conversation: ConversationId,
    pub id: MessageId,
    pub bytes: Arc<Vec<u8>>,
    pub max_edge: u32,
}

impl AppState {
    /// Loads the newest page of a chat, or as many messages as are already shown (a reload
    /// after a bulk change keeps the pages the user scrolled through).
    pub fn load_command(&self, conversation: ConversationId) -> Command {
        let loaded = self.conversations.get(&conversation).map_or(0, Vec::len);
        let limit = (loaded as u32).max(CONVERSATION_PAGE);
        Command::LoadConversation {
            conversation,
            limit: Some(limit),
        }
    }

    /// The next older page (or everything older for `all`), if any is left.
    pub fn older_command(&self, conversation: ConversationId, all: bool) -> Option<Command> {
        if !self.has_older.contains(&conversation) {
            return None;
        }
        let oldest = self.conversations.get(&conversation)?.first()?;
        Some(Command::LoadOlder {
            conversation,
            before: oldest.id,
            limit: (!all).then_some(CONVERSATION_PAGE),
        })
    }

    fn set_has_older(&mut self, conversation: ConversationId, has_older: bool) {
        if has_older {
            self.has_older.insert(conversation);
        } else {
            self.has_older.remove(&conversation);
        }
    }

    /// Any message of this chat is known (loaded, or as the sidebar preview).
    pub fn has_messages(&self, conversation: &ConversationId) -> bool {
        self.previews.contains_key(conversation)
            || self
                .conversations
                .get(conversation)
                .is_some_and(|messages| !messages.is_empty())
    }

    pub fn phase(&self) -> Phase {
        match (self.ready, &self.profile, self.revoked) {
            (false, _, _) => Phase::Starting,
            (true, _, true) => Phase::Revoked,
            (true, None, _) => Phase::Onboarding,
            (true, Some(_), _) => Phase::Main,
        }
    }

    /// The "Notes" chat is the conversation with our own user key.
    pub fn is_notes(&self, conversation: &ConversationId) -> bool {
        self.profile
            .as_ref()
            .is_some_and(|profile| conversation.direct() == Some(profile.user_key))
    }

    /// Lists the Notes chat as a pseudo-contact so it appears in the chat list from the start.
    fn ensure_notes_contact(&mut self) {
        let Some(profile) = &self.profile else { return };
        if self.contact(&profile.user_key).is_some() {
            return;
        }
        let notes = ContactView {
            user_key: profile.user_key,
            display_name: NOTES_NAME.to_owned(),
            fingerprint: profile.fingerprint.clone(),
            trust: Trust::Verified,
            added_at_ms: 0,
        };
        self.contacts.push(notes);
    }

    pub fn contact(&self, key: &UserKey) -> Option<&ContactView> {
        self.contacts
            .iter()
            .find(|contact| &contact.user_key == key)
    }

    /// The contact (or the Notes pseudo-contact) a 1:1 chat is with; `None` for groups.
    pub fn chat_contact(&self, conversation: &ConversationId) -> Option<&ContactView> {
        self.contact(&conversation.direct()?)
    }

    pub fn group(&self, conversation: &ConversationId) -> Option<&GroupView> {
        match conversation {
            ConversationId::Group(group) => self.groups.get(group),
            ConversationId::Direct(_) => None,
        }
    }

    /// Name and avatar key of a chat in the list.
    pub fn chat_title(&self, conversation: &ConversationId) -> Option<ChatTitle<'_>> {
        if let Some(group) = self.group(conversation) {
            return Some(ChatTitle {
                conversation: *conversation,
                key: group.id,
                name: &group.name,
                since_ms: 0,
            });
        }
        let contact = self.chat_contact(conversation)?;
        Some(ChatTitle {
            conversation: *conversation,
            key: contact.user_key,
            name: &contact.display_name,
            since_ms: contact.added_at_ms,
        })
    }

    /// Every chat the list shows: contacts, Notes and groups.
    pub fn chat_titles(&self) -> impl Iterator<Item = ChatTitle<'_>> {
        let direct = self
            .contacts
            .iter()
            .map(|contact| ConversationId::Direct(contact.user_key));
        let groups = self
            .groups
            .keys()
            .map(|group| ConversationId::Group(*group));
        direct
            .chain(groups)
            .filter_map(|conversation| self.chat_title(&conversation))
    }

    /// Whether the chat list has this conversation (it may be opened).
    pub fn knows_chat(&self, conversation: &ConversationId) -> bool {
        self.chat_title(conversation).is_some()
    }

    /// Selects a chat and drops cached data of the previous one; only one chat is shown at a time.
    /// A changed selection is remembered on this device.
    pub fn select(&mut self, key: ConversationId, ctx: &egui::Context) {
        self.open(key, ctx, true);
    }

    /// Shows `key` without writing it back. Used when restoring the chat saved at the last run.
    fn restore(&mut self, key: ConversationId, ctx: &egui::Context) {
        self.open(key, ctx, false);
        self.stale_conversations.push(key);
    }

    fn open(&mut self, key: ConversationId, ctx: &egui::Context, remember: bool) {
        if remember && self.selected != Some(key) {
            self.remember_open = Some(key);
        }
        self.selected = Some(key);
        self.unread.remove(&key);
        self.conversations.retain(|cached, _| *cached == key);
        let stale: Vec<(ConversationId, MessageId)> = self
            .attachments
            .keys()
            .filter(|(conversation, _)| *conversation != key)
            .copied()
            .collect();
        for id in stale {
            self.forget_attachment(id, ctx);
        }
    }

    /// Adds or updates a contact; jumps to it only when the user just connected to it.
    fn upsert_contact(&mut self, contact: ContactView, ctx: &egui::Context) {
        let key = contact.user_key;
        match self.contacts.iter_mut().find(|known| known.user_key == key) {
            Some(known) => *known = contact,
            None => self.contacts.push(contact),
        }
        self.contacts
            .sort_by_key(|contact| contact.display_name.to_lowercase());
        if std::mem::take(&mut self.connecting) {
            self.select(ConversationId::Direct(key), ctx);
        }
    }

    pub fn apply(&mut self, event: Event, ctx: &egui::Context) {
        match label_lines(event) {
            Event::Ready {
                profile,
                contacts,
                previews,
                last_opened,
                groups,
                invitations,
                default_retention,
            } => {
                self.ready = true;
                self.default_retention = default_retention;
                self.profile = profile;
                self.groups = groups.into_iter().map(|group| (group.id, group)).collect();
                self.invitations = invitations;
                self.previews = previews
                    .into_iter()
                    .filter_map(|preview| preview.last.map(|last| (preview.conversation, last)))
                    .collect();
                self.contacts = contacts;
                self.ensure_notes_contact();
                // History loads on the next frame via LoadConversation, so Ready stays a few keyed reads.
                if let Some(chat) = last_opened.filter(|chat| self.knows_chat(chat)) {
                    self.restore(chat, ctx);
                }
            }
            Event::IdentityCreated {
                profile,
                seed_phrase,
            } => {
                self.profile = Some(profile);
                self.seed_phrase_to_show = seed_phrase;
                self.ensure_notes_contact();
                self.link_ticket = None;
            }
            Event::LinkTicket { link } => self.link_ticket = Some(link),
            Event::Devices(devices) => self.devices = devices,
            Event::DeviceRevoked => self.revoked = true,
            Event::InviteCreated { link } => self.invite_link = Some(link),
            Event::ContactAdded(contact) => self.upsert_contact(contact, ctx),
            Event::ConversationsChanged(chats) => {
                for chat in chats {
                    // The open chat keeps showing its messages until the reload replaces them;
                    // dropping them would blank the chat once per synced history chunk.
                    if self.selected == Some(chat) {
                        self.stale_conversations.push(chat);
                    } else {
                        self.conversations.remove(&chat);
                    }
                }
            }
            Event::Conversation {
                conversation,
                messages,
                has_older,
                retention,
            } => {
                self.retentions.insert(conversation, retention);
                if let Some(last) = messages.last() {
                    self.remember_preview(last.clone());
                }
                self.conversations.insert(conversation, messages);
                self.set_has_older(conversation, has_older);
            }
            Event::OlderMessages {
                conversation,
                messages,
                has_older,
            } => {
                // A reload may have replaced the list meanwhile; never insert a message twice.
                let Some(loaded) = self.conversations.get_mut(&conversation) else {
                    return;
                };
                let known: HashSet<MessageId> = loaded.iter().map(|message| message.id).collect();
                let mut merged: Vec<MessageView> = messages
                    .into_iter()
                    .filter(|message| !known.contains(&message.id))
                    .collect();
                merged.append(loaded);
                *loaded = merged;
                self.set_has_older(conversation, has_older);
            }
            Event::PreviewChanged { conversation, last } => match last {
                Some(last) => {
                    self.previews.insert(conversation, last);
                }
                None => {
                    self.previews.remove(&conversation);
                }
            },
            Event::MessageAdded(message) => {
                let conversation = message.conversation;
                if self.selected != Some(conversation) {
                    *self.unread.entry(conversation).or_default() += 1;
                }
                if self.selected == Some(conversation) {
                    let has_older = self.has_older.contains(&conversation);
                    let loaded = self.conversations.entry(conversation).or_default();
                    insert_in_order(loaded, message.clone(), has_older);
                }
                self.remember_preview(message);
            }
            Event::MessageStatusChanged {
                conversation,
                id,
                status,
            } => {
                let message = self
                    .conversations
                    .get_mut(&conversation)
                    .and_then(|messages| {
                        messages.iter_mut().rev().find(|message| message.id == id)
                    });
                if let Some(message) = message {
                    message.status = status;
                }
            }
            Event::MessageEdited {
                conversation,
                id,
                text,
            } => {
                if let Some(message) = self
                    .conversations
                    .get_mut(&conversation)
                    .and_then(|messages| messages.iter_mut().rev().find(|message| message.id == id))
                {
                    message.text.clone_from(&text);
                    message.edited = true;
                }
                // Quotes of the message follow its new text.
                let quote = brumm_core::wire::Body::Text(text.clone()).snippet();
                for reply in self
                    .conversations
                    .get_mut(&conversation)
                    .into_iter()
                    .flatten()
                    .filter_map(|message| message.reply.as_mut())
                    .filter(|reply| reply.id == id)
                {
                    reply.text.clone_from(&quote);
                }
                if let Some(preview) = self
                    .previews
                    .get_mut(&conversation)
                    .filter(|preview| preview.id == id)
                {
                    preview.text = text;
                    preview.edited = true;
                }
            }
            Event::MessagesDeleted { conversation, ids } => {
                if let Some(messages) = self.conversations.get_mut(&conversation) {
                    messages.retain(|message| !ids.contains(&message.id));
                    for reply in messages
                        .iter_mut()
                        .filter_map(|message| message.reply.as_mut())
                    {
                        if ids.contains(&reply.id) {
                            reply.state = brumm_core::api::ReplyState::Deleted;
                            reply.text.clear();
                        }
                    }
                }
                for id in &ids {
                    self.forget_attachment((conversation, *id), ctx);
                }
            }
            Event::ReactionsChanged {
                conversation,
                id,
                reactions,
            } => {
                let message = self
                    .conversations
                    .get_mut(&conversation)
                    .and_then(|messages| {
                        messages.iter_mut().rev().find(|message| message.id == id)
                    });
                if let Some(message) = message {
                    message.reactions = reactions;
                }
            }
            Event::AvatarChanged { user, image } => match image {
                Some(bytes) => {
                    let uri = format!("bytes://avatar/{}-{}", hex_prefix(&user), checksum(&bytes));
                    self.avatars.insert(
                        user,
                        AvatarImage {
                            uri,
                            bytes: bytes.into(),
                        },
                    );
                }
                None => {
                    if let Some(old) = self.avatars.remove(&user) {
                        ctx.forget_image(&old.uri);
                    }
                }
            },
            Event::Attachment {
                conversation,
                id,
                data,
            } => {
                if self.is_voice_message(&conversation, &id) {
                    let loaded = LoadedAttachment {
                        bytes: arc_bytes(data),
                        image_size: None,
                    };
                    self.remember_attachment((conversation, id), loaded, ctx);
                } else {
                    self.pending_previews.push_back(PendingPreview {
                        conversation,
                        id,
                        bytes: data,
                        max_edge: crate::ui::files::preview_max_edge(ctx.pixels_per_point()),
                    });
                }
            }
            Event::ImagePreview {
                conversation,
                id,
                width,
                height,
                bytes,
            } => {
                self.remember_attachment(
                    (conversation, id),
                    LoadedAttachment {
                        bytes: arc_bytes(bytes),
                        image_size: Some((width, height)),
                    },
                    ctx,
                );
            }
            Event::HistorySync(chats) => {
                self.history_sync = chats
                    .into_iter()
                    .map(|chat| (chat.conversation, (chat.received, chat.expected)))
                    .collect();
            }
            Event::LoggedOut => {
                ctx.forget_all_images();
                *self = Self {
                    ready: true,
                    ..Self::default()
                };
            }
            Event::FileExport { name, data } => crate::web_files::download(&name, &data),
            Event::GroupChanged(group) => {
                self.groups.insert(group.id, group);
            }
            Event::RetentionChanged {
                conversation,
                retention,
            } => {
                self.retentions.insert(conversation, retention);
            }
            Event::DefaultRetention(retention) => self.default_retention = retention,
            Event::PinnedChats(chats) => self.pinned = chats.into_iter().collect(),
            Event::PendingContacts(pending) => {
                // An accept that went to the inviter's mailbox is done here; the row waits.
                if pending.iter().any(|contact| contact.posted) {
                    self.connecting = false;
                }
                self.pending_contacts = pending;
            }
            Event::ContactRequests(requests) => self.contact_requests = requests,
            Event::GroupInvitations(invitations) => self.invitations = invitations,
            Event::CallChanged(call) => self.call = Some(call),
            Event::Members {
                group,
                query,
                offset,
                members,
                total,
            } => self.apply_members(group, query, offset, members, total),
            Event::Error(error) => {
                self.connecting = false;
                self.logging_out = false;
                self.errors.push(error);
                let overflow = self.errors.len().saturating_sub(MAX_VISIBLE_ERRORS);
                self.errors.drain(..overflow);
            }
            // Answers for headless clients (brumm-host); the app never asks for them.
            Event::NewerMessages { .. } | Event::LatestMessages { .. } | Event::Message { .. } => {}
        }
    }

    /// A page of members: the first replaces the list, later ones (scrolling) extend it.
    fn apply_members(
        &mut self,
        group: GroupId,
        query: String,
        offset: u32,
        members: Vec<MemberView>,
        total: u32,
    ) {
        let page = self.members.as_mut().filter(|page| {
            page.group == group && page.query == query && page.members.len() as u32 == offset
        });
        match page {
            Some(page) if offset > 0 => {
                page.members.extend(members);
                page.total = total;
            }
            _ => {
                self.members = Some(MembersPage {
                    group,
                    query,
                    members,
                    total,
                })
            }
        }
    }

    /// Keeps the newest message per chat; older arrivals (history sync) do not move the preview back.
    fn remember_preview(&mut self, message: MessageView) {
        let newer = self
            .previews
            .get(&message.conversation)
            .is_none_or(|known| (known.sent_at_ms, known.id) <= (message.sent_at_ms, message.id));
        if newer {
            self.previews.insert(message.conversation, message);
        }
    }

    fn remember_attachment(
        &mut self,
        key: (ConversationId, MessageId),
        loaded: LoadedAttachment,
        ctx: &egui::Context,
    ) {
        self.forget_attachment(key, ctx);
        self.attachment_bytes += loaded.bytes.len();
        self.attachments.insert(key, loaded);
        self.attachment_order.push_back(key);
        while self.attachments.len() > ATTACHMENT_CACHE_ENTRIES
            || self.attachment_bytes > ATTACHMENT_CACHE_BYTES
        {
            let Some(oldest) = self.attachment_order.pop_front() else {
                break;
            };
            if let Some(dropped) = self.attachments.remove(&oldest) {
                self.attachment_bytes = self.attachment_bytes.saturating_sub(dropped.bytes.len());
                ctx.forget_image(&attachment_uri(&oldest.1));
            }
        }
    }

    fn is_voice_message(&self, conversation: &ConversationId, id: &MessageId) -> bool {
        self.conversations
            .get(conversation)
            .and_then(|messages| messages.iter().find(|message| message.id == *id))
            .and_then(|message| message.attachment.as_ref())
            .is_some_and(|attachment| brumm_core::voice::is_voice_name(&attachment.name))
    }

    pub(crate) fn take_pending_preview(&mut self) -> Option<PendingPreview> {
        self.pending_previews.pop_front()
    }

    pub(crate) fn install_attachment(
        &mut self,
        key: (ConversationId, MessageId),
        loaded: LoadedAttachment,
        ctx: &egui::Context,
    ) {
        self.remember_attachment(key, loaded, ctx);
    }

    fn forget_attachment(&mut self, key: (ConversationId, MessageId), ctx: &egui::Context) {
        if let Some(dropped) = self.attachments.remove(&key) {
            self.attachment_bytes = self.attachment_bytes.saturating_sub(dropped.bytes.len());
            self.attachment_order.retain(|entry| *entry != key);
            ctx.forget_image(&attachment_uri(&key.1));
        }
    }
}

/// Places a live arrival where the store's order (`sent_at_ms`, then arrival) puts it, so a
/// late transcript or mailbox letter does not land below newer messages until the next reload.
/// One older than the loaded page (while older pages exist) is left to `LoadOlder`.
fn insert_in_order(loaded: &mut Vec<MessageView>, message: MessageView, has_older: bool) {
    if loaded.iter().any(|known| known.id == message.id) {
        return;
    }
    let position = loaded.partition_point(|known| known.sent_at_ms <= message.sent_at_ms);
    if position == 0 && has_older && !loaded.is_empty() {
        return;
    }
    loaded.insert(position, message);
}

fn arc_bytes(data: Arc<Vec<u8>>) -> Arc<[u8]> {
    match Arc::try_unwrap(data) {
        Ok(bytes) => Arc::from(bytes),
        Err(bytes) => Arc::from(&bytes[..]),
    }
}

const HEX_PREFIX_BYTES: usize = 4;

fn hex_prefix(key: &UserKey) -> String {
    key[..HEX_PREFIX_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Cheap content fingerprint (FNV-1a) so a changed photo gets a fresh image-cache uri.
fn checksum(bytes: &[u8]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    bytes.iter().fold(FNV_OFFSET, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(FNV_PRIME)
    })
}

/// Call and disappearing-message lines arrive without text; they carry their label like any
/// message from here on, so bubbles, previews and search treat them as text.
fn label_lines(mut event: Event) -> Event {
    let label = |message: &mut MessageView| {
        if let Some(outcome) = message.call {
            message.text = crate::ui::call::line_text(message.direction, outcome);
        }
        if let Some(retention) = message.retention {
            message.text = crate::ui::retention::line_text(message.direction, retention);
        }
    };
    match &mut event {
        Event::Ready { previews, .. } => previews
            .iter_mut()
            .filter_map(|preview| preview.last.as_mut())
            .for_each(label),
        Event::Conversation { messages, .. } | Event::OlderMessages { messages, .. } => {
            messages.iter_mut().for_each(label)
        }
        Event::PreviewChanged {
            last: Some(last), ..
        } => label(last),
        Event::MessageAdded(message) => label(message),
        _ => {}
    }
    event
}

#[cfg(test)]
mod tests {
    use brumm_core::api::{ContactView, ProfileView, Trust};

    use super::*;

    const DEFAULT_VIEW: RetentionView = RetentionView {
        effective: Retention::DEFAULT,
        mine: None,
        theirs: None,
        by_them: false,
    };

    fn chat(byte: u8) -> ConversationId {
        ConversationId::Direct([byte; 32])
    }

    fn contact(chat: ConversationId, name: &str) -> ContactView {
        ContactView {
            user_key: chat.direct().expect("1:1 chat"),
            display_name: name.to_owned(),
            fingerprint: "ab".into(),
            trust: Trust::Verified,
            added_at_ms: 0,
        }
    }

    fn message(conversation: ConversationId, id: u8) -> MessageView {
        MessageView {
            id: [id; 16],
            conversation,
            direction: brumm_core::api::Direction::Incoming,
            text: "hi".into(),
            attachment: None,
            reactions: Default::default(),
            sent_at_ms: u64::from(id),
            status: brumm_core::api::DeliveryStatus::Delivered,
            sender: None,
            edited: false,
            reply: None,
            system: false,
            call: None,
            retention: None,
            contact: None,
        }
    }

    fn ready(
        state: &mut AppState,
        me: UserKey,
        contacts: Vec<ContactView>,
        last_opened: Option<ConversationId>,
    ) {
        state.apply(
            Event::Ready {
                profile: Some(ProfileView {
                    user_key: me,
                    display_name: "Ada".into(),
                    fingerprint: "cd".into(),
                }),
                contacts,
                previews: Vec::new(),
                last_opened,
                groups: Vec::new(),
                invitations: Vec::new(),
                default_retention: Retention::DEFAULT,
            },
            &egui::Context::default(),
        );
    }

    #[test]
    fn ready_reopens_saved_chat_without_writing_it_again() {
        let mut state = AppState::default();
        let me = [1; 32];
        let bob = chat(2);
        ready(&mut state, me, vec![contact(bob, "Bob")], Some(bob));
        assert_eq!(state.selected, Some(bob));
        assert_eq!(state.stale_conversations, vec![bob]);
        assert_eq!(state.remember_open, None);
    }

    #[test]
    fn an_edit_replaces_the_text_in_the_chat_and_the_preview() {
        let mut state = AppState::default();
        let bob = chat(2);
        let ctx = egui::Context::default();
        let original = message(bob, 5);
        state.conversations.insert(bob, vec![original.clone()]);
        state.previews.insert(bob, original);
        state.apply(
            Event::MessageEdited {
                conversation: bob,
                id: [5; 16],
                text: "better".into(),
            },
            &ctx,
        );
        for shown in [&state.conversations[&bob][0], &state.previews[&bob]] {
            assert_eq!(shown.text, "better");
            assert!(shown.edited);
        }
    }

    #[test]
    fn bulk_change_keeps_the_open_chat_until_it_is_reloaded() {
        let mut state = AppState::default();
        let (me, bob, carol) = ([1; 32], chat(2), chat(3));
        ready(
            &mut state,
            me,
            vec![contact(bob, "Bob"), contact(carol, "Carol")],
            Some(bob),
        );
        state.stale_conversations.clear();
        let ctx = egui::Context::default();
        for open in [bob, carol] {
            state.apply(
                Event::Conversation {
                    conversation: open,
                    messages: vec![message(open, 1)],
                    has_older: false,
                    retention: DEFAULT_VIEW,
                },
                &ctx,
            );
        }

        state.apply(Event::ConversationsChanged(vec![bob, carol]), &ctx);
        assert_eq!(
            state.conversations[&bob].len(),
            1,
            "open chat stays visible"
        );
        assert!(!state.conversations.contains_key(&carol));
        assert_eq!(state.stale_conversations, vec![bob]);
        assert!(state.has_messages(&carol), "its preview still counts");
    }

    #[test]
    fn older_pages_prepend_once_and_reloads_keep_the_loaded_extent() {
        let mut state = AppState::default();
        let (me, bob) = ([1; 32], chat(2));
        ready(&mut state, me, vec![contact(bob, "Bob")], Some(bob));
        let ctx = egui::Context::default();
        state.apply(
            Event::Conversation {
                conversation: bob,
                messages: vec![message(bob, 3), message(bob, 4)],
                has_older: true,
                retention: DEFAULT_VIEW,
            },
            &ctx,
        );
        assert!(matches!(
            state.older_command(bob, false),
            Some(Command::LoadOlder { before, limit: Some(CONVERSATION_PAGE), .. }) if before == [3; 16]
        ));

        // A duplicate (id 3) from a racing reload is not inserted twice.
        state.apply(
            Event::OlderMessages {
                conversation: bob,
                messages: vec![message(bob, 1), message(bob, 2), message(bob, 3)],
                has_older: false,
            },
            &ctx,
        );
        let ids: Vec<u8> = state.conversations[&bob].iter().map(|m| m.id[0]).collect();
        assert_eq!(ids, vec![1, 2, 3, 4]);
        assert!(state.older_command(bob, false).is_none());
        assert!(matches!(
            state.load_command(bob),
            Command::LoadConversation {
                limit: Some(CONVERSATION_PAGE),
                ..
            }
        ));
    }

    #[test]
    fn late_arrivals_take_their_sent_time_position_in_the_open_chat() {
        let mut state = AppState::default();
        let (me, bob) = ([1; 32], chat(2));
        ready(&mut state, me, vec![contact(bob, "Bob")], Some(bob));
        let ctx = egui::Context::default();
        state.apply(
            Event::Conversation {
                conversation: bob,
                messages: vec![message(bob, 10), message(bob, 20), message(bob, 30)],
                has_older: false,
                retention: DEFAULT_VIEW,
            },
            &ctx,
        );
        // A letter that was sent between two loaded messages, one that is the newest, a
        // duplicate event and one sent at the same time as a loaded one (it arrived later).
        for id in [15, 40, 15] {
            state.apply(Event::MessageAdded(message(bob, id)), &ctx);
        }
        let mut same_time = message(bob, 41);
        same_time.sent_at_ms = 20;
        state.apply(Event::MessageAdded(same_time), &ctx);
        let ids: Vec<u8> = state.conversations[&bob].iter().map(|m| m.id[0]).collect();
        assert_eq!(ids, vec![10, 15, 20, 41, 30, 40]);
        assert_eq!(state.previews[&bob].id, [40; 16]);
    }

    #[test]
    fn a_late_arrival_older_than_the_loaded_page_waits_for_load_older() {
        let mut state = AppState::default();
        let (me, bob) = ([1; 32], chat(2));
        ready(&mut state, me, vec![contact(bob, "Bob")], Some(bob));
        let ctx = egui::Context::default();
        state.apply(
            Event::Conversation {
                conversation: bob,
                messages: vec![message(bob, 10), message(bob, 20)],
                has_older: true,
                retention: DEFAULT_VIEW,
            },
            &ctx,
        );
        state.apply(Event::MessageAdded(message(bob, 5)), &ctx);
        let ids: Vec<u8> = state.conversations[&bob].iter().map(|m| m.id[0]).collect();
        assert_eq!(ids, vec![10, 20], "the gap to older pages stays closed");
    }

    #[test]
    fn ready_reopens_notes_and_skips_unknown_keys() {
        let mut state = AppState::default();
        let me = [1; 32];
        let notes = ConversationId::Direct(me);
        ready(&mut state, me, Vec::new(), Some(notes));
        assert_eq!(state.selected, Some(notes));
        assert!(state.is_notes(&notes));

        let mut state = AppState::default();
        ready(&mut state, me, Vec::new(), Some(chat(9)));
        assert_eq!(state.selected, None);
        assert!(state.stale_conversations.is_empty());
    }

    #[test]
    fn a_large_photo_keeps_only_the_preview() {
        let pixels = image::RgbImage::from_pixel(2000, 1000, image::Rgb([40, 90, 140]));
        let mut png = Vec::new();
        pixels
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("encode png");
        let source_len = png.len();
        let mut state = AppState::default();
        let conversation = chat(3);
        let id = [4; 16];
        let ctx = egui::Context::default();
        state.apply(
            Event::Attachment {
                conversation,
                id,
                data: Arc::new(png),
            },
            &ctx,
        );
        assert!(state.attachments.is_empty());
        let job = state.take_pending_preview().expect("queued");
        assert_eq!(job.bytes.len(), source_len);
        let prepared = crate::ui::files::prepare_chat_image(job.bytes.as_slice(), job.max_edge)
            .expect("image");
        let preview = prepared.preview.expect("downscaled");
        assert!(preview.len() < source_len);
        state.install_attachment(
            (conversation, id),
            LoadedAttachment {
                bytes: Arc::from(preview),
                image_size: Some(prepared.size),
            },
            &ctx,
        );
        let loaded = state.attachments.get(&(conversation, id)).expect("cached");
        assert_eq!(loaded.image_size, Some((2000, 1000)));
        assert!(loaded.bytes.len() < 64 * 1024);
        assert!(loaded.bytes.len() < source_len);
    }

    #[test]
    fn voice_message_bytes_are_cached_without_the_image_thread() {
        let mut state = AppState::default();
        let conversation = chat(5);
        let mut voice = message(conversation, 6);
        voice.text.clear();
        voice.attachment = Some(brumm_core::api::AttachmentView {
            name: brumm_core::voice::file_name("2026-12-09_10-00-00"),
            size: 3,
        });
        state.conversations.insert(conversation, vec![voice]);
        let ctx = egui::Context::default();
        state.apply(
            Event::Attachment {
                conversation,
                id: [6; 16],
                data: Arc::new(vec![1, 2, 3]),
            },
            &ctx,
        );
        assert!(state.take_pending_preview().is_none());
        let loaded = state
            .attachments
            .get(&(conversation, [6; 16]))
            .expect("cached");
        assert_eq!(&loaded.bytes[..], &[1, 2, 3]);
        assert_eq!(loaded.image_size, None);
    }
}
