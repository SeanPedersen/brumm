//! The boundary to the platform's audio: the core moves encoded frames between the network and
//! an [`AudioLink`]; a [`CallAudio`] implementation (cpal + Opus on desktop, synthetic frames in
//! tests) feeds the microphone into it and plays what it holds. The core never touches samples,
//! so it stays free of audio libraries and the codec can differ per platform.

use std::sync::{Arc, Mutex};

use tokio::sync::mpsc;

use super::{MAX_FRAME_BYTES, jitter::JitterBuffer};

/// Encoded frames waiting to be sent; a full queue drops the newest (the network fell behind).
pub const CAPTURE_QUEUE_FRAMES: usize = 16;

/// One encoded frame, held inline so the audio thread can queue it without allocating.
#[derive(Clone)]
pub struct EncodedFrame {
    len: u16,
    bytes: [u8; MAX_FRAME_BYTES],
}

impl EncodedFrame {
    /// `None` if `bytes` is empty or longer than [`MAX_FRAME_BYTES`].
    pub fn new(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_FRAME_BYTES {
            return None;
        }
        let mut frame = Self {
            len: bytes.len() as u16,
            bytes: [0; MAX_FRAME_BYTES],
        };
        frame.bytes[..bytes.len()].copy_from_slice(bytes);
        Some(frame)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..usize::from(self.len)]
    }
}

impl std::fmt::Debug for EncodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EncodedFrame({} bytes)", self.len)
    }
}

/// What one call's audio is connected to.
pub struct AudioLink {
    /// Encoded 20 ms frames (Opus, 48 kHz, mono) from the microphone, in capture order. Push
    /// with `try_send` from the audio thread.
    pub capture: mpsc::Sender<EncodedFrame>,
    /// Received frames; the speaker takes one per 20 ms with `try_lock` + [`JitterBuffer::pop_into`]
    /// (never blocks, never frees).
    pub playout: Arc<Mutex<JitterBuffer>>,
}

/// Keeps a call's audio running; dropping it stops capture and playback.
pub type AudioGuard = Box<dyn Send>;

pub trait CallAudio: Send + Sync {
    /// Opens the microphone and speaker for one call.
    fn start(&self, link: AudioLink) -> anyhow::Result<AudioGuard>;
}
