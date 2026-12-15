//! The node actor: single owner of the store, the E2EE state and the transport. It
//! serializes UI commands, inbound peer frames and results of background network tasks into
//! one loop, so state changes (including Olm ratchets) never race.
//!
//! Submodules split the behaviour by concern:
//! - [`commands`]: identity creation and UI commands
//! - [`contacts`]: invite handshake (both sides)
//! - [`linking`]: adding / removing devices of our own identity (both sides)
//! - [`delivery`]: per-device outbox, fan-out, acks and the Nostr mailbox fallback
//! - [`inbound`]: decrypting and applying envelopes from peers (direct or via mailbox)
//! - [`reconcile`]: periodic consistency check between own devices (repairs any gap)
//! - [`groups`]: group chats (op log, epochs, gossip, catch-up), SPEC.md §14
//! - [`calls`]: voice calls (signalling, media connection, call lines), SPEC.md §16

#[cfg(not(target_family = "wasm"))]
mod push;

mod calls;
pub use calls::CallTiming;
mod commands;
mod contacts;
mod delivery;
mod drain;
mod edits;
pub use drain::SHUTDOWN_DRAIN_MAX;
mod groups;
pub use groups::GroupTiming;
mod history_sync;
mod inbound;
mod introductions;
mod linking;
mod logout;
mod posting;
mod presence;
mod reconcile;
mod retention;

use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use iroh::{EndpointId, SecretKey};
use n0_future::{
    task,
    time::{self, Instant},
};
use tokio::sync::mpsc;
use vodozemac::olm::Session;

use crate::{
    api::{Command, ConversationId, DeviceView, Event, EventSink, GroupId, ProfileView},
    call::audio::CallAudio,
    e2ee::DeviceCrypto,
    identity::{DeviceList, Profile, UserIdentity, UserKey, fingerprint},
    link::LinkTicket,
    mailbox::{self, GroupLetter, Mailbox, MailboxDelivery},
    store::Store,
    transport::{InboundCall, InboundRequest, Transport},
    wire::{EnvelopeId, Reply},
};

const DATABASE_FILE: &str = "brumm.db";
const DEFAULT_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// Short enough that a 1-day chat's messages disappear close to their time.
const PRUNE_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// How long a seen ciphertext is remembered (re-acking duplicates instead of failing to decrypt).
const SEEN_CIPHERTEXT_WINDOW_MS: u64 = 60 * 24 * 60 * 60 * 1000;
const INBOUND_QUEUE: usize = 64;
/// Gossip events waiting for the actor (a busy group delivers in bursts).
const GOSSIP_QUEUE: usize = 1024;
/// How often group timers (rekeys, key requests, catch-up) are checked.
const GROUP_TICK: Duration = Duration::from_secs(1);

pub struct NodeConfig {
    pub data_dir: PathBuf,
    /// How often undelivered envelopes are resent.
    pub retry_interval: Duration,
    /// Nostr relays this device receives offline letters on (published in its device entry).
    pub mailbox_relays: Vec<String>,
    /// Minimum time between two consistency checks with the same own device.
    pub reconcile_interval: Duration,
    /// Called once the shutdown drain is over (everything unsent is on the relays), before the
    /// slower graceful network teardown, so a host can let its process end at that point.
    pub on_drained: Option<Box<dyn FnOnce() + Send>>,
    pub group_timing: GroupTiming,
    /// Microphone and speaker for voice calls; `None` where calls are not supported yet.
    pub call_audio: Option<Arc<dyn CallAudio>>,
    pub call_timing: CallTiming,
    #[cfg(not(target_family = "wasm"))]
    pub push_gateway: Option<crate::push::Gateway>,
}

impl NodeConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            retry_interval: DEFAULT_RETRY_INTERVAL,
            mailbox_relays: mailbox::default_relays(),
            reconcile_interval: reconcile::DEFAULT_RECONCILE_INTERVAL,
            on_drained: None,
            group_timing: GroupTiming::default(),
            call_audio: None,
            call_timing: CallTiming::default(),
            #[cfg(not(target_family = "wasm"))]
            push_gateway: crate::push::Gateway::configured(),
        }
    }
}

