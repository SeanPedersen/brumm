//! The daemon's one loop: owns the core's command sender, the attached window (at most one),
//! the notifier and the background setting. Everything else (accepting, handshakes, each
//! window's socket, the core itself) runs in tasks that report here as [`HubMsg`]s.
//!
//! Quitting (tray, window menu, window closed with background off, outdated build) first gives
//! up the socket and the instance lock, so a new daemon can start, then closes the command
//! channel and waits (capped) until the core has drained its outbox.

use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use brumm_core::{
    api::{Command, ConversationId, Event, EventSink},
    node::SHUTDOWN_DRAIN_MAX,
};
use tokio::{sync::mpsc, task::JoinHandle};

use super::{
    alerts::{self, Directory, Throttle},
    instance::InstanceLock,
    notifier::{Click, Notifier},
    tray::TrayAction,
};
use crate::desktop::{
    background_setting,
    ipc::{
        ToDaemon, ToUi,
        handshake::{self, Answer, Verified},
        read_frame,
        socket::{BoxedStream, Listener},
        token::Token,
        write_frame,
    },
    launch,
};

/// Longest the process waits for the core's drain after quitting.
const EXIT_WAIT: Duration = Duration::from_secs(SHUTDOWN_DRAIN_MAX.as_secs() + 3);
/// A failed `accept` (out of descriptors) is retried after this pause.
const ACCEPT_RETRY: Duration = Duration::from_millis(250);
/// How long a quitting daemon waits for its `Quit` to reach the window.
const SESSION_FLUSH: Duration = Duration::from_secs(1);
/// How often a watched meter is sent: the mic chain measures every 20 ms frame, the bar
/// needs no more than this.
const METER_INTERVAL: Duration = Duration::from_millis(50);
/// Repeated clicks while a window starts do not start a second one.
const WINDOW_START_GUARD: Duration = Duration::from_secs(3);

pub enum HubMsg {
    /// A window proved the token and waits for the verdict.
    Knock {
        stream: BoxedStream,
        verified: Verified,
    },
    FromWindow {
        id: u64,
        message: ToDaemon,
    },
    WindowGone {
        id: u64,
    },
    Tray(TrayAction),
    Click(Click),
    ProfileInUse(bool),
    /// The core drained its outbox, or never started.
    CoreStopped,
}

/// Events reach a newly attached window from its `Ready` on, so it never sees an event that
/// belongs after a state it has not loaded yet. Errors always pass (a core that failed to
/// open its storage never sends `Ready`).
#[derive(Default)]
struct ReadyGate {
    open: bool,
}

impl ReadyGate {
    fn pass(&mut self, event: &Event) -> bool {
        if matches!(event, Event::Ready { .. }) {
            self.open = true;
        }
        self.open || matches!(event, Event::Error(_))
    }
}

struct Window {
    id: u64,
    to_ui: mpsc::UnboundedSender<ToUi>,
    gate: ReadyGate,
    focused: bool,
    session: Option<JoinHandle<()>>,
    /// Frames of the last meter sent; `Some` while the window watches the meter.
    meter_sent: Option<u64>,
}

pub struct Setup {
    pub profile: String,
    pub data_dir: PathBuf,
    pub build: String,
    pub token: Token,
    pub instance: InstanceLock,
    pub listener: Listener,
    pub tx: mpsc::UnboundedSender<HubMsg>,
    pub rx: mpsc::UnboundedReceiver<HubMsg>,
}

struct Hub {
    profile: String,
    data_dir: PathBuf,
    build: String,
    token: Token,
    tx: mpsc::UnboundedSender<HubMsg>,
    instance: Option<InstanceLock>,
    accepting: Option<JoinHandle<()>>,
    commands: Option<mpsc::UnboundedSender<Command>>,
    window: Option<Window>,
    next_window_id: u64,
    core_ready: bool,
    core_stopped: bool,
    profile_in_use: bool,
    background: bool,
    directory: Directory,
    throttle: Throttle,
    notifier: Notifier,
    sound: brumm_audio::Controls,
    /// Where to show the window that is starting.
    pending_show: Option<Option<ConversationId>>,
    window_started_at: Option<Instant>,
    quit_deadline: Option<Instant>,
    /// The quit window's connection, still sending it `Quit`.
    closing_session: Option<JoinHandle<()>>,
}

