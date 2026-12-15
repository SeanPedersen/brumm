//! The tray icon: click or "Open brumm" shows the window, "Quit brumm" ends the daemon.
//! Linux uses StatusNotifierItem over D-Bus (KDE, most panels; GNOME needs the AppIndicator
//! extension), macOS and Windows `tray-icon` on a windowless winit event loop, which must own
//! the main thread. So [`run`] gives the main thread to the tray and the daemon a thread.
//!
//! Without a tray host the daemon runs on; the window's ☰ menu can still quit it.

use std::sync::Arc;

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod event_loop;
#[cfg(target_os = "linux")]
mod status_notifier;

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use event_loop::run;
#[cfg(target_os = "linux")]
pub use status_notifier::run;

const TOOLTIP: &str = "brumm";
const OPEN_LABEL: &str = "Open brumm";
const QUIT_LABEL: &str = "Quit brumm";
/// Panels draw tray icons at 16–32 px (more on HiDPI); one mid-size bitmap scales well.
const ICON_EDGE: u32 = 64;

pub enum TrayAction {
    Open { activation_token: Option<String> },
    Quit,
}

pub type OnAction = Arc<dyn Fn(TrayAction) + Send + Sync>;

/// The app icon as `ICON_EDGE`² RGBA, `None` if it cannot be decoded.
fn icon_rgba() -> Option<image::RgbaImage> {
    let icon = image::load_from_memory(crate::native::ICON_PNG).ok()?;
    Some(
        icon.resize_exact(ICON_EDGE, ICON_EDGE, image::imageops::FilterType::Lanczos3)
            .into_rgba8(),
    )
}