/// Runs the node until the command channel closes.
pub async fn run(
    mut config: NodeConfig,
    mut commands: mpsc::UnboundedReceiver<Command>,
    events: EventSink,
) {
    let mut node = match Node::open(&config, events.clone()) {
        Ok(node) => node,
        Err(err) => {
            events.emit(Event::Error(format!("failed to open storage: {err:#}")));
            return;
        }
    };
    node.start().await;

    let mut retry = time::interval(config.retry_interval);
    let mut prune = time::interval(PRUNE_INTERVAL);
    let mut reconcile = time::interval(config.reconcile_interval);
    let mut group_tick = time::interval(GROUP_TICK);
    loop {
        let result = tokio::select! {
            command = commands.recv() => match command {
                Some(command) => node.handle_command(command).await,
                None => break,
            },
            Some(request) = node.inbound_rx.recv() => {
                node.handle_inbound(request);
                Ok(())
            }
            Some(call) = node.calls_rx.recv() => node.receive_call_connection(call),
            Some(outcome) = node.outcomes_rx.recv() => node.handle_outcome(outcome),
            Some(letter) = node.letters_rx.recv() => node.receive_letter(letter),
            Some(letter) = node.group_letters_rx.recv() => node.receive_group_letter(letter),
            Some(event) = node.gossip_rx.recv() => node.handle_gossip(event),
            _ = group_tick.tick() => node.group_tick(),
            _ = retry.tick() => node.retry_tick(),
            _ = prune.tick() => node.prune(),
            _ = reconcile.tick() => node.reconcile_tick(),
        };
        node.report(result);
        if node.logout_ready() {
            node = match node.finish_logout().await {
                Ok(fresh) => fresh,
                Err(err) => {
                    events.emit(Event::Error(format!("logging out failed: {err:#}")));
                    return;
                }
            };
        }
    }
    node.drain_outbox().await;
    if let Some(on_drained) = config.on_drained.take() {
        on_drained();
    }
    node.shutdown().await;
}

/// Own identity, keys and network; exists once this device belongs to an identity.
struct Me {
    user: UserIdentity,
    /// The device's secret key bytes (group keys and signatures derive from it).
    device_secret: [u8; 32],
    /// Own display name and current signed device list.
    profile: Profile,
    device_id: EndpointId,
    crypto: DeviceCrypto,
    transport: Arc<Transport>,
    /// `None` if no relay was reachable at startup (direct delivery still works).
    mailbox: Option<Arc<Mailbox>>,
    revoked: bool,
}

impl Me {
    fn user_key(&self) -> UserKey {
        self.user.public()
    }

    /// The Notes chat: the conversation keyed by our own user key.
    fn notes(&self) -> ConversationId {
        ConversationId::Direct(self.user_key())
    }

    fn own_entry(&self) -> &crate::identity::DeviceEntry {
        self.profile
            .devices
            .entry(&self.device_id)
            .expect("own device is always in own list")
    }
}

/// A fresh device waiting for an existing device to link it.
struct LinkTarget {
    device_secret: SecretKey,
    crypto: DeviceCrypto,
    transport: Arc<Transport>,
    ticket: LinkTicket,
}

/// A link we initiated, waiting for the new device's ack.
struct PendingLink {
    session: Session,
    devices: DeviceList,
    link_secret: [u8; 16],
}