enum Flow {
    Continue,
    Stop,
}

/// Runs until brumm quits and the core is drained (or `EXIT_WAIT` passed).
pub async fn run(setup: Setup) {
    let Setup {
        profile,
        data_dir,
        build,
        token,
        instance,
        listener,
        tx,
        mut rx,
    } = setup;
    let sound = brumm_audio::Controls::new(data_dir.join(brumm_audio::settings::FILE_NAME));
    let (command_tx, command_rx) = mpsc::unbounded_channel();
    let (event_tx, mut events) = mpsc::unbounded_channel();
    tokio::spawn(super::core::run(
        data_dir.clone(),
        sound.clone(),
        command_rx,
        EventSink::new(event_tx, || {}),
        tx.clone(),
    ));
    let clicks = tx.clone();
    let notifier = Notifier::start(std::sync::Arc::new(move |click| {
        let _ = clicks.send(HubMsg::Click(click));
    }));
    let accepting = tokio::spawn(accept_loop(listener, token, tx.clone()));
    let mut hub = Hub {
        background: background_setting::load(&data_dir),
        profile,
        data_dir,
        build,
        token,
        tx,
        instance: Some(instance),
        accepting: Some(accepting),
        commands: Some(command_tx),
        window: None,
        next_window_id: 0,
        core_ready: false,
        core_stopped: false,
        profile_in_use: false,
        directory: Directory::default(),
        throttle: Throttle::default(),
        notifier,
        sound,
        pending_show: None,
        window_started_at: None,
        quit_deadline: None,
        closing_session: None,
    };
    let mut meter_ticks = tokio::time::interval(METER_INTERVAL);
    meter_ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let deadline = hub.quit_deadline;
        let watching = hub.meter_watched();
        let flow = tokio::select! {
            Some(message) = rx.recv() => hub.handle(message),
            Some(event) = events.recv() => {
                hub.on_event(event);
                Flow::Continue
            }
            _ = meter_ticks.tick(), if watching => {
                hub.send_meter();
                Flow::Continue
            }
            _ = sleep_until(deadline), if deadline.is_some() => {
                tracing::warn!("the core did not finish draining in time");
                Flow::Stop
            }
        };
        if matches!(flow, Flow::Stop) {
            if let Some(session) = hub.closing_session.take() {
                let _ = tokio::time::timeout(SESSION_FLUSH, session).await;
            }
            return;
        }
    }
}

async fn sleep_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    }
}

impl Hub {
    fn handle(&mut self, message: HubMsg) -> Flow {
        match message {
            HubMsg::Knock { stream, verified } => self.knock(stream, verified),
            HubMsg::FromWindow { id, message } => {
                if self.window.as_ref().is_some_and(|window| window.id == id) {
                    return self.window_message(message);
                }
            }
            HubMsg::WindowGone { id } => {
                if self.window.as_ref().is_some_and(|window| window.id == id) {
                    tracing::info!(background = self.background, "window closed");
                    self.window = None;
                    if !self.background || self.core_stopped {
                        return self.quit();
                    }
                }
            }
            HubMsg::Tray(TrayAction::Open { activation_token }) => {
                self.show(None, activation_token);
            }
            HubMsg::Tray(TrayAction::Quit) => return self.quit(),
            HubMsg::Click(click) => self.show(click.conversation, click.activation_token),
            HubMsg::ProfileInUse(in_use) => {
                self.profile_in_use = in_use;
                self.to_window(ToUi::ProfileInUse(in_use));
            }
            HubMsg::CoreStopped => {
                self.core_stopped = true;
                if self.quit_deadline.is_some() || self.window.is_none() {
                    return Flow::Stop;
                }
            }
        }
        Flow::Continue
    }

