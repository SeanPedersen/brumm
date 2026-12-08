//! The media loop of one call: encoded frames from the microphone go out as QUIC datagrams,
//! datagrams coming in go to the jitter buffer the speaker plays from. Ends when we hang up
//! (the handle is dropped), the peer closes the connection, nothing arrives for a while, or
//! the audio fails.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use iroh::endpoint::Connection;
use n0_future::time::{self, Instant};
use tokio::sync::{mpsc, oneshot};

use crate::call::{
    HANGUP_CODE,
    audio::{AudioLink, CAPTURE_QUEUE_FRAMES, CallAudio},
    frame::MediaFrame,
    jitter::JitterBuffer,
};

/// How often the loop checks that the peer is still sending.
const LIVENESS_CHECK: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaEnd {
    HungUp,
    /// The peer closed the connection.
    Closed,
    /// Nothing heard from the peer for the idle timeout.
    Silent,
    AudioFailed,
}

/// Our side of a running call: dropping it stops the media loop.
pub(super) struct MediaHandle {
    _stop: oneshot::Sender<()>,
    pub muted: Arc<AtomicBool>,
}

impl MediaHandle {
    pub fn new(muted: bool) -> (Self, oneshot::Receiver<()>, Arc<AtomicBool>) {
        let (stop, stopped) = oneshot::channel();
        let muted = Arc::new(AtomicBool::new(muted));
        let handle = Self {
            _stop: stop,
            muted: muted.clone(),
        };
        (handle, stopped, muted)
    }
}

pub(super) async fn run(
    connection: Connection,
    audio: Arc<dyn CallAudio>,
    muted: Arc<AtomicBool>,
    mut stopped: oneshot::Receiver<()>,
    idle_timeout: Duration,
) -> MediaEnd {
    let (capture, mut captured) = mpsc::channel(CAPTURE_QUEUE_FRAMES);
    let playout = Arc::new(Mutex::new(JitterBuffer::new()));
    let _audio = match audio.start(AudioLink {
        capture,
        playout: playout.clone(),
    }) {
        Ok(guard) => guard,
        Err(err) => {
            tracing::warn!(?err, "call audio failed to start");
            connection.close(HANGUP_CODE.into(), b"audio failed");
            return MediaEnd::AudioFailed;
        }
    };
    let mut seq: u32 = 0;
    let mut last_heard = Instant::now();
    let mut liveness = time::interval(LIVENESS_CHECK);
    loop {
        tokio::select! {
            _ = &mut stopped => {
                connection.close(HANGUP_CODE.into(), b"hangup");
                return MediaEnd::HungUp;
            }
            frame = captured.recv() => {
                let Some(payload) = frame else {
                    connection.close(HANGUP_CODE.into(), b"audio failed");
                    return MediaEnd::AudioFailed;
                };
                let frame = if muted.load(Ordering::Relaxed) {
                    MediaFrame::Silence { seq }
                } else {
                    MediaFrame::Audio { seq, payload: payload.as_bytes().to_vec() }
                };
                seq = seq.wrapping_add(1);
                if let Err(err) = connection.send_datagram(frame.encode().into()) {
                    tracing::debug!(?err, "media datagram not sent");
                }
            }
            datagram = connection.read_datagram() => {
                let Ok(bytes) = datagram else {
                    return MediaEnd::Closed;
                };
                if let Some(frame) = MediaFrame::decode(&bytes) {
                    last_heard = Instant::now();
                    playout.lock().expect("jitter buffer lock").push(frame);
                }
            }
            _ = liveness.tick() => {
                if last_heard.elapsed() > idle_timeout {
                    connection.close(HANGUP_CODE.into(), b"silent");
                    return MediaEnd::Silent;
                }
            }
        }
    }
}
