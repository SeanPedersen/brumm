//! Non-blocking command/event channel between the UI and the core. On the desktop the core runs
//! in `brumm --background` and the window talks to it over a local socket (#19); on iOS it runs
//! on its own tokio thread in the app; in the browser in the brumm-worker Web Worker. All expose
//! the same `CoreBridge` API (`send`, `drain`).

#[cfg(target_os = "ios")]
mod native;
#[cfg(target_os = "ios")]
pub use native::{CoreBridge, wait_for_drain};

#[cfg(desktop)]
mod remote;
#[cfg(desktop)]
pub use remote::CoreBridge;

#[cfg(target_family = "wasm")]
mod web;
#[cfg(target_family = "wasm")]
pub use web::CoreBridge;
