//! brumm patch: tells the app that the OS resumed or suspends it. The first `Resumed` starts the
//! app; every later one (iOS: the app became active again after the background) sets a flag the
//! app takes in its next frame, to revive network connections the suspension may have killed.
//! `Suspended` (iOS: the app goes to the background) calls the app's callback right away: no
//! frame is drawn any more, yet the app has a few seconds to hand its work to the network.

use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};

/// See [`on_suspended`].
pub type SuspendedCallback = Box<dyn Fn() + Send>;

static ON_SUSPENDED: Mutex<Option<SuspendedCallback>> = Mutex::new(None);

static STARTED: AtomicBool = AtomicBool::new(false);
static RESUMED: AtomicBool = AtomicBool::new(false);

pub(crate) fn note_resumed() {
    if STARTED.swap(true, Ordering::Relaxed) {
        RESUMED.store(true, Ordering::Relaxed);
    }
}

/// True once after the OS resumed the app (never for the start itself).
pub fn take_resumed() -> bool {
    RESUMED.swap(false, Ordering::Relaxed)
}

/// Calls `callback` (on the event loop thread, without a frame) whenever the OS suspends the app.
pub fn on_suspended(callback: SuspendedCallback) {
    *ON_SUSPENDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(callback);
}

pub(crate) fn note_suspended() {
    if let Some(callback) = &*ON_SUSPENDED.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) {
        callback();
    }
}
