//! brumm patch: tells the app that the OS resumed it. The first `Resumed` starts the app; every
//! later one (iOS: the app became active again after the background) sets a flag the app takes
//! in its next frame, to revive network connections the suspension may have killed.

use std::sync::atomic::{AtomicBool, Ordering};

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
