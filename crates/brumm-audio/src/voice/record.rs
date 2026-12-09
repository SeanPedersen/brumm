//! Recording a voice message: the chosen microphone through the call's mic chain (noise
//! suppression, gain, limiter), encoded to Opus in the audio callback and queued inline
//! ([`EncodedFrame`] in a ring reserved up front), collected by the recorder thread. Finishing
//! closes the microphone and builds the Ogg Opus file on that thread, so the UI never waits.
//! The recording stops taking frames at [`MAX_VOICE_BYTES`], so the file still fits a mailbox.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use brumm_core::{
    call::{FRAME_MS, audio::EncodedFrame},
    voice::{self, MAX_VOICE_BYTES, Packets},
};

use crate::{
    codec::FrameEncoder,
    controls::Controls,
    device::{MicTaps, open_microphone},
};

/// Frames the callback can queue before the thread collects them (5 s).
const RING_FRAMES: usize = 256;
/// How often the thread collects frames.
const COLLECT_INTERVAL: Duration = Duration::from_millis(40);
/// Ogg framing per packet (one lacing byte plus a share of the page header) and the headers.
const OGG_BYTES_PER_PACKET: usize = 2;
const OGG_HEADER_BYTES: usize = 1_024;

/// A finished recording.
pub struct Recorded {
    /// The Ogg Opus file.
    pub file: Vec<u8>,
    pub duration: Duration,
}

/// A recording in progress. Dropping it discards the recording.
pub struct VoiceRecorder {
    shared: Arc<Shared>,
    finish: Option<mpsc::Sender<()>>,
    result: mpsc::Receiver<Result<Recorded>>,
}

#[derive(Default)]
struct Shared {
    frames: AtomicU64,
    /// Loudness of the latest frame (RMS, linear), as `f32` bits.
    level: AtomicU32,
    full: AtomicBool,
}

struct Captured {
    packet: EncodedFrame,
    level: f32,
}

impl VoiceRecorder {
    /// Opens the microphone in the background; [`Self::poll`] reports a failure.
    pub fn start(controls: &Controls) -> Self {
        controls.ensure_loaded();
        let shared = Arc::new(Shared::default());
        let (finish_tx, finish_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let (controls, thread_shared) = (controls.clone(), shared.clone());
        let failure_tx = result_tx.clone();
        let spawned = std::thread::Builder::new()
            .name("brumm-voice-recorder".to_owned())
            .spawn(move || {
                if let Some(result) = record(&controls, &thread_shared, &finish_rx).transpose() {
                    let _ = result_tx.send(result);
                }
            });
        if let Err(err) = spawned {
            let _ = failure_tx.send(Err(anyhow::Error::new(err).context("start the recorder")));
        }
        Self {
            shared,
            finish: Some(finish_tx),
            result: result_rx,
        }
    }

    pub fn elapsed(&self) -> Duration {
        Duration::from_millis(self.shared.frames.load(Ordering::Relaxed) * FRAME_MS)
    }

    /// Loudness of the latest 20 ms (RMS, linear `0..=1`).
    pub fn level(&self) -> f32 {
        f32::from_bits(self.shared.level.load(Ordering::Relaxed))
    }

    /// The size limit was reached; nothing more is recorded.
    pub fn is_full(&self) -> bool {
        self.shared.full.load(Ordering::Relaxed)
    }

    /// Stops recording; the file follows from [`Self::poll`].
    pub fn finish(&mut self) {
        if let Some(finish) = self.finish.take() {
            let _ = finish.send(());
        }
    }

    /// The finished file, or why recording failed.
    pub fn poll(&mut self) -> Option<Result<Recorded>> {
        self.result.try_recv().ok()
    }
}

/// Records until finished (`Some`) or dropped (`None`).
fn record(
    controls: &Controls,
    shared: &Arc<Shared>,
    finish: &mpsc::Receiver<()>,
) -> Result<Option<Recorded>> {
    let (mut producer, mut consumer) = rtrb::RingBuffer::<Captured>::new(RING_FRAMES);
    let mut encoder = FrameEncoder::for_voice_message()?;
    let pre_skip = encoder.lookahead()?;
    let level_cell = shared.clone();
    let (stream, _) = open_microphone(controls, MicTaps::default(), move |frame| {
        let level = rms(frame);
        level_cell.level.store(level.to_bits(), Ordering::Relaxed);
        if let Some(packet) = encoder.encode(frame).and_then(EncodedFrame::new) {
            // A full ring means the thread stalled for seconds; this frame is lost.
            let _ = producer.push(Captured { packet, level });
        }
    })
    .context("open the microphone")?;

    let mut packets = Packets::with_capacity(pre_skip, MAX_VOICE_BYTES, RING_FRAMES);
    let mut levels = Vec::new();
    loop {
        let finishing = match finish.recv_timeout(COLLECT_INTERVAL) {
            Ok(()) => true,
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => return Ok(None),
        };
        collect(&mut consumer, &mut packets, &mut levels, shared);
        if finishing {
            break;
        }
    }
    drop(stream);
    collect(&mut consumer, &mut packets, &mut levels, shared);
    let duration = Duration::from_millis(packets.len() as u64 * FRAME_MS);
    Ok(Some(Recorded {
        file: packets.to_file(&voice::waveform(&levels)),
        duration,
    }))
}

fn collect(
    consumer: &mut rtrb::Consumer<Captured>,
    packets: &mut Packets,
    levels: &mut Vec<f32>,
    shared: &Shared,
) {
    while let Ok(captured) = consumer.pop() {
        let bytes = captured.packet.as_bytes();
        let file_size = OGG_HEADER_BYTES
            + packets.bytes()
            + bytes.len()
            + (packets.len() + 1) * OGG_BYTES_PER_PACKET;
        if file_size > MAX_VOICE_BYTES {
            shared.full.store(true, Ordering::Relaxed);
            continue;
        }
        packets.push(bytes);
        levels.push(captured.level);
        shared.frames.store(packets.len() as u64, Ordering::Relaxed);
    }
}

fn rms(frame: &[f32]) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    (frame.iter().map(|sample| sample * sample).sum::<f32>() / frame.len() as f32).sqrt()
}