    fn knock(&mut self, stream: BoxedStream, verified: Verified) {
        if self.quit_deadline.is_some() {
            return;
        }
        let answer = if verified.build != self.build {
            Answer::Outdated
        } else if self.window.is_some() {
            Answer::AlreadyOpen
        } else {
            Answer::Attached
        };
        tracing::info!(?answer, "window knocked");
        let attached = (answer == Answer::Attached).then(|| self.attach());
        if answer == Answer::AlreadyOpen {
            self.to_window(ToUi::Show { conversation: None });
        }
        let session = tokio::spawn(session(
            stream,
            self.token,
            verified,
            answer,
            attached,
            self.tx.clone(),
        ));
        if answer == Answer::Attached
            && let Some(window) = &mut self.window
        {
            window.session = Some(session);
        }
        if answer == Answer::Outdated {
            self.quit();
        }
    }

    /// Registers the window and queues what it needs before its first frame.
    fn attach(&mut self) -> (u64, mpsc::UnboundedReceiver<ToUi>) {
        let id = self.next_window_id;
        self.next_window_id += 1;
        let (to_ui, outbox) = mpsc::unbounded_channel();
        let _ = to_ui.send(ToUi::Background(self.background));
        let _ = to_ui.send(ToUi::ProfileInUse(self.profile_in_use));
        if let Some(conversation) = self.pending_show.take() {
            let _ = to_ui.send(ToUi::Show { conversation });
        }
        self.window = Some(Window {
            id,
            to_ui,
            gate: ReadyGate::default(),
            focused: false,
            session: None,
            meter_sent: None,
        });
        // Not ready yet: its own `Ready` is still to come and opens the gate.
        if self.core_ready {
            self.command(Command::Resync);
        }
        (id, outbox)
    }

    fn window_message(&mut self, message: ToDaemon) -> Flow {
        match message {
            ToDaemon::Command(command) => self.command(command),
            ToDaemon::Focused(focused) => {
                if let Some(window) = &mut self.window {
                    window.focused = focused;
                }
            }
            ToDaemon::SetBackground(enabled) => {
                self.background = enabled;
                if let Err(err) = background_setting::save(&self.data_dir, enabled) {
                    tracing::warn!(?err, "could not save the background setting");
                }
                self.to_window(ToUi::Background(enabled));
            }
            ToDaemon::Sound(text) => {
                // Loaded first, or a call's first `ensure_loaded` would overwrite this.
                self.sound.ensure_loaded();
                self.sound.set(brumm_audio::SoundSettings::parse(&text));
            }
            ToDaemon::Quit => return self.quit(),
            ToDaemon::WatchMeter(watch) => {
                // From the frames measured so far: only what the microphone measures from now on.
                let frames = self.sound.meter().frames;
                if let Some(window) = &mut self.window {
                    window.meter_sent = watch.then_some(frames);
                }
            }
        }
        Flow::Continue
    }

    fn meter_watched(&self) -> bool {
        self.window
            .as_ref()
            .is_some_and(|window| window.meter_sent.is_some())
    }

    /// Only new measurements: without a call no frames come, and nothing is sent.
    fn send_meter(&mut self) {
        let reading = self.sound.meter();
        let Some(window) = &mut self.window else {
            return;
        };
        if window.meter_sent.is_none_or(|sent| sent == reading.frames) {
            return;
        }
        window.meter_sent = Some(reading.frames);
        let _ = window.to_ui.send(ToUi::Meter(reading.into()));
    }

