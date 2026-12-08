//! Noise suppression with RNNoise (nnnoiseless, pure Rust): a small recurrent network
//! estimates per-band gains on 10 ms frames at 48 kHz and also says how likely the frame is
//! speech. That probability drives [`super::agc`], so the suppressor runs even when switched
//! off; its output is then the input delayed by the same 10 ms, so toggling it does not jump.
//!
//! It removes room-like noise (most energy low, like fans and traffic) almost completely, but
//! flat broadband hiss only by some dB.
//!
//! RNNoise expects 16-bit sample values as `f32`, hence the scaling. Its FFT plans and scratch
//! buffers are created on the first frame of each thread and reused after that.

use nnnoiseless::DenoiseState;

/// RNNoise's frame: 10 ms at 48 kHz.
pub const DENOISE_FRAME: usize = DenoiseState::FRAME_SIZE;
const PCM_SCALE: f32 = 32_768.0;

pub struct Denoiser {
    state: Box<DenoiseState<'static>>,
    scaled: [f32; DENOISE_FRAME],
    output: [f32; DENOISE_FRAME],
    /// The previous input frame: what to output when suppression is off (same delay).
    previous: [f32; DENOISE_FRAME],
    /// The first output fades in from nothing and is dropped.
    warmed_up: bool,
}

impl Denoiser {
    pub fn new() -> Self {
        Self {
            state: DenoiseState::new(),
            scaled: [0.0; DENOISE_FRAME],
            output: [0.0; DENOISE_FRAME],
            previous: [0.0; DENOISE_FRAME],
            warmed_up: false,
        }
    }

    /// Processes `samples` (a multiple of [`DENOISE_FRAME`]) in place: denoised if `suppress`,
    /// else delayed only. Returns the highest speech probability (0..=1) among its frames.
    pub fn process(&mut self, samples: &mut [f32], suppress: bool) -> f32 {
        debug_assert_eq!(samples.len() % DENOISE_FRAME, 0);
        let mut speech = 0.0f32;
        for frame in samples.as_chunks_mut::<DENOISE_FRAME>().0 {
            for (scaled, sample) in self.scaled.iter_mut().zip(frame.iter()) {
                *scaled = sample * PCM_SCALE;
            }
            speech = speech.max(self.state.process_frame(&mut self.output, &self.scaled));
            if suppress && self.warmed_up {
                for (sample, denoised) in self.previous.iter_mut().zip(&self.output) {
                    *sample = denoised / PCM_SCALE;
                }
            }
            if suppress && !self.warmed_up {
                self.previous.fill(0.0);
            }
            self.warmed_up = true;
            // `previous` now holds this step's output; keep the current input for next time.
            for (sample, previous) in frame.iter_mut().zip(self.previous.iter_mut()) {
                std::mem::swap(sample, previous);
            }
        }
        speech
    }
}

impl Default for Denoiser {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SAMPLE_RATE,
        dsp::{
            rms_db,
            test_signals::{brown_noise, noise},
        },
    };

    /// Input and output level (dB) of the last second, and the highest speech probability.
    fn suppress(mut samples: Vec<f32>) -> (f32, f32, f32) {
        let mut denoiser = Denoiser::new();
        let last_second = samples.len() - SAMPLE_RATE as usize..;
        let input_db = rms_db(&samples[last_second.clone()]);
        let mut speech = 0.0f32;
        for frame in samples.as_chunks_mut::<{ DENOISE_FRAME * 2 }>().0 {
            speech = speech.max(denoiser.process(frame, true));
        }
        (input_db, rms_db(&samples[last_second]), speech)
    }

    #[test]
    fn room_noise_alone_is_removed() {
        let (input_db, output_db, speech) =
            suppress(brown_noise(0.3, SAMPLE_RATE as usize * 3, 11));
        assert!(output_db < input_db - 40.0, "{input_db} → {output_db}");
        assert!(speech < 0.5, "noise is not speech: {speech}");
    }

    /// Flat hiss up to 24 kHz is far from RNNoise's training noise: it is reduced, not removed.
    /// (A microphone that hisses like this has its system gain set too high; see `floor`.)
    #[test]
    fn flat_hiss_is_reduced() {
        let (input_db, output_db, _) = suppress(noise(0.1, SAMPLE_RATE as usize * 6, 5));
        assert!(output_db < input_db - 6.0, "{input_db} → {output_db}");
    }

    #[test]
    fn switched_off_it_only_delays() {
        let mut denoiser = Denoiser::new();
        let input = noise(0.2, DENOISE_FRAME * 4, 3);
        let mut output = input.clone();
        denoiser.process(&mut output, false);
        assert!(output[..DENOISE_FRAME].iter().all(|sample| *sample == 0.0));
        assert_eq!(output[DENOISE_FRAME..], input[..DENOISE_FRAME * 3]);
    }
}
