//! Owns a Brumm node for Swift and forwards its command and event stream.

use std::{path::PathBuf, sync::Arc, thread};

use brumm_core::{
    api::{Command, Event, EventSink},
    node::{NodeConfig, run},
    wire::MAX_TEXT_BYTES,
};
use brumm_host::ProfileLock;
use tokio::sync::mpsc;

uniffi::setup_scaffolding!();

#[derive(Debug, thiserror::Error, uniffi::Error)]
pub enum BridgeError {
    #[error("{message}")]
    Failed { message: String },
}

impl BridgeError {
    fn from_display(error: impl std::fmt::Display) -> Self {
        Self::Failed {
            message: error.to_string(),
        }
    }
}

#[uniffi::export(callback_interface)]
pub trait EventListener: Send + Sync {
    fn receive(&self, event_json: String);
}

#[derive(uniffi::Object)]
pub struct BrummNode {
    commands: mpsc::UnboundedSender<Command>,
}

#[uniffi::export]
impl BrummNode {
    #[uniffi::constructor]
    pub fn start(
        data_dir: String,
        listener: Box<dyn EventListener>,
    ) -> Result<Arc<Self>, BridgeError> {
        let data_dir = PathBuf::from(data_dir);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(BridgeError::from_display)?;
        let (commands, incoming) = mpsc::unbounded_channel();
        thread::Builder::new()
            .name("brumm-ios".into())
            .spawn(move || {
                let lock = match ProfileLock::acquire(&data_dir) {
                    Ok(lock) => lock,
                    Err(error) => {
                        forward(&*listener, Event::Error(error.to_string()));
                        return;
                    }
                };
                let (events, mut outgoing) = mpsc::unbounded_channel();
                runtime.block_on(async {
                    let node = run(
                        NodeConfig::new(data_dir),
                        incoming,
                        EventSink::new(events, || {}),
                    );
                    let dispatch = async {
                        while let Some(event) = outgoing.recv().await {
                            forward(&*listener, event);
                        }
                    };
                    tokio::join!(node, dispatch);
                });
                drop(lock);
            })
            .map_err(BridgeError::from_display)?;

        Ok(Arc::new(Self { commands }))
    }

    pub fn push_configured(&self) -> bool {
        brumm_core::push::Gateway::configured().is_some()
    }

    pub fn max_text_bytes(&self) -> u64 {
        MAX_TEXT_BYTES as u64
    }

    pub fn send(&self, command_json: String) -> Result<(), BridgeError> {
        let command = serde_json::from_str(&command_json).map_err(BridgeError::from_display)?;
        self.commands
            .send(command)
            .map_err(BridgeError::from_display)
    }
}

fn forward(listener: &dyn EventListener, event: Event) {
    match serde_json::to_string(&event) {
        Ok(json) => listener.receive(json),
        Err(error) => {
            if let Ok(json) = serde_json::to_string(&Event::Error(error.to_string())) {
                listener.receive(json);
            }
        }
    }
}
