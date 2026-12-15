//! Linux: a StatusNotifierItem (`ksni`), served on a small tokio runtime on the main thread.

use ksni::TrayMethods;

use super::{OPEN_LABEL, OnAction, QUIT_LABEL, TOOLTIP, TrayAction, icon_rgba};

/// The id panels remember the item by (and the `.desktop` name).
const TRAY_ID: &str = "brumm";
/// Panels may deliver the activation token a moment after the click.
const TOKEN_RETRIES: u32 = 5;
const TOKEN_RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(2);

struct Tray {
    on_action: OnAction,
    icon: Vec<ksni::Icon>,
}

impl Tray {
    fn open(&self) {
        (self.on_action)(TrayAction::Open {
            activation_token: activation_token(),
        });
    }
}

fn activation_token() -> Option<String> {
    for _ in 0..TOKEN_RETRIES {
        if let Some(token) = ksni::current_xdg_activation_token() {
            return Some(token);
        }
        std::thread::sleep(TOKEN_RETRY_DELAY);
    }
    None
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        TRAY_ID.to_owned()
    }

    fn title(&self) -> String {
        TOOLTIP.to_owned()
    }

    fn icon_name(&self) -> String {
        TRAY_ID.to_owned()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }

    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip {
            title: TOOLTIP.to_owned(),
            ..Default::default()
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        self.open();
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: OPEN_LABEL.to_owned(),
                activate: Box::new(|tray: &mut Self| tray.open()),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: QUIT_LABEL.to_owned(),
                activate: Box::new(|tray: &mut Self| (tray.on_action)(TrayAction::Quit)),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// SNI pixmaps are ARGB32 in network byte order.
fn argb_icon() -> Vec<ksni::Icon> {
    let Some(rgba) = icon_rgba() else {
        return Vec::new();
    };
    let (width, height) = rgba.dimensions();
    let data = rgba
        .pixels()
        .flat_map(|pixel| {
            let [red, green, blue, alpha] = pixel.0;
            [alpha, red, green, blue]
        })
        .collect();
    vec![ksni::Icon {
        width: width as i32,
        height: height as i32,
        data,
    }]
}

/// Runs `daemon` on its own thread and the tray here until `daemon` returns.
pub fn run<R: Send + 'static>(
    on_action: OnAction,
    daemon: impl FnOnce() -> R + Send + 'static,
) -> R {
    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let worker = std::thread::Builder::new()
        .name("brumm-daemon".to_owned())
        .spawn(move || {
            let result = daemon();
            let _ = done_tx.send(());
            result
        })
        .expect("spawn daemon thread");
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime.block_on(async move {
            let tray = Tray {
                on_action,
                icon: argb_icon(),
            };
            let handle = match tray.spawn().await {
                Ok(handle) => Some(handle),
                Err(err) => {
                    tracing::info!(?err, "no tray host, running without a tray icon");
                    None
                }
            };
            let _ = done_rx.await;
            if let Some(handle) = handle {
                handle.shutdown().await;
            }
        }),
        Err(err) => tracing::warn!(?err, "no tray: cannot start its runtime"),
    }
    worker.join().expect("daemon thread panicked")
}
