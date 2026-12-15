//! Desktop background mode (#19). `brumm --background` ([`daemon`]) runs the core, the tray
//! icon and system notifications; the window ([`client`], `bridge::remote`) is a thin client
//! that starts the daemon when none runs and reattaches to it when opened again.

pub mod background_setting;
pub mod client;
pub mod daemon;
pub mod ipc;
pub mod launch;
pub mod window;

use std::time::UNIX_EPOCH;

/// Identifies the executable, so a window never talks to a daemon of another build (the
/// postcard types may differ): version label plus the binary's size and modification time.
pub fn build_fingerprint() -> String {
    let stamp = std::env::current_exe()
        .and_then(std::fs::metadata)
        .map(|metadata| {
            let modified = metadata
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_nanos());
            format!("{}:{modified}", metadata.len())
        })
        .unwrap_or_default();
    format!("{} · {stamp}", crate::version::LABEL)
}
