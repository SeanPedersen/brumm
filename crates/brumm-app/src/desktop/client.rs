//! The window's side of the link: finds the daemon (starting it when none answers), keeps the
//! connection, and reattaches if the daemon goes away unasked (crash, update).
//!
//! [`open`] runs before the window exists: if another window of this profile is open, the daemon
//! brings that one up and this process ends without showing anything.

use std::{
    path::{Path, PathBuf},
    sync::mpsc as std_mpsc,
    time::{Duration, Instant},
};

use brumm_core::api::{ConversationId, Event};
use tokio::{runtime::Runtime, sync::mpsc};

use super::{
    ipc::{
        ToDaemon, ToUi,
        handshake::{self, Answer},
        read_frame,
        socket::{self, BoxedStream},
        write_frame,
    },
    launch,
};

/// A healthy daemon answers within milliseconds; a hung one must not hold the window back.
const PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Pause between connection attempts while the daemon starts.
const CONNECT_RETRY: Duration = Duration::from_millis(50);
/// A daemon that was started but never answered is started again after this.
const RESPAWN_INTERVAL: Duration = Duration::from_secs(3);

/// What the link reports to the window.
pub enum FromLink {
    Event(Box<Event>),
    ProfileInUse(bool),
    Background(bool),
    Show(Option<ConversationId>),
    Meter(brumm_audio::MeterReading),
    /// Close the window: brumm quits, or another window of the profile is open.
    Close,
    /// Connected to a new daemon: forget the old state, its `Ready` follows.
    Reattached,
}

/// A connection prepared before the window opens.
pub struct Opened {
    runtime: Runtime,
    data_dir: PathBuf,
    build: String,
    attached: Option<BoxedStream>,
    spawner: Spawner,
}

/// `None` when another window of this profile is already open (the daemon shows it).
pub fn open(data_dir: &Path, profile: &str) -> anyhow::Result<Option<Opened>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let build = super::build_fingerprint();
    let mut spawner = Spawner::new(profile);
    let first = runtime.block_on(async {
        tokio::time::timeout(PROBE_TIMEOUT, attempt(data_dir, &build))
            .await
            .unwrap_or(Attempt::Unavailable)
    });
    let attached = match first {
        Attempt::Attached(stream) => Some(stream),
        Attempt::AlreadyOpen => return Ok(None),
        Attempt::Unavailable => {
            spawner.spawn_if_due(Instant::now());
            None
        }
    };
    Ok(Some(Opened {
        runtime,
        data_dir: data_dir.to_owned(),
        build,
        attached,
        spawner,
    }))
}

impl Opened {
    /// Runs the link on its own thread until the window drops `commands` (or must close).
    pub fn start(
        self,
        commands: mpsc::UnboundedReceiver<ToDaemon>,
        to_app: std_mpsc::Sender<FromLink>,
        wake: impl Fn() + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("brumm-link".to_owned())
            .spawn(move || {
                let Self {
                    runtime,
                    data_dir,
                    build,
                    attached,
                    spawner,
                } = self;
                let link = Link {
                    data_dir,
                    build,
                    spawner,
                    commands,
                    to_app,
                    wake: Box::new(wake),
                };
                runtime.block_on(link.run(attached));
            })
            .expect("spawn link thread")
    }
}

enum Attempt {
    Attached(BoxedStream),
    AlreadyOpen,
    Unavailable,
}

async fn attempt(data_dir: &Path, build: &str) -> Attempt {
    let Ok(mut stream) = socket::connect(data_dir).await else {
        return Attempt::Unavailable;
    };
    let answer = tokio::time::timeout(
        handshake::TIMEOUT,
        handshake::connect(&mut stream, data_dir, build),
    )
    .await;
    match answer {
        Ok(Ok(Answer::Attached)) => Attempt::Attached(stream),
        Ok(Ok(Answer::AlreadyOpen)) => Attempt::AlreadyOpen,
        Ok(Ok(Answer::Outdated)) => {
            tracing::info!("the background brumm is another build, it restarts");
            Attempt::Unavailable
        }
        Ok(Err(err)) => {
            tracing::warn!(?err, "the background brumm refused the window");
            Attempt::Unavailable
        }
        Err(_) => Attempt::Unavailable,
    }
}

