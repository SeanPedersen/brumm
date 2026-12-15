//! macOS (Notification Center) and Windows (toasts) through `notify-rust`. Showing blocks, so it
//! runs on one small thread. No replacement and no click handling: the throttle in `alerts`
//! keeps a burst to one notification per chat, and the tray opens the window.

use tokio::sync::mpsc;

use super::OnClick;
use crate::desktop::daemon::alerts::AlertChange;

const THREAD_NAME: &str = "brumm-notifier";
/// `BUNDLE_ID` of `scripts/mac-build.sh`: notifications show the app's name and icon.
#[cfg(target_os = "macos")]
const BUNDLE_ID: &str = "io.github.seanpedersen.brumm";

pub fn start(mut changes: mpsc::UnboundedReceiver<AlertChange>, _on_click: OnClick) {
    let spawned = std::thread::Builder::new()
        .name(THREAD_NAME.to_owned())
        .spawn(move || {
            #[cfg(target_os = "macos")]
            if let Err(err) = notify_rust::set_application(BUNDLE_ID) {
                tracing::debug!(?err, "notifications keep the default sender");
            }
            while let Some(change) = changes.blocking_recv() {
                let AlertChange::Show(alert) = change else {
                    continue;
                };
                let shown = notify_rust::Notification::new()
                    .appname("brumm")
                    .summary(&alert.title)
                    .body(&alert.body)
                    .show();
                if let Err(err) = shown {
                    tracing::debug!(?err, "notification failed");
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(?err, "notifications are off");
    }
}