    fn on_event(&mut self, event: Event) {
        self.directory.observe(&event);
        if matches!(event, Event::Ready { .. }) {
            self.core_ready = true;
        }
        let focused = self.window.as_ref().is_some_and(|window| window.focused);
        if let Some(change) = alerts::alert_for(&event, &self.directory) {
            let quiet = focused && matches!(change, alerts::AlertChange::Show(_));
            if !quiet && self.throttle.allow(&change, Instant::now()) {
                self.notifier.apply(change);
            }
        }
        if let Some(window) = &mut self.window
            && window.gate.pass(&event)
        {
            let _ = window.to_ui.send(ToUi::Event(Box::new(event)));
        }
    }

    /// Brings the window up on `conversation`, starting one if none is attached.
    fn show(&mut self, conversation: Option<ConversationId>, activation_token: Option<String>) {
        if self.window.is_some() {
            self.to_window(ToUi::Show { conversation });
            return;
        }
        self.pending_show = Some(conversation);
        let now = Instant::now();
        if self
            .window_started_at
            .is_some_and(|started| now.duration_since(started) < WINDOW_START_GUARD)
        {
            return;
        }
        self.window_started_at = Some(now);
        if let Err(err) = launch::spawn_window(&self.profile, activation_token.as_deref()) {
            tracing::warn!(?err, "could not open the window");
        }
    }

    fn quit(&mut self) -> Flow {
        if self.quit_deadline.is_some() {
            return Flow::Continue;
        }
        tracing::info!("quitting");
        self.quit_deadline = Some(Instant::now() + EXIT_WAIT);
        if let Some(accepting) = self.accepting.take() {
            // Dropping the listener removes the socket file.
            accepting.abort();
        }
        self.instance = None;
        self.to_window(ToUi::Quit);
        // Dropping its sender lets the connection end once `Quit` is written.
        self.closing_session = self.window.take().and_then(|window| window.session);
        // The core sees the closed channel, drains and reports `CoreStopped`.
        self.commands = None;
        if self.core_stopped {
            return Flow::Stop;
        }
        Flow::Continue
    }

