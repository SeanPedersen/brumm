//! Desktop bridge (#19): the core runs in `brumm --background`; this hands commands to the
//! link thread ([`crate::desktop::client`]) and collects what it receives. Same non-blocking
//! `send` / `drain` API as the in-process bridge, plus the window-level messages.

use std::{sync::mpsc as std_mpsc, thread::JoinHandle, time::Duration};

use brumm_core::api::{Command, ConversationId, Event};
use tokio::sync::mpsc;

use crate::desktop::{
    client::{FromLink, Opened},
    ipc::ToDaemon,
};

/// Closing the window waits at most this long for queued commands to reach the daemon.
const FLUSH_WAIT: Duration = Duration::from_millis(500);

pub struct CoreBridge {
    commands: Option<mpsc::UnboundedSender<ToDaemon>>,
    from_link: std_mpsc::Receiver<FromLink>,
    link: Option<JoinHandle<()>>,
    profile_in_use: bool,
    background: Option<bool>,
    show: Option<Option<ConversationId>>,
    close: bool,
    reattached: bool,
    /// The call microphone's latest meter, while watched.
    meter: Option<brumm_audio::MeterReading>,
}

impl CoreBridge {
    pub fn start(opened: Opened, ctx: egui::Context) -> Self {
        let (commands, command_rx) = mpsc::unbounded_channel();
        let (to_app, from_link) = std_mpsc::channel();
        let link = opened.start(command_rx, to_app, move || ctx.request_repaint());
        Self {
            commands: Some(commands),
            from_link,
            link: Some(link),
            profile_in_use: false,
            background: None,
            show: None,
            close: false,
            reattached: false,
            meter: None,
        }
    }

    pub fn send(&self, command: Command) {
        self.message(ToDaemon::Command(command));
    }

    fn message(&self, message: ToDaemon) {
        if let Some(commands) = &self.commands {
            let _ = commands.send(message);
        }
    }

    /// Sends `command` whenever the OS suspends the app (see the vendored eframe's
    /// `on_suspended`). Weak, so the hook never keeps the link alive after the window closed.
    pub fn send_on_suspend(&self, command: Command) {
        let Some(commands) = &self.commands else {
            return;
        };
        let commands = commands.downgrade();
        eframe::on_suspended(Box::new(move || {
            if let Some(commands) = commands.upgrade() {
                let _ = commands.send(ToDaemon::Command(command.clone()));
            }
        }));
    }

    /// Core events in order. Stops early at a reattach, so [`Self::take_reattached`] can reset
    /// the state before the new daemon's events apply.
    pub fn drain(&mut self) -> impl Iterator<Item = Event> + '_ {
        std::iter::from_fn(|| {
            if self.reattached {
                return None;
            }
            loop {
                match self.from_link.try_recv().ok()? {
                    FromLink::Event(event) => return Some(*event),
                    FromLink::ProfileInUse(in_use) => self.profile_in_use = in_use,
                    FromLink::Background(enabled) => self.background = Some(enabled),
                    FromLink::Show(conversation) => self.show = Some(conversation),
                    FromLink::Close => self.close = true,
                    FromLink::Meter(reading) => self.meter = Some(reading),
                    FromLink::Reattached => {
                        self.reattached = true;
                        return None;
                    }
                }
            }
        })
    }

    /// Another process holds the profile; the daemon's core starts once it is gone.
    pub fn profile_in_use(&self) -> bool {
        self.profile_in_use
    }

    /// The daemon's "keep running in the background" setting, once it said.
    pub fn background(&self) -> Option<bool> {
        self.background
    }

    pub fn set_background(&self, enabled: bool) {
        self.message(ToDaemon::SetBackground(enabled));
    }

    pub fn set_focused(&self, focused: bool) {
        self.message(ToDaemon::Focused(focused));
    }

    pub fn sound_changed(&self, settings_text: String) {
        self.message(ToDaemon::Sound(settings_text));
    }

    /// Starts or stops the call microphone's meter readings.
    pub fn watch_meter(&mut self, watch: bool) {
        if !watch {
            self.meter = None;
        }
        self.message(ToDaemon::WatchMeter(watch));
    }

    /// The call microphone's latest meter reading, if watched and any came.
    pub fn meter(&self) -> Option<brumm_audio::MeterReading> {
        self.meter
    }

    /// Quits brumm altogether (the window closes when the daemon confirms).
    pub fn quit(&self) {
        self.message(ToDaemon::Quit);
    }

    /// Bring the window up, on this chat if `Some`.
    pub fn take_show(&mut self) -> Option<Option<ConversationId>> {
        self.show.take()
    }

    /// The window must close: brumm quits, or another window is open.
    pub fn should_close(&self) -> bool {
        self.close
    }

    pub fn take_reattached(&mut self) -> bool {
        std::mem::take(&mut self.reattached)
    }
}

impl Drop for CoreBridge {
    /// Lets the link write what is still queued (a message sent right before closing).
    fn drop(&mut self) {
        self.commands = None;
        let Some(link) = self.link.take() else {
            return;
        };
        let (done_tx, done_rx) = std_mpsc::channel();
        let joined = std::thread::Builder::new().spawn(move || {
            let _ = link.join();
            let _ = done_tx.send(());
        });
        if joined.is_ok() {
            let _ = done_rx.recv_timeout(FLUSH_WAIT);
        }
    }
}
