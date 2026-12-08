//! The order of the stages, per 20 ms frame at 48 kHz mono.
//!
//! Microphone: high-pass → noise floor reading → input gain → noise suppression (+ speech
//! probability) → level meter → gate → automatic gain → limiter → encoder. The meter reads
//! where the gate decides, so the gate threshold drawn on it means what it says.
//!
//! Speaker: decoder → output volume → limiter → device.

use crate::dsp::{
    agc::AutoGain, db_to_gain, denoise::Denoiser, floor::NoiseFloor, gate::NoiseGate,
    highpass::HighPass, limiter::Limiter, rms_db,
};

/// A sample this close to full scale counts as clipped (by the device or our input gain).
const CLIP_LEVEL: f32 = 0.999;

/// The microphone settings the chain reads every frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MicParams {
    pub input_gain_db: f32,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    pub gate: bool,
    pub gate_threshold_db: f32,
}

/// What one frame looked like, for the level meter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MicReport {
    /// Level where the gate decides (after input gain and suppression).
    pub level_db: f32,
    /// The device delivered full-scale samples, or the input gain pushed some there.
    pub clipped: bool,
    pub gate_open: bool,
    /// RNNoise's speech probability, 0..=1.
    pub speech: f32,
    /// Noise floor of the raw microphone.
    pub floor_db: f32,
    /// The floor is far too loud: the system's microphone gain is set too high.
    pub high_floor: bool,
}

pub struct MicChain {
    highpass: HighPass,
    floor: NoiseFloor,
    input_gain: f32,
    denoiser: Denoiser,
    gate: NoiseGate,
    agc: AutoGain,
    limiter: Limiter,
}

impl MicChain {
    pub fn new() -> Self {
        Self {
            highpass: HighPass::default(),
            floor: NoiseFloor::new(),
            input_gain: 1.0,
            denoiser: Denoiser::new(),
            gate: NoiseGate::new(),
            agc: AutoGain::new(),
            limiter: Limiter::default(),
        }
    }

    /// Processes one frame (a multiple of 10 ms) in place.
    pub fn process(&mut self, frame: &mut [f32], params: &MicParams) -> MicReport {
        let device_clipped = frame.iter().any(|sample| sample.abs() >= CLIP_LEVEL);
        self.highpass.process(frame);
        let floor_db = self.floor.update(rms_db(frame));
        let gain = db_to_gain(params.input_gain_db);
        ramp_gain(frame, self.input_gain, gain);
        self.input_gain = gain;
        let gain_clipped = frame.iter().any(|sample| sample.abs() >= CLIP_LEVEL);
        let speech = self.denoiser.process(frame, params.noise_suppression);
        let level_db = rms_db(frame);
        let gate_open = if params.gate {
            self.gate.process(frame, params.gate_threshold_db)
        } else {
            self.gate.bypass();
            true
        };
        self.agc.process(frame, speech, params.auto_gain);
        self.limiter.process(frame);
        MicReport {
            level_db,
            clipped: device_clipped || gain_clipped,
            gate_open,
            speech,
            floor_db,
            high_floor: self.floor.is_high(),
        }
    }
}

impl Default for MicChain {
    fn default() -> Self {
        Self::new()
    }
}

/// Output volume and a limiter, so loud decoded audio never clips the speaker.
pub struct PlaybackChain {
    volume: f32,
    limiter: Limiter,
}

impl PlaybackChain {
    pub fn new() -> Self {
        Self {
            volume: 1.0,
            limiter: Limiter::default(),
        }
    }

    pub fn process(&mut self, frame: &mut [f32], volume: f32) {
        ramp_gain(frame, self.volume, volume);
        self.volume = volume;
        self.limiter.process(frame);
    }
}

impl Default for PlaybackChain {
    fn default() -> Self {
        Self::new()
    }
}

/// Multiplies by a gain moving linearly from `from` to `to` across the block (no zipper noise
/// while a slider moves).
fn ramp_gain(samples: &mut [f32], from: f32, to: f32) {
    if from == to {
        if to != 1.0 {
            samples.iter_mut().for_each(|sample| *sample *= to);
        }
        return;
    }
    let increment = (to - from) / samples.len().max(1) as f32;
    for (index, sample) in samples.iter_mut().enumerate() {
        *sample *= from + increment * (index + 1) as f32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        FRAME_SAMPLES, SAMPLE_RATE,
        dsp::{
            limiter::CEILING_DB,
            test_signals::{noise, sine},
        },
    };

    const DEFAULTS: MicParams = MicParams {
        input_gain_db: 0.0,
        noise_suppression: true,
        auto_gain: true,
        gate: false,
        gate_threshold_db: -50.0,
    };

    #[test]
    fn the_output_never_clips_even_with_a_hot_input() {
        let mut chain = MicChain::new();
        let params = MicParams {
            input_gain_db: 20.0,
            ..DEFAULTS
        };
        let mut samples = noise(1.0, SAMPLE_RATE as usize, 5);
        let mut clipped = false;
        for frame in samples.as_chunks_mut::<FRAME_SAMPLES>().0 {
            clipped |= chain.process(frame, &params).clipped;
        }
        assert!(clipped);
        let ceiling = db_to_gain(CEILING_DB);
        assert!(samples.iter().all(|sample| sample.abs() <= ceiling));
    }

    #[test]
    fn a_loud_noise_floor_is_reported() {
        let mut chain = MicChain::new();
        let mut samples = noise(0.2, SAMPLE_RATE as usize * 4, 9);
        let mut report = None;
        for frame in samples.as_chunks_mut::<FRAME_SAMPLES>().0 {
            report = Some(chain.process(frame, &DEFAULTS));
        }
        assert!(report.unwrap().high_floor);
    }

    #[test]
    fn the_gate_closes_on_quiet_input() {
        let mut chain = MicChain::new();
        let params = MicParams {
            gate: true,
            noise_suppression: false,
            auto_gain: false,
            ..DEFAULTS
        };
        let mut samples = sine(300.0, 0.001, SAMPLE_RATE as usize);
        let mut report = None;
        for frame in samples.as_chunks_mut::<FRAME_SAMPLES>().0 {
            report = Some(chain.process(frame, &params));
        }
        assert!(!report.unwrap().gate_open);
        assert!(rms_db(&samples[SAMPLE_RATE as usize / 2..]) < -90.0);
    }

    #[test]
    fn playback_volume_scales_and_the_limiter_caps() {
        let mut playback = PlaybackChain::new();
        let mut loud = sine(440.0, 1.4, FRAME_SAMPLES * 4);
        playback.process(&mut loud, 1.0);
        assert!(
            loud.iter()
                .all(|sample| sample.abs() <= db_to_gain(CEILING_DB))
        );

        let mut playback = PlaybackChain::new();
        // The first frame ramps from the previous volume.
        playback.process(&mut sine(440.0, 0.2, FRAME_SAMPLES), 0.5);
        let mut half = sine(440.0, 0.2, FRAME_SAMPLES);
        playback.process(&mut half, 0.5);
        assert!((rms_db(&half) - rms_db(&sine(440.0, 0.1, FRAME_SAMPLES))).abs() < 0.01);
    }
}