/// Results of network work spawned off the actor loop.
enum Outcome {
    Hello {
        route: Box<contacts::HelloRoute>,
        /// The Hello sent, to post by mailbox if the inviter is unreachable.
        hello: crate::crypto::Sealed,
        reply: Result<Reply>,
    },
    HelloPosted {
        device: EndpointId,
        result: Result<()>,
    },
    Link {
        device: EndpointId,
        reply: Result<Reply>,
    },
    Delivery {
        device: EndpointId,
        envelope_id: EnvelopeId,
        reply: Result<Reply>,
    },
    Mailboxed {
        device: EndpointId,
        envelope_id: EnvelopeId,
        result: Result<()>,
    },
    /// A phone woken by push had its chance to ack an envelope directly.
    DirectGraceOver {
        device: EndpointId,
        envelope_id: EnvelopeId,
    },
    /// Reply to an envelope sent without the outbox ([`Node::send_direct`]).
    Direct {
        device: EndpointId,
        sealed_at_ms: u64,
        reply: Result<Reply>,
    },
    MailboxReady(Arc<Mailbox>),
    /// A mailbox relay came (back) up.
    RelaysUp,
    /// A group unit reached a gossip neighbour or a relay (or neither).
    GroupPublished {
        group: GroupId,
        id: [u8; 32],
        delivered: bool,
    },
    /// Units a member device had and we lacked.
    GroupCaughtUp {
        group: GroupId,
        units: Vec<Vec<u8>>,
    },
    GroupCatchUpDone {
        group: GroupId,
    },
    GroupBlob {
        group: GroupId,
        hash: [u8; 32],
        offset: u64,
        data: Option<Vec<u8>>,
        purpose: groups::BlobPurpose,
    },
    /// An op log fetched from a member for a pending welcome or sync (`None`: nobody had it).
    GroupLogFetched {
        group: GroupId,
        log: Option<Box<crate::group::join::OpLog>>,
        /// The member device that served it.
        from: Option<[u8; 32]>,
    },
    /// A set of log chunk letters went out (counted in `group_posting`, so a quit waits).
    LogChunksPosted,
    /// The log-out grace period ended; erase now even if some announcements are still pending.
    LogoutDeadline,
    /// Reply to a call signal sent to `device`.
    CallSignal {
        device: EndpointId,
        signal: crate::wire::CallSignal,
        sealed_at_ms: u64,
        /// Already sent again on a fresh session once.
        retried: bool,
        reply: Result<Reply>,
    },
    /// Our media connection to the caller (we answered).
    CallDialed {
        call: crate::wire::CallId,
        result: Result<iroh::endpoint::Connection>,
    },
    CallMediaEnded {
        call: crate::wire::CallId,
    },
    CallTimer {
        call: crate::wire::CallId,
        timer: crate::call::session::Timer,
    },
    /// An offer posted to a callee device's mailbox (it was unreachable directly).
    CallOfferPosted {
        device: EndpointId,
        call: crate::wire::CallId,
        result: Result<()>,
    },
}

struct Node {
    store: Store,
    events: EventSink,
    mailbox_relays: Vec<String>,
    me: Option<Me>,
    link_target: Option<LinkTarget>,
    pending_links: HashMap<EndpointId, PendingLink>,
    in_flight: HashSet<(EndpointId, EnvelopeId)>,
    /// Queued envelopes their device answered without an ack, and when to try again.
    refused: HashMap<(EndpointId, EnvelopeId), crate::backoff::Retry>,
    retry_backoff: crate::backoff::Backoff,
    /// Envelopes on their way to a mailbox (queue, posts in flight, backoff).
    posting: posting::Posting,
    /// When we last restarted the session to a device that could not decrypt (Unix ms).
    fresh_sessions: HashMap<EndpointId, u64>,
    reconcile: reconcile::ReconcileState,
    reconcile_interval: Duration,
    /// `sent_at_ms` of the last message written here: the next one is strictly later, so a
    /// burst keeps its order on every device (a tie would fall back to arrival order).
    last_written_ms: u64,
    inbound_tx: mpsc::Sender<InboundRequest>,
    inbound_rx: mpsc::Receiver<InboundRequest>,
    outcomes_tx: mpsc::UnboundedSender<Outcome>,
    outcomes_rx: mpsc::UnboundedReceiver<Outcome>,
    letters_tx: mpsc::Sender<MailboxDelivery>,
    letters_rx: mpsc::Receiver<MailboxDelivery>,
    /// Set by `Command::LogOut`: the node only finishes network work, then erases itself.
    logging_out: bool,
    logout_deadline_passed: bool,
    /// Groups used since start (loaded on use).
    groups: HashMap<GroupId, groups::GroupRuntime>,
    group_timing: GroupTiming,
    gossip_tx: mpsc::Sender<groups::GossipEvent>,
    gossip_rx: mpsc::Receiver<groups::GossipEvent>,
    group_letters_tx: mpsc::Sender<GroupLetter>,
    group_letters_rx: mpsc::Receiver<GroupLetter>,
    /// Per own group unit in flight: its letter tag seed and the message it ticks.
    group_tags: groups::UnitTags,
    /// Group sends (gossip or relay) still running.
    group_posting: usize,
    /// Rekey slots fetched from members, until the rekey is opened.
    group_slots: HashMap<(GroupId, [u8; 32]), (u64, Vec<u8>)>,
    /// Op logs being fetched for pending welcomes and syncs.
    pending_fetches: groups::PendingFetches,
    /// The call ringing or running (one at a time).
    call: Option<calls::ActiveCall>,
    call_audio: Option<Arc<dyn CallAudio>>,
    call_timing: CallTiming,
    #[cfg(not(target_family = "wasm"))]
    push_gateway: Option<crate::push::Gateway>,
    /// The APNs token last registered, to register again when the accepted senders change.
    #[cfg(not(target_family = "wasm"))]
    push_token: Option<String>,
    calls_tx: mpsc::Sender<InboundCall>,
    calls_rx: mpsc::Receiver<InboundCall>,
}

