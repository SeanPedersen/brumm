//! Invite links crossing the app's edge: links the platform opened us with (a tapped universal
//! link or `brumm://` link on iOS, the `/invite#…` page in the browser), and sharing our own
//! invite through the system share sheet (iOS). Elsewhere sharing falls back to copying.

/// The invite link the app was opened with since the last call, if any.
pub fn take_opened() -> Option<String> {
    imp::take_opened().filter(|link| brumm_core::invite::is_invite_link(link))
}

/// Whether [`share`] shows a system share sheet (else the UI offers "Copy link").
pub const CAN_SHARE: bool = imp::CAN_SHARE;

/// Opens the system share sheet with `text`.
pub fn share(text: &str) {
    imp::share(text);
}

#[cfg(target_os = "ios")]
mod imp {
    pub const CAN_SHARE: bool = true;
    pub use crate::ios_links::{share, take_opened};
}

#[cfg(target_family = "wasm")]
mod imp {
    use std::cell::Cell;

    use wasm_bindgen::JsValue;

    /// The web client serves `/invite` (Caddyfile) so an https invite link opens it.
    const INVITE_PATH: &str = "/invite";
    const HOME_PATH: &str = "/";

    pub const CAN_SHARE: bool = false;

    thread_local! {
        static TAKEN: Cell<bool> = const { Cell::new(false) };
    }

    /// The page's own address once, if it is an invite; the address bar then shows the start
    /// page, so a reload does not offer the invite again.
    pub fn take_opened() -> Option<String> {
        if TAKEN.replace(true) {
            return None;
        }
        let window = web_sys::window()?;
        let location = window.location();
        if location.pathname().ok()? != INVITE_PATH {
            return None;
        }
        let link = location.href().ok()?;
        let home = format!("{HOME_PATH}{}", location.search().unwrap_or_default());
        if let Ok(history) = window.history() {
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&home));
        }
        Some(link)
    }

    pub fn share(_text: &str) {}
}

#[cfg(all(not(target_family = "wasm"), not(target_os = "ios")))]
mod imp {
    pub const CAN_SHARE: bool = false;

    pub fn take_opened() -> Option<String> {
        None
    }

    pub fn share(_text: &str) {}
}