/// Starts the daemon, at most once per [`RESPAWN_INTERVAL`].
struct Spawner {
    profile: String,
    last: Option<Instant>,
}

impl Spawner {
    fn new(profile: &str) -> Self {
        Self {
            profile: profile.to_owned(),
            last: None,
        }
    }

    fn spawn_if_due(&mut self, now: Instant) {
        if self
            .last
            .is_some_and(|last| now.duration_since(last) < RESPAWN_INTERVAL)
        {
            return;
        }
        self.last = Some(now);
        tracing::info!("starting brumm in the background");
        if let Err(err) = launch::spawn_daemon(&self.profile) {
            tracing::warn!(?err, "could not start brumm in the background");
        }
    }
}

enum Ended {
    /// The window dropped its command sender.
    WindowGone,
    Close,
    Disconnected,
}

struct Link {
    data_dir: PathBuf,
    build: String,
    spawner: Spawner,
    commands: mpsc::UnboundedReceiver<ToDaemon>,
    to_app: std_mpsc::Sender<FromLink>,
    wake: Box<dyn Fn() + Send>,
}

impl Link {
    async fn run(mut self, mut attached: Option<BoxedStream>) {
        let mut sessions = 0usize;
        loop {
            let stream = match attached.take() {
                Some(stream) => stream,
                None => match attempt(&self.data_dir, &self.build).await {
                    Attempt::Attached(stream) => stream,
                    Attempt::AlreadyOpen => return self.report(FromLink::Close),
                    Attempt::Unavailable => {
                        if self.commands.is_closed() {
                            return;
                        }
                        self.spawner.spawn_if_due(Instant::now());
                        tokio::time::sleep(CONNECT_RETRY).await;
                        continue;
                    }
                },
            };
            if sessions > 0 {
                tracing::info!("reattached to brumm in the background");
                self.report(FromLink::Reattached);
            }
            sessions += 1;
            match self.session(stream).await {
                Ended::WindowGone => return,
                Ended::Close => return self.report(FromLink::Close),
                Ended::Disconnected => {
                    tracing::warn!("lost the background brumm, reconnecting");
                }
            }
        }
    }

    async fn session(&mut self, stream: BoxedStream) -> Ended {
        let (mut reader, mut writer) = tokio::io::split(stream);
        let to_app = &self.to_app;
        let wake = &self.wake;
        let reading = async {
            loop {
                let message = match read_frame::<ToUi>(&mut reader).await {
                    Ok(message) => message,
                    Err(_) => return Ended::Disconnected,
                };
                let forwarded = match message {
                    ToUi::Quit => return Ended::Close,
                    ToUi::Event(event) => FromLink::Event(event),
                    ToUi::ProfileInUse(in_use) => FromLink::ProfileInUse(in_use),
                    ToUi::Background(enabled) => FromLink::Background(enabled),
                    ToUi::Show { conversation } => FromLink::Show(conversation),
                    ToUi::Meter(meter) => FromLink::Meter(meter.into()),
                };
                if to_app.send(forwarded).is_err() {
                    return Ended::WindowGone;
                }
                wake();
            }
        };
        let commands = &mut self.commands;
        let writing = async {
            // `recv` hands out what is still queued before it reports the closed channel, so
            // a message sent right before the window closed still goes out.
            while let Some(message) = commands.recv().await {
                if write_frame(&mut writer, &message).await.is_err() {
                    return Ended::Disconnected;
                }
            }
            Ended::WindowGone
        };
        tokio::select! {
            ended = reading => ended,
            ended = writing => ended,
        }
    }

    fn report(&self, message: FromLink) {
        if self.to_app.send(message).is_ok() {
            (self.wake)();
        }
    }
}