impl Node {
    fn open(config: &NodeConfig, events: EventSink) -> Result<Self> {
        #[cfg(not(target_family = "wasm"))]
        std::fs::create_dir_all(&config.data_dir)?;
        let store = Store::open(&config.data_dir.join(DATABASE_FILE))?;
        let mut node = Self::with_store(
            store,
            events,
            config.mailbox_relays.clone(),
            config.reconcile_interval,
        );
        node.group_timing = config.group_timing;
        node.retry_backoff = delivery::retry_backoff(config.retry_interval);
        node.call_audio = config.call_audio.clone();
        node.call_timing = config.call_timing;
        #[cfg(not(target_family = "wasm"))]
        {
            node.push_gateway = config.push_gateway.clone();
        }
        Ok(node)
    }

    /// Fresh in-memory state over an opened store. New channels, so results of network tasks
    /// spawned by an earlier node (before a log-out) are dropped.
    fn with_store(
        store: Store,
        events: EventSink,
        mailbox_relays: Vec<String>,
        reconcile_interval: Duration,
    ) -> Self {
        let (inbound_tx, inbound_rx) = mpsc::channel(INBOUND_QUEUE);
        let (outcomes_tx, outcomes_rx) = mpsc::unbounded_channel();
        let (letters_tx, letters_rx) = mpsc::channel(INBOUND_QUEUE);
        let (gossip_tx, gossip_rx) = mpsc::channel(GOSSIP_QUEUE);
        let (group_letters_tx, group_letters_rx) = mpsc::channel(INBOUND_QUEUE);
        let (calls_tx, calls_rx) = mpsc::channel(INBOUND_QUEUE);
        Self {
            store,
            events,
            mailbox_relays,
            me: None,
            link_target: None,
            pending_links: HashMap::new(),
            in_flight: HashSet::new(),
            refused: HashMap::new(),
            retry_backoff: delivery::retry_backoff(DEFAULT_RETRY_INTERVAL),
            posting: posting::Posting::default(),
            fresh_sessions: HashMap::new(),
            reconcile: reconcile::ReconcileState::default(),
            reconcile_interval,
            last_written_ms: 0,
            inbound_tx,
            inbound_rx,
            outcomes_tx,
            outcomes_rx,
            letters_tx,
            letters_rx,
            logging_out: false,
            logout_deadline_passed: false,
            groups: HashMap::new(),
            group_timing: GroupTiming::default(),
            gossip_tx,
            gossip_rx,
            group_letters_tx,
            group_letters_rx,
            group_tags: HashMap::new(),
            group_posting: 0,
            group_slots: HashMap::new(),
            pending_fetches: groups::PendingFetches::default(),
            call: None,
            call_audio: None,
            call_timing: CallTiming::default(),
            #[cfg(not(target_family = "wasm"))]
            push_gateway: None,
            #[cfg(not(target_family = "wasm"))]
            push_token: None,
            calls_tx,
            calls_rx,
        }
    }

