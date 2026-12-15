//! Runs the core inside the daemon: waits for the profile lock (an older brumm may still be
//! draining), then the node, until the command channel closes and the outbox is drained.
//! The profile lock is held to the end of the drain.

use std::{path::PathBuf, sync::Arc};

use brumm_core::{
    api::{Command, Event, EventSink},
    node::{self, NodeConfig},
};
use brumm_host::{LOCK_POLL_INTERVAL, ProfileLock};
use tokio::sync::mpsc;

use super::hub::HubMsg;

pub async fn run(
    data_dir: PathBuf,
    sound: brumm_audio::Controls,
    commands: mpsc::UnboundedReceiver<Command>,
    sink: EventSink,
    hub: mpsc::UnboundedSender<HubMsg>,
) {
    let lock = match wait_for_profile(&data_dir, &commands, &hub).await {
        Ok(Some(lock)) => lock,
        Ok(None) => {
            let _ = hub.send(HubMsg::CoreStopped);
            return;
        }
        Err(err) => {
            sink.emit(Event::Error(format!("{err:#}")));
            let _ = hub.send(HubMsg::CoreStopped);
            return;
        }
    };
    let mut config = NodeConfig::new(data_dir);
    config.call_audio = Some(Arc::new(brumm_audio::DeviceAudio::new(sound)));
    let drained = hub.clone();
    // The process may end once the outbox is on the relays, before the network teardown.
    config.on_drained = Some(Box::new(move || {
        let _ = drained.send(HubMsg::CoreStopped);
    }));
    node::run(config, commands, sink).await;
    drop(lock);
    let _ = hub.send(HubMsg::CoreStopped);
}

/// `None` when brumm quit while waiting.
async fn wait_for_profile(
    data_dir: &std::path::Path,
    commands: &mpsc::UnboundedReceiver<Command>,
    hub: &mpsc::UnboundedSender<HubMsg>,
) -> anyhow::Result<Option<ProfileLock>> {
    let mut waiting = false;
    loop {
        if let Some(lock) = ProfileLock::try_acquire(data_dir)? {
            if waiting {
                tracing::info!("profile released by the other brumm process");
                let _ = hub.send(HubMsg::ProfileInUse(false));
            }
            return Ok(Some(lock));
        }
        if commands.is_closed() {
            return Ok(None);
        }
        if !waiting {
            waiting = true;
            tracing::info!("profile is in use by another brumm process, waiting");
            let _ = hub.send(HubMsg::ProfileInUse(true));
        }
        tokio::time::sleep(LOCK_POLL_INTERVAL).await;
    }
}
