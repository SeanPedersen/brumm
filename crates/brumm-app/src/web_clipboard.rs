//! Browser clipboard text for the composer's "Paste" menu entry. eframe's web backend ignores
//! `ViewportCommand::RequestPaste`, and phones have no Ctrl+V, so the entry reads
//! `navigator.clipboard.readText()` itself (Safari shows its own "Paste" confirmation). The
//! result arrives asynchronously and is taken by the composer on a later frame.

#[cfg(target_family = "wasm")]
mod imp {
    use std::cell::RefCell;

    use wasm_bindgen_futures::{JsFuture, spawn_local};

    thread_local! {
        static ARRIVED: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    /// Starts reading the clipboard; must run in the frame of the tap (user activation).
    pub fn request(ctx: &egui::Context) {
        let Some(window) = web_sys::window() else {
            return;
        };
        let read = window.navigator().clipboard().read_text();
        let ctx = ctx.clone();
        spawn_local(async move {
            match JsFuture::from(read).await {
                Ok(value) => {
                    if let Some(text) = value.as_string().filter(|text| !text.is_empty()) {
                        ARRIVED.with_borrow_mut(|arrived| *arrived = Some(text));
                        ctx.request_repaint();
                    }
                }
                Err(err) => tracing::warn!(?err, "clipboard read refused"),
            }
        });
    }

    pub fn take() -> Option<String> {
        ARRIVED.with_borrow_mut(Option::take)
    }
}

#[cfg(not(target_family = "wasm"))]
mod imp {
    pub fn request(_ctx: &egui::Context) {}

    pub fn take() -> Option<String> {
        None
    }
}

pub use imp::{request, take};