    /// Connects to our mailbox relays in the background; reports back via `Outcome::MailboxReady`.
    /// Failure is logged, not fatal: direct delivery still works.
    fn start_mailbox(&self, device_secret: &SecretKey, relays: Vec<String>) {
        let since = self.store.mailbox_since().ok().flatten();
        let secret = device_secret.to_bytes();
        let letters = self.letters_tx.clone();
        let group_letters = self.group_letters_tx.clone();
        let outcomes = self.outcomes_tx.clone();
        task::spawn(async move {
            match Mailbox::start(&secret, &relays, since, letters, group_letters).await {
                Ok(mailbox) => {
                    let _ = outcomes.send(Outcome::MailboxReady(mailbox));
                }
                Err(err) => tracing::warn!(
                    ?err,
                    "mailbox unavailable; offline delivery disabled for this session"
                ),
            }
        });
    }

    /// [`Command::Resume`]: reconnects the mailbox to fetch letters missed while the app was
    /// suspended, has iroh re-check the network (its sockets may have died meanwhile), and
    /// retries the outbox right away instead of at the next tick.
    fn resume(&mut self) -> Result<()> {
        let Some(me) = self.me.as_ref() else {
            return Ok(());
        };
        let transport = me.transport.clone();
        task::spawn(async move { transport.network_change().await });
        if let Some(mailbox) = me.mailbox.clone() {
            let since = self.store.mailbox_since()?;
            task::spawn(async move {
                if let Err(err) = mailbox.reconnect(since).await {
                    tracing::info!(?err, "mailbox reconnect failed");
                }
            });
        }
        self.flush_outbox()
    }

    async fn start(&mut self) {
        let started = Instant::now();
        let loaded = self.load_me().await;
        self.report(loaded);
        self.emit_snapshot();
        tracing::info!(elapsed_ms = started.elapsed().as_millis(), "storage ready");
        let flushed = self.flush_outbox();
        self.report(flushed);
        let groups = self.start_groups();
        self.report(groups);
    }

    /// What a UI needs to show the app: [`Event::Ready`] and the state events right after it.
    /// Sent at start and again for [`Command::Resync`].
    fn emit_snapshot(&mut self) {
        let contacts = self.store.contacts().unwrap_or_default();
        let previews = self.store.conversation_previews().unwrap_or_default();
        let profile = self.me.as_ref().map(|me| profile_view(&me.profile));
        // One primary-key read. The conversation itself loads later, after Ready.
        let last_opened = self.store.last_opened().unwrap_or(None);
        let groups = self.store.group_views().unwrap_or_default();
        let invitations = self.store.invitations().unwrap_or_default();
        let default_retention = self
            .store
            .default_retention()
            .unwrap_or_default()
            .map_or(crate::retention::Retention::DEFAULT, |default| {
                default.retention
            });
        self.events.emit(Event::Ready {
            profile,
            contacts,
            previews,
            last_opened,
            groups,
            invitations,
            default_retention,
        });
        for (user, image) in self.store.avatars().unwrap_or_default() {
            self.emit_avatar(&user, &image);
        }
        self.emit_pinned();
        self.emit_pending_contacts();
        self.emit_contact_requests();
        self.emit_devices();
        let syncing = self.refresh_history_sync();
        self.report(syncing);
        if self.me.as_ref().is_some_and(|me| me.revoked) {
            self.events.emit(Event::DeviceRevoked);
        }
        if let Some(target) = &self.link_target {
            self.events.emit(Event::LinkTicket {
                link: target.ticket.to_link(),
            });
        }
        self.reemit_call();
    }

