//! A call's streams: the microphone path ends in the Opus encoder and the core's capture queue;
//! the speaker pulls one jitter-buffer step per 20 ms and decodes it. Both callbacks stay
//! real-time safe: frames are queued inline ([`EncodedFrame`]), and the jitter buffer is only
//! tried, never waited for (the network task holds it for microseconds; on a miss this step
//! plays silence and the buffer catches up).

use std::sync::{Mutex, MutexGuard, TryLockError};

use anyhow::Result;
use brumm_core::call::{
    MAX_FRAME_BYTES,
    audio::{AudioLink, EncodedFrame},
    jitter::{JitterBuffer, Step},
};
use cpal::Stream;

use crate::{
    codec::{FrameDecoder, FrameEncoder},
    controls::Controls,
    device::{MicTaps, StreamInfo, Tap, open_microphone, open_speaker},
};

/// `try_lock` attempts on the jitter buffer before the step is given up.
const LOCK_ATTEMPTS: u32 = 64;

/// Observers of a call's audio (diagnostics; `None` costs nothing).
#[derive(Default)]
pub struct Taps {
    pub mic: MicTaps,
    /// Each decoded 20 ms frame at 48 kHz, before volume and the speaker's resampler.
    pub decoded: Option<Tap>,
    /// Each playout step, to count waits and concealments.
    pub playout: Option<Box<dyn FnMut(Step) + Send>>,
    /// Play silence instead of the decoded audio (no feedback through speakers).
    pub mute_speaker: bool,
}

/// Both streams of a call; dropping them closes the devices.
pub struct CallStreams {
    _input: Stream,
    _output: Stream,
    pub input: StreamInfo,
    pub output: StreamInfo,
}

pub(crate) fn open_call(link: &AudioLink, controls: &Controls, taps: Taps) -> Result<CallStreams> {
    let Taps {
        mic,
        mut decoded,
        playout: mut playout_tap,
        mute_speaker,
    } = taps;
    let mut encoder = FrameEncoder::new()?;
    let capture = link.capture.clone();
    let (input, input_info) = open_microphone(controls, mic, move |frame| {
        if let Some(packet) = encoder.encode(frame).and_then(EncodedFrame::new) {
            // A full queue means the network fell behind; this frame is dropped.
            let _ = capture.try_send(packet);
        }
    })?;

    let mut decoder = FrameDecoder::new()?;
    let mut packet = [0u8; MAX_FRAME_BYTES];
    let playout = link.playout.clone();
    let (output, output_info) = open_speaker(controls, mute_speaker, move |frame| {
        let step = try_lock_briefly(&playout)
            .map(|mut buffer| buffer.pop_into(&mut packet))
            .unwrap_or(Step::Wait);
        if let Some(tap) = playout_tap.as_mut() {
            tap(step);
        }
        let samples = decoder.decode(step, &packet);
        if let Some(tap) = decoded.as_mut() {
            tap(samples);
        }
        frame.copy_from_slice(samples);
    })?;

    tracing::info!(
        input = input_info.device,
        input_rate = input_info.config.sample_rate,
        output = output_info.device,
        output_rate = output_info.config.sample_rate,
        "call audio running"
    );
    Ok(CallStreams {
        _input: input,
        _output: output,
        input: input_info,
        output: output_info,
    })
}

fn try_lock_briefly(buffer: &Mutex<JitterBuffer>) -> Option<MutexGuard<'_, JitterBuffer>> {
    for _ in 0..LOCK_ATTEMPTS {
        match buffer.try_lock() {
            Ok(guard) => return Some(guard),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
        }
    }
    None
}
