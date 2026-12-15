//! `brumm --background` (#19): the long-lived half of the desktop app. It owns the core (and
//! with it the profile lock and call audio), the tray icon and system notifications, and
//! serves the window over [`crate::desktop::ipc`]. Closing the window leaves it running unless
//! "Keep running in the background" is off.

mod alerts;
mod core;
mod hub;
mod instance;
mod notifier;
mod tray;

use std::{path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use self::{
    hub::{HubMsg, Setup},
    instance::InstanceLock,
    tray::OnAction,
};
use crate::desktop::ipc::{socket::Listener, token};

/// The core is network-light: a small multi-thread runtime is enough.
const WORKER_THREADS: usize = 2;
/// Tasks still running at exit (network teardown) get this long.
const RUNTIME_SHUTDOWN: std::time::Duration = std::time::Duration::from_millis(500);

pub fn run(profile: String, data_dir: PathBuf) -> Result<()> {
    let Some(instance) = InstanceLock::try_acquire(&data_dir).context("daemon lock")? else {
        tracing::info!("brumm already runs in the background for this profile");
        return Ok(());
    };
    let token = token::renew(&data_dir).context("ipc token")?;
    let (tx, rx) = mpsc::unbounded_channel();
    let tray_tx = tx.clone();
    let on_action: OnAction = Arc::new(move |action| {
        let _ = tray_tx.send(HubMsg::Tray(action));
    });
    tray::run(on_action, move || {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(WORKER_THREADS)
            .thread_name("brumm-core")
            .enable_all()
            .build()
            .context("tokio runtime")?;
        let served = runtime.block_on(async {
            let listener = Listener::bind(&data_dir).context("listen")?;
            tracing::info!(data_dir = %data_dir.display(), "brumm runs in the background");
            hub::run(Setup {
                profile,
                build: crate::desktop::build_fingerprint(),
                data_dir,
                token,
                instance,
                listener,
                tx,
                rx,
            })
            .await;
            anyhow::Ok(())
        });
        runtime.shutdown_timeout(RUNTIME_SHUTDOWN);
        served
    })
}
