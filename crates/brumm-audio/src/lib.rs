//! Native call audio (SPEC.md §16): [`DeviceAudio`] connects a call's [`AudioLink`] to the
//! chosen microphone and speaker (cpal) through the microphone chain ([`chain`]: high-pass,
//! RNNoise suppression, gate, automatic gain, limiter) and Opus. [`Controls`] carries the
//! user's [`SoundSettings`] to the audio callbacks live, and the level meter back.
//! [`MicMonitor`] feeds the meter while the settings screen is open, [`MicTest`] lets the user
//! hear themselves, [`play_tone`] rings, and [`voice`] records and plays voice messages. Nothing here loads until a call, the settings
//! screen or a ring needs it, so the app's startup and memory stay untouched.
//!
//! cpal streams are not `Send` on every platform, so each lives on its own thread for as long
//! as the returned [`AudioThread`] is held. That thread also reopens the streams when the
//! user picks another device.

mod call;
pub mod chain;
mod codec;
mod controls;
mod device;
pub mod dsp;
mod mic_test;
mod mix;
pub mod settings;
mod tones;
pub mod voice;

use std::{
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Duration,
};

use anyhow::{Context, Result};
use brumm_core::call::audio::{AudioGuard, AudioLink, CallAudio};

pub use call::{CallStreams, Taps};
pub use controls::{Controls, MeterReading};
pub use device::{AudioDevice, DeviceList, MicTaps, StreamInfo, Tap, list_devices};
pub use mic_test::{MicTest, TEST_SECONDS, TestPhase};
pub use settings::{DeviceChoice, SoundSettings};
pub use tones::Tone;

/// The codec's rate: every processing stage runs at it.
pub const SAMPLE_RATE: u32 = 48_000;
/// 20 ms at 48 kHz: one Opus frame, two RNNoise frames.
pub const FRAME_SAMPLES: usize = 960;

/// Opening devices normally takes milliseconds; a hung sound server must not hold a call.
const OPEN_TIMEOUT: Duration = Duration::from_secs(5);
/// How often a stream thread looks for a newly chosen device.
const DEVICE_POLL: Duration = Duration::from_millis(250);

/// The chosen microphone and speaker, with the user's sound settings.
#[derive(Clone)]
pub struct DeviceAudio {
    controls: Controls,
}

impl DeviceAudio {
    pub fn new(controls: Controls) -> Self {
        Self { controls }
    }
}

impl CallAudio for DeviceAudio {
    fn start(&self, link: AudioLink) -> Result<AudioGuard> {
        let (thread, _) = start_call(link, &self.controls, Taps::default())?;
        Ok(Box::new(thread))
    }
}

/// The formats a call's devices were first opened with.
#[derive(Debug, Clone)]
pub struct CallFormats {
    pub input: StreamInfo,
    pub output: StreamInfo,
}

/// Starts a call's audio, optionally with diagnostic taps (they observe the first streams
/// only: a device switch opens new ones without them).
pub fn start_call(
    link: AudioLink,
    controls: &Controls,
    taps: Taps,
) -> Result<(AudioThread, CallFormats)> {
    controls.ensure_loaded();
    let (formats_tx, formats_rx) = mpsc::channel();
    let mut taps = Some(taps);
    let thread_controls = controls.clone();
    let (thread, opened) = spawn_streams("brumm-call-audio", Some(controls.clone()), move || {
        let streams = call::open_call(&link, &thread_controls, taps.take().unwrap_or_default())?;
        let _ = formats_tx.send(CallFormats {
            input: streams.input.clone(),
            output: streams.output.clone(),
        });
        Ok(streams)
    })?;
    opened
        .recv_timeout(OPEN_TIMEOUT)
        .context("the audio devices did not open in time")??;
    let formats = formats_rx.recv().context("the audio thread ended")?;
    Ok((thread, formats))
}

/// Plays `tone` on the chosen speaker until the result is dropped.
pub fn play_tone(tone: Tone, controls: &Controls) -> Result<AudioThread> {
    controls.ensure_loaded();
    let thread_controls = controls.clone();
    let (thread, opened) = spawn_streams("brumm-call-tone", None, move || {
        tones::open_tone(tone, &thread_controls)
    })?;
    opened
        .recv_timeout(OPEN_TIMEOUT)
        .context("the speaker did not open in time")??;
    Ok(thread)
}

/// Keeps the microphone open (chain included) so the level meter moves while the settings
/// screen is shown and no call runs. Opens in the background; never blocks the caller.
pub struct MicMonitor {
    _thread: AudioThread,
    opened: mpsc::Receiver<Result<()>>,
    error: Option<String>,
}

impl MicMonitor {
    pub fn start(controls: &Controls) -> Result<Self> {
        controls.ensure_loaded();
        let thread_controls = controls.clone();
        let (thread, opened) =
            spawn_streams("brumm-mic-monitor", Some(controls.clone()), move || {
                device::open_microphone(&thread_controls, MicTaps::default(), |_| {})
                    .map(|(stream, _)| stream)
            })?;
        Ok(Self {
            _thread: thread,
            opened,
            error: None,
        })
    }

    /// Why the microphone could not be opened, once that is known.
    pub fn error(&mut self) -> Option<&str> {
        if let Ok(Err(err)) = self.opened.try_recv() {
            self.error = Some(format!("{err:#}"));
        }
        self.error.as_deref()
    }
}

/// Keeps audio streams open on their thread; dropping it closes them.
pub struct AudioThread {
    _stop: mpsc::Sender<()>,
}

/// Runs `open` on a new thread and keeps what it returns alive there until the
/// [`AudioThread`] is dropped. With `controls`, a newly chosen device closes the streams and
/// opens them again. The receiver reports whether the first `open` worked.
fn spawn_streams<T: 'static>(
    name: &str,
    controls: Option<Controls>,
    mut open: impl FnMut() -> Result<T> + Send + 'static,
) -> Result<(AudioThread, mpsc::Receiver<Result<()>>)> {
    let (opened_tx, opened_rx) = mpsc::channel();
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let generation = || controls.as_ref().map(Controls::devices_generation);
            let mut opened_generation = generation();
            let mut streams = match open() {
                Ok(streams) => {
                    let _ = opened_tx.send(Ok(()));
                    Some(streams)
                }
                Err(err) => {
                    let _ = opened_tx.send(Err(err));
                    return;
                }
            };
            loop {
                match stop_rx.recv_timeout(DEVICE_POLL) {
                    Err(RecvTimeoutError::Timeout) => {}
                    // A message or a dropped sender: stop.
                    _ => return,
                }
                if generation() == opened_generation {
                    continue;
                }
                opened_generation = generation();
                // The old device must close before the new one opens (some only allow one).
                drop(streams.take());
                streams = open()
                    .inspect_err(|err| tracing::warn!(?err, "could not switch the audio device"))
                    .ok();
            }
        })
        .context("start the audio thread")?;
    Ok((AudioThread { _stop: stop_tx }, opened_rx))
}