    fn command(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    fn to_window(&self, message: ToUi) {
        if let Some(window) = &self.window {
            let _ = window.to_ui.send(message);
        }
    }
}

async fn accept_loop(mut listener: Listener, token: Token, hub: mpsc::UnboundedSender<HubMsg>) {
    loop {
        let mut stream = match listener.accept().await {
            Ok(stream) => stream,
            Err(err) => {
                tracing::warn!(?err, "accepting a window failed");
                tokio::time::sleep(ACCEPT_RETRY).await;
                continue;
            }
        };
        let hub = hub.clone();
        tokio::spawn(async move {
            let challenged = tokio::time::timeout(
                handshake::TIMEOUT,
                handshake::challenge(&mut stream, &token),
            )
            .await;
            match challenged {
                Ok(Ok(verified)) => {
                    let _ = hub.send(HubMsg::Knock { stream, verified });
                }
                Ok(Err(err)) => tracing::info!(?err, "refused a connection"),
                Err(_) => tracing::info!("a connection timed out in the handshake"),
            }
        });
    }
}

/// One window's connection: the verdict, then frames both ways until either side closes.
async fn session(
    mut stream: BoxedStream,
    token: Token,
    verified: Verified,
    answer: Answer,
    attached: Option<(u64, mpsc::UnboundedReceiver<ToUi>)>,
    hub: mpsc::UnboundedSender<HubMsg>,
) {
    let welcomed = handshake::welcome(&mut stream, &token, &verified, answer).await;
    let Some((id, mut outbox)) = attached else {
        return;
    };
    if welcomed.is_ok() {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let reading = async {
            while let Ok(message) = read_frame::<ToDaemon>(&mut reader).await {
                if hub.send(HubMsg::FromWindow { id, message }).is_err() {
                    return;
                }
            }
        };
        let writing = async {
            while let Some(message) = outbox.recv().await {
                if write_frame(&mut writer, &message).await.is_err() {
                    return;
                }
            }
        };
        tokio::select! {
            () = reading => {}
            () = writing => {}
        }
    }
    let _ = hub.send(HubMsg::WindowGone { id });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::ipc::token;

    const BUILD: &str = "test build";

    async fn knock(data_dir: &std::path::Path, build: &str) -> (Answer, BoxedStream) {
        let mut stream = crate::desktop::ipc::socket::connect(data_dir)
            .await
            .unwrap();
        let answer = handshake::connect(&mut stream, data_dir, build)
            .await
            .unwrap();
        (answer, stream)
    }

    /// The next message that is not a core event.
    async fn next_control(window: &mut BoxedStream) -> ToUi {
        loop {
            match read_frame(window).await.unwrap() {
                ToUi::Event(_) => continue,
                other => return other,
            }
        }
    }

    /// A whole daemon loop with a real core (no identity, so no network) and real sockets.
    #[tokio::test(flavor = "multi_thread")]
    async fn window_attaches_gets_ready_and_quits_the_daemon() {
        let data_dir = std::env::temp_dir().join(format!("brumm-hub-{}", std::process::id()));
        std::fs::create_dir_all(&data_dir).unwrap();
        let instance = InstanceLock::try_acquire(&data_dir).unwrap().unwrap();
        assert!(InstanceLock::try_acquire(&data_dir).unwrap().is_none());
        let (tx, rx) = mpsc::unbounded_channel();
        let daemon = tokio::spawn(run(Setup {
            profile: "test".into(),
            data_dir: data_dir.clone(),
            build: BUILD.into(),
            token: token::renew(&data_dir).unwrap(),
            instance,
            listener: Listener::bind(&data_dir).unwrap(),
            tx,
            rx,
        }));

        let (answer, mut window) = knock(&data_dir, BUILD).await;
        assert_eq!(answer, Answer::Attached);
        assert!(matches!(
            read_frame(&mut window).await.unwrap(),
            ToUi::Background(true)
        ));
        assert!(matches!(
            read_frame(&mut window).await.unwrap(),
            ToUi::ProfileInUse(false)
        ));
        let ToUi::Event(event) = read_frame(&mut window).await.unwrap() else {
            panic!("expected the core's first event");
        };
        assert!(matches!(*event, Event::Ready { profile: None, .. }));

        let (second, _) = knock(&data_dir, BUILD).await;
        assert_eq!(second, Answer::AlreadyOpen);
        assert!(matches!(
            next_control(&mut window).await,
            ToUi::Show { conversation: None }
        ));

        // No call, no microphone frames: watching the meter sends nothing.
        write_frame(&mut window, &ToDaemon::WatchMeter(true))
            .await
            .unwrap();
        tokio::time::sleep(METER_INTERVAL * 3).await;
        write_frame(&mut window, &ToDaemon::Quit).await.unwrap();
        assert!(matches!(next_control(&mut window).await, ToUi::Quit));
        tokio::time::timeout(EXIT_WAIT, daemon)
            .await
            .unwrap()
            .unwrap();
        // Given up at once, so the next daemon can start while this one drains.
        assert!(InstanceLock::try_acquire(&data_dir).unwrap().is_some());
        std::fs::remove_dir_all(&data_dir).unwrap();
    }

    #[test]
    fn gate_opens_at_ready_but_lets_errors_through() {
        let mut gate = ReadyGate::default();
        assert!(!gate.pass(&Event::LoggedOut));
        assert!(gate.pass(&Event::Error("disk full".into())));
        let ready = Event::Ready {
            profile: None,
            contacts: Vec::new(),
            previews: Vec::new(),
            last_opened: None,
            groups: Vec::new(),
            invitations: Vec::new(),
            default_retention: brumm_core::api::Retention::DEFAULT,
        };
        assert!(gate.pass(&ready));
        assert!(gate.pass(&Event::LoggedOut));
    }
}