    async fn load_me(&mut self) -> Result<()> {
        let Some(stored) = self.store.load_identity()? else {
            return Ok(());
        };
        let revoked = self.store.is_revoked()?;
        let user = UserIdentity::from_phrase(&stored.seed_phrase)?;
        let crypto = DeviceCrypto::load(&stored.olm_account, &stored.device_secret.to_bytes())?;
        let transport = Transport::start(
            stored.device_secret.clone(),
            self.inbound_tx.clone(),
            self.calls_tx.clone(),
        );
        let device_id = stored.device_secret.public();
        let relays = stored
            .profile
            .devices
            .entry(&device_id)
            .map(|entry| entry.mailbox.relays.clone())
            .unwrap_or_else(|| self.mailbox_relays.clone());
        if !revoked {
            self.start_mailbox(&stored.device_secret, relays);
        }
        self.me = Some(Me {
            user,
            device_secret: stored.device_secret.to_bytes(),
            profile: stored.profile,
            device_id,
            crypto,
            transport,
            mailbox: None,
            revoked,
        });
        Ok(())
    }

    async fn shutdown(self) {
        shutdown_network(self.me, self.link_target).await;
    }

    fn report(&self, result: Result<()>) {
        if let Err(err) = result {
            tracing::warn!(?err, "node error");
            self.events.emit(Event::Error(format!("{err:#}")));
        }
    }

    fn me(&self) -> Result<&Me> {
        self.me.as_ref().context("create an identity first")
    }

    /// Identity that is allowed to act (not revoked).
    fn active_me(&self) -> Result<&Me> {
        let me = self.me()?;
        anyhow::ensure!(!me.revoked, "this device was removed from your account");
        Ok(me)
    }

    /// Who may send us push alerts changed (a contact, an invite, an awaited answer): the
    /// gateway registration follows. A failure only costs alerts, so it is logged.
    fn push_senders_changed(&mut self) {
        #[cfg(not(target_family = "wasm"))]
        if let Err(err) = self.refresh_push() {
            tracing::debug!(?err, "could not refresh the push registration");
        }
    }

    /// One keyed-table read; sorted so the event is deterministic.
    fn emit_pinned(&self) {
        let mut pinned: Vec<_> = self
            .store
            .pinned_set()
            .unwrap_or_default()
            .into_iter()
            .collect();
        pinned.sort();
        self.events.emit(Event::PinnedChats(pinned));
    }

    fn emit_devices(&self) {
        let Some(me) = &self.me else { return };
        let seen = self.store.devices_seen().unwrap_or_else(|err| {
            tracing::warn!(?err, "reading device sightings failed");
            Default::default()
        });
        let devices = me
            .profile
            .devices
            .entries
            .iter()
            .map(|entry| DeviceView {
                device_id: *entry.device_id().as_bytes(),
                label: entry.label.clone(),
                added_at_ms: entry.cert.issued_at_ms,
                this_device: entry.device_id() == me.device_id,
                last_seen_ms: seen.get(entry.device_id().as_bytes()).copied(),
            })
            .collect();
        self.events.emit(Event::Devices(devices));
    }

    fn prune(&self) -> Result<()> {
        if self.me.is_none() {
            return Ok(());
        }
        self.prune_messages()?;
        let now = crate::clock::now_ms();
        self.store
            .prune_seen_ciphertexts(now.saturating_sub(SEEN_CIPHERTEXT_WINDOW_MS))?;
        let log_cutoff = now.saturating_sub(groups::LOG_SERVE_WINDOW_MS);
        self.store.prune_group_log(log_cutoff)?;
        for group in self.store.active_group_ids()? {
            self.store
                .cap_group_log(&group, groups::GROUP_LOG_CAP_BYTES)?;
        }
        self.store.prune_blobs(log_cutoff)?;
        self.store
            .prune_epochs(now.saturating_sub(crate::group::keys::EPOCH_GRACE_MS))?;
        Ok(())
    }

