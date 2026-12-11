//! Closing the desktop window while messages are still on their way. The core needs a few
//! seconds to put unsent messages on the Nostr relays, and the process must live that long.
//! Waiting for it after the UI loop returned froze the window on macOS (it stays on screen
//! until the process ends). So a close request hides the window at once, keeps the UI loop
//! running hidden, and closes for real when the core reports its drain is over (capped).

use std::time::{Duration, Instant};

use crate::bridge::{CoreBridge, EXIT_WAIT};

/// How often the hidden window checks whether the drain is over.
const DRAIN_POLL: Duration = Duration::from_millis(100);

#[derive(Default)]
pub struct Closing {
    started: Option<Instant>,
}

impl Closing {
    /// Call every frame from `App::logic`.
    pub fn tick(&mut self, ctx: &egui::Context, core: &mut CoreBridge) {
        let started = match self.started {
            Some(started) => started,
            None => {
                if !ctx.input(|input| input.viewport().close_requested()) {
                    return;
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                core.shut_down();
                *self.started.insert(Instant::now())
            }
        };
        if core.stopped() || started.elapsed() >= EXIT_WAIT {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        } else {
            ctx.request_repaint_after(DRAIN_POLL);
        }
    }
}
