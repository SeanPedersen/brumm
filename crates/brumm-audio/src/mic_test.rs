//! "Test microphone": records [`TEST_SECONDS`] through the full send path (chain, Opus encode,
//! Opus decode), then plays the result on the chosen speaker. The user hears exactly what the
//! other side of a call would hear. Runs on its own thread; the UI polls [`MicTest::phase`].
//! The recording lives in a ring buffer reserved up front, so the callbacks never allocate.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    time::Duration,
};

use anyhow::{Context, Result};

use crate::{
    SAMPLE_RATE,
    codec::{FrameDecoder, FrameEncoder},
    controls::Controls,
    device::{MicTaps, open_microphone, open_speaker},
};

pub const TEST_SECONDS: usize = 5;
const TEST_SAMPLES: usize = TEST_SECONDS * SAMPLE_RATE as usize;
/// How often the test thread checks for progress or a stop.
const POLL: Duration = Duration::from_millis(20);
/// Let the speaker's buffer run out before closing it.
const PLAYBACK_TAIL: Duration = Duration::from_millis(200);

const RECORDING: u8 = 0;
const PLAYING: u8 = 1;
const DONE: u8 = 2;
const FAILED: u8 = 3;

#[derive(Debug, Clone, PartialEq)]
pub enum TestPhase {
    Recording { progress: f32 },
    Playing { progress: f32 },
    Done,
    Failed(String),
}

/// A running test; dropping it stops recording or playback.
pub struct MicTest {
    shared: Arc<Progress>,
    _stop: mpsc::Sender<()>,
}

struct Progress {
    phase: AtomicU8,
    recorded: AtomicUsize,
    played: AtomicUsize,
    length: AtomicUsize,
    error: Mutex<Option<String>>,
}

impl MicTest {
    pub fn start(controls: &Controls) -> Self {
        controls.ensure_loaded();
        let shared = Arc::new(Progress {
            phase: AtomicU8::new(RECORDING),
            recorded: AtomicUsize::new(0),
            played: AtomicUsize::new(0),
            length: AtomicUsize::new(TEST_SAMPLES),
            error: Mutex::new(None),
        });
        let (stop_tx, stop_rx) = mpsc::channel();
        let (controls, progress) = (controls.clone(), shared.clone());
        let spawned = std::thread::Builder::new()
            .name("brumm-mic-test".to_owned())
            .spawn(move || {
                let phase = match run(&controls, &progress, &stop_rx) {
                    Ok(()) => DONE,
                    Err(err) => {
                        tracing::warn!(?err, "microphone test failed");
                        *progress.error.lock().unwrap_or_else(|p| p.into_inner()) =
                            Some(format!("{err:#}"));
                        FAILED
                    }
                };
                progress.phase.store(phase, Ordering::Release);
            });
        if let Err(err) = spawned {
            *shared.error.lock().unwrap_or_else(|p| p.into_inner()) = Some(err.to_string());
            shared.phase.store(FAILED, Ordering::Release);
        }
        Self {
            shared,
            _stop: stop_tx,
        }
    }

    pub fn phase(&self) -> TestPhase {
        let shared = &self.shared;
        let fraction = |done: &AtomicUsize| {
            let length = shared.length.load(Ordering::Relaxed).max(1);
            (done.load(Ordering::Relaxed) as f32 / length as f32).min(1.0)
        };
        match shared.phase.load(Ordering::Acquire) {
            RECORDING => TestPhase::Recording {
                progress: fraction(&shared.recorded),
            },
            PLAYING => TestPhase::Playing {
                progress: fraction(&shared.played),
            },
            DONE => TestPhase::Done,
            _ => TestPhase::Failed(
                shared
                    .error
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
                    .unwrap_or_default(),
            ),
        }
    }
}

/// Records, then plays. Returns early (`Ok`) when the test is dropped.
fn run(controls: &Controls, progress: &Arc<Progress>, stop: &mpsc::Receiver<()>) -> Result<()> {
    let (mut producer, mut consumer) = rtrb::RingBuffer::<f32>::new(TEST_SAMPLES);
    let mut encoder = FrameEncoder::new()?;
    let mut decoder = FrameDecoder::new()?;
    let recorded = progress.clone();
    let (input, _) = open_microphone(controls, MicTaps::default(), move |frame| {
        let Some(packet) = encoder.encode(frame) else {
            return;
        };
        let mut written = 0;
        for sample in decoder.decode_packet(packet) {
            if producer.push(*sample).is_err() {
                break;
            }
            written += 1;
        }
        recorded.recorded.fetch_add(written, Ordering::Relaxed);
    })
    .context("open the microphone")?;
    while progress.recorded.load(Ordering::Relaxed) < TEST_SAMPLES {
        if stopped(stop, POLL) {
            return Ok(());
        }
    }
    drop(input);

    let mut recording = Vec::with_capacity(TEST_SAMPLES);
    while let Ok(sample) = consumer.pop() {
        recording.push(sample);
    }
    progress.length.store(recording.len(), Ordering::Relaxed);
    progress.phase.store(PLAYING, Ordering::Release);
    let played = progress.clone();
    let mut position = 0;
    let (output, _) = open_speaker(controls, false, move |frame| {
        let available = recording.len().saturating_sub(position).min(frame.len());
        frame[..available].copy_from_slice(&recording[position..position + available]);
        frame[available..].fill(0.0);
        position += available;
        played.played.store(position, Ordering::Relaxed);
    })
    .context("open the speaker")?;
    let length = progress.length.load(Ordering::Relaxed);
    while progress.played.load(Ordering::Relaxed) < length {
        if stopped(stop, POLL) {
            return Ok(());
        }
    }
    let _ = stopped(stop, PLAYBACK_TAIL);
    drop(output);
    Ok(())
}

/// Waits up to `timeout`; `true` once the test was dropped.
fn stopped(stop: &mpsc::Receiver<()>, timeout: Duration) -> bool {
    !matches!(stop.recv_timeout(timeout), Err(RecvTimeoutError::Timeout))
}
