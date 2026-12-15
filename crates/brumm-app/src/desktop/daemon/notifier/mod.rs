//! Shows [`AlertChange`]s as system notifications. Linux talks to the freedesktop
//! notification server over D-Bus itself (replaces a chat's previous notification, opens the
//! chat on click); macOS and Windows go through `notify-rust` (no click handling there yet).
//!
//! Notifications are best effort: without a notification server nothing is shown and nothing
//! else changes.

use std::sync::Arc;

use brumm_core::api::ConversationId;
use tokio::sync::mpsc;

use super::alerts::AlertChange;

#[cfg(target_os = "linux")]
mod freedesktop;
#[cfg(not(target_os = "linux"))]
mod native;

/// A notification was clicked.
pub struct Click {
    pub conversation: Option<ConversationId>,
    /// Wayland: lets the window that opens take the focus.
    pub activation_token: Option<String>,
}

pub type OnClick = Arc<dyn Fn(Click) + Send + Sync>;

/// Cheap handle; the work happens on a task of the daemon's runtime.
pub struct Notifier {
    changes: mpsc::UnboundedSender<AlertChange>,
}

impl Notifier {
    /// Call inside the daemon's tokio runtime.
    pub fn start(on_click: OnClick) -> Self {
        let (changes, receiver) = mpsc::unbounded_channel();
        #[cfg(target_os = "linux")]
        tokio::spawn(freedesktop::run(receiver, on_click));
        #[cfg(not(target_os = "linux"))]
        native::start(receiver, on_click);
        Self { changes }
    }

    pub fn apply(&self, change: AlertChange) {
        let _ = self.changes.send(change);
    }
}