    fn handle_outcome(&mut self, outcome: Outcome) -> Result<()> {
        match outcome {
            Outcome::Hello {
                route,
                hello,
                reply,
            } => self.finish_hello(*route, hello, reply),
            Outcome::HelloPosted { device, result } => self.finish_hello_post(device, result),
            Outcome::Link { device, reply } => self.finish_link(device, reply),
            Outcome::Delivery {
                device,
                envelope_id,
                reply,
            } => self.finish_delivery(device, envelope_id, reply),
            Outcome::Mailboxed {
                device,
                envelope_id,
                result,
            } => self.finish_mailboxing(device, envelope_id, result),
            // A no-op once acked (dequeued) or already mailboxed.
            Outcome::DirectGraceOver {
                device,
                envelope_id,
            } => self.post_to_mailbox(device, envelope_id),
            Outcome::Direct {
                device,
                sealed_at_ms,
                reply,
            } => self.finish_direct(device, sealed_at_ms, reply),
            Outcome::MailboxReady(mailbox) => {
                let outcomes = self.outcomes_tx.clone();
                mailbox.on_relays_up(Box::new(move || {
                    let _ = outcomes.send(Outcome::RelaysUp);
                }));
                if let Some(me) = self.me.as_mut() {
                    me.mailbox = Some(mailbox);
                }
                self.update_group_tags()?;
                // Group units that found neither a neighbour nor a mailbox go to the relays now.
                self.drain_groups()
            }
            Outcome::RelaysUp => self.relays_up(),
            Outcome::GroupPublished {
                group,
                id,
                delivered,
            } => self.finish_group_publish(group, id, delivered),
            Outcome::GroupCaughtUp { group, units } => self.finish_catch_up(group, units),
            Outcome::GroupCatchUpDone { group } => {
                self.catch_up_done(group);
                Ok(())
            }
            Outcome::GroupBlob {
                group,
                hash,
                offset,
                data,
                purpose,
            } => self.finish_blob(group, hash, offset, data, purpose),
            Outcome::GroupLogFetched { group, log, from } => {
                self.finish_log_fetch(group, log, from)
            }
            Outcome::LogChunksPosted => {
                self.group_posting = self.group_posting.saturating_sub(1);
                Ok(())
            }
            Outcome::LogoutDeadline => {
                self.logout_deadline_passed = true;
                Ok(())
            }
            Outcome::CallSignal {
                device,
                signal,
                sealed_at_ms,
                retried,
                reply,
            } => self.finish_call_signal(device, signal, sealed_at_ms, retried, reply),
            Outcome::CallDialed { call, result } => self.finish_call_dial(call, result),
            Outcome::CallMediaEnded { call } => self.finish_call_media(call),
            Outcome::CallTimer { call, timer } => self.finish_call_timer(call, timer),
            Outcome::CallOfferPosted {
                device,
                call,
                result,
            } => self.finish_call_offer_post(device, call, result),
        }
    }
}

async fn shutdown_network(me: Option<Me>, link_target: Option<LinkTarget>) {
    if let Some(mailbox) = me.as_ref().and_then(|me| me.mailbox.as_ref()) {
        mailbox.shutdown().await;
    }
    let transport = match (me, link_target) {
        (Some(me), _) => me.transport,
        (None, Some(target)) => target.transport,
        (None, None) => return,
    };
    transport.shutdown().await;
}

/// Next device-list sequence number: strictly increasing, and time-based so that a device
/// restored from the seed phrase supersedes lists it never saw.
fn next_seq(current: u64) -> u64 {
    crate::clock::now_ms_after(current)
}

impl Node {
    /// Timestamp for a message written on this device now (see `last_written_ms`).
    pub(super) fn next_written_ms(&mut self) -> u64 {
        self.last_written_ms = crate::clock::now_ms_after(self.last_written_ms);
        self.last_written_ms
    }
}

fn profile_view(profile: &Profile) -> ProfileView {
    let user_key = profile.user_key();
    ProfileView {
        user_key,
        display_name: profile.display_name.clone(),
        fingerprint: fingerprint(&user_key),
    }
}
