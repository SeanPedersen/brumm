//! iOS staticlib root (spike for #31): the eframe UI hosted by a minimal Xcode app (`ios-egui/`).
//! Same module tree as `main.rs`; the whole crate is empty on every other target, so desktop and
//! browser builds are unaffected. The browser-only modules compile to their native stubs.

#![cfg(target_os = "ios")]
#![deny(unsafe_code)]

mod app;
mod bridge;
mod closing;
mod history;
mod invite_links;
mod ios_entry;
mod ios_links;
mod ios_push;
mod logging;
mod page;
mod preview;
mod state;
mod touch;
mod ui;
mod version;
mod web_clipboard;
mod web_files;
mod web_ime;
mod window_size;
