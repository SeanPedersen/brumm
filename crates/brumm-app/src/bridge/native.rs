//! Native bridge: runs the async core on its own tokio thread and exposes a non-blocking
//! command/event interface to the immediate-mode UI.
//!
//! The core only starts once it holds the profile lock. While another brumm process holds it
//! (a second window on the same profile, or a previous one still draining), the bridge says so
//! through [`CoreBridge::profile_in_use`] and keeps waiting, so the core starts as soon as the
//! other process is gone.

use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc as std_mpsc,
    },
    time::Duration,
};

use brumm_core::{
    api::{Command, Event, EventSink},
    node::{self, NodeConfig, SHUTDOWN_DRAIN_MAX},
};
use brumm_host::{LOCK_POLL_INTERVAL, ProfileLock};
use tokio::sync::mpsc;

/// The core is network-light: a small multi-thread runtime is enough and keeps
/// idle thread/stack overhead low.
const CORE_WORKER_THREADS: usize = 2;
/// Longest the exiting process waits for the core's shutdown drain (it is capped there too).
pub const EXIT_WAIT: Duration = Duration::from_secs(SHUTDOWN_DRAIN_MAX.as_secs() + 3);

/// Handed over by `CoreBridge::drop` when the window closed before the drain was over, so the
/// wait happens in `wait_for_drain` after the window is gone.
static DRAIN_SIGNAL: Mutex<Option<std_mpsc::Receiver<()>>> = Mutex::new(None);

/// Blocks until the core has put unsent messages on the relays (capped). Call after the UI
/// loop ended; returns at once if the app already waited for the drain or nothing is pending.
pub fn wait_for_drain() {
    let signal = DRAIN_SIGNAL.lock().ok().and_then(|mut slot| slot.take());
    if let Some(signal) = signal {
        let _ = signal.recv_timeout(EXIT_WAIT);
    }
}

pub struct CoreBridge {
    commands: Option<mpsc::UnboundedSender<Command>>,
    events: mpsc::UnboundedReceiver<Event>,
    /// Signalled when the core's shutdown drain is over; `None` once seen.
    drained: Option<std_mpsc::Receiver<()>>,
    profile_in_use: Arc<AtomicBool>,
}

impl CoreBridge {
    pub fn start(data_dir: PathBuf, sound: brumm_audio::Controls, ctx: egui::Context) -> Self {
        let (command_tx, command_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let repaint_ctx = ctx.clone();
        let sink = EventSink::new(event_tx, move || repaint_ctx.request_repaint());
        let (done_tx, drained) = std_mpsc::channel();
        let profile_in_use = Arc::new(AtomicBool::new(false));
        let in_use = profile_in_use.clone();
        let wake_ctx = ctx.clone();
        let wake = move || wake_ctx.request_repaint();
        let signal_done = Arc::new(move || {
            let _ = done_tx.send(());
            ctx.request_repaint();
        });
        // The core stops when the command channel closes, then signals its drain.
        std::thread::Builder::new()
            .name("brumm-core".into())
            .spawn(move || {
                // Held until the core is completely done, so a relaunch cannot overlap the drain.
                let _lock = match wait_for_profile(&data_dir, &in_use, &command_rx, wake) {
                    Ok(Some(lock)) => lock,
                    Ok(None) => return signal_done(),
                    Err(err) => {
                        sink.emit(Event::Error(format!("{err:#}")));
                        return signal_done();
                    }
                };
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(CORE_WORKER_THREADS)
                    .enable_all()
                    .build()
                    .expect("tokio runtime");
                let mut config = NodeConfig::new(data_dir);
                config.call_audio = Some(Arc::new(brumm_audio::DeviceAudio::new(sound)));
                let on_drained = signal_done.clone();
                config.on_drained = Some(Box::new(move || on_drained()));
                runtime.block_on(node::run(config, command_rx, sink));
                signal_done();
            })
            .expect("spawn core thread");
        Self {
            commands: Some(command_tx),
            events: event_rx,
            drained: Some(drained),
            profile_in_use,
        }
    }

    pub fn send(&self, command: Command) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(command);
        }
    }

    /// Sends `command` whenever the OS suspends the app (iOS: to the background), right away and
    /// without a frame (see the vendored eframe's `on_suspended`).
    pub fn send_on_suspend(&self, command: Command) {
        let Some(commands) = &self.commands else {
            return;
        };
        // Weak: a strong sender kept by eframe would keep the channel open, so the core
        // would never see the stop of [`Self::shut_down`] and every exit hit `EXIT_WAIT`.
        let commands = commands.downgrade();
        eframe::on_suspended(Box::new(move || {
            if let Some(commands) = commands.upgrade() {
                let _ = commands.send(command.clone());
            }
        }));
    }

    pub fn drain(&mut self) -> impl Iterator<Item = Event> + '_ {
        std::iter::from_fn(|| self.events.try_recv().ok())
    }

    /// Another brumm process holds this profile; the core starts once it is closed.
    pub fn profile_in_use(&self) -> bool {
        self.profile_in_use.load(Ordering::Relaxed)
    }

    /// Asks the core to stop. It first puts unsent messages on the Nostr relays, then
    /// [`Self::stopped`] turns true (also when the core never started).
    pub fn shut_down(&mut self) {
        self.commands.take();
    }

    /// The core is gone or done draining after [`Self::shut_down`]. Never blocks.
    pub fn stopped(&mut self) -> bool {
        let Some(drained) = &self.drained else {
            return true;
        };
        if matches!(drained.try_recv(), Err(std_mpsc::TryRecvError::Empty)) {
            return false;
        }
        self.drained = None;
        true
    }
}

impl Drop for CoreBridge {
    /// Closing the command channel asks the node to stop. If its drain is not over yet, the
    /// process waits for it in [`wait_for_drain`], not here (the window would linger), and not
    /// for the graceful network teardown after it.
    fn drop(&mut self) {
        self.shut_down();
        if let (Some(drained), Ok(mut slot)) = (self.drained.take(), DRAIN_SIGNAL.lock()) {
            *slot = Some(drained);
        }
    }
}

/// Polls the profile lock until it is ours. `None` when the window closed meanwhile.
fn wait_for_profile(
    data_dir: &Path,
    in_use: &AtomicBool,
    commands: &mpsc::UnboundedReceiver<Command>,
    wake: impl Fn(),
) -> anyhow::Result<Option<ProfileLock>> {
    loop {
        if let Some(lock) = ProfileLock::try_acquire(data_dir)? {
            if in_use.swap(false, Ordering::Relaxed) {
                tracing::info!("profile released by the other brumm process");
            }
            return Ok(Some(lock));
        }
        if commands.is_closed() {
            return Ok(None);
        }
        if !in_use.swap(true, Ordering::Relaxed) {
            tracing::info!("profile is in use by another brumm process, waiting");
            wake();
        }
        std::thread::sleep(LOCK_POLL_INTERVAL);
    }
}
