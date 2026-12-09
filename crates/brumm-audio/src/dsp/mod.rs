//! The microphone's processing stages, pure and at 48 kHz mono: [`highpass`] (rumble, DC),
//! [`denoise`] (RNNoise via nnnoiseless, also the speech probability), [`gate`], [`agc`]
//! (automatic gain), [`limiter`] (never clips), [`floor`] (noise floor of the raw
//! microphone, to spot a system gain set far too high). [`crate::chain`] puts them in order.
//! Every stage works in place on blocks and allocates only when it is created.

pub mod agc;
pub mod denoise;
pub mod floor;
pub mod gate;
pub mod highpass;
pub mod limiter;
pub mod stretch;

use crate::SAMPLE_RATE;

/// Below this a level counts as digital silence (also the floor of every dB reading).
pub const SILENCE_DB: f32 = -100.0;

pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Power (mean square) to dBFS.
pub fn power_to_db(power: f32) -> f32 {
    (10.0 * power.log10()).max(SILENCE_DB)
}

pub fn rms_db(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return SILENCE_DB;
    }
    power_to_db(samples.iter().map(|sample| sample * sample).sum::<f32>() / samples.len() as f32)
}

/// One-pole coefficient: a smoothed value covers ~63 % of a step after `ms` milliseconds.
pub fn time_constant(ms: f32) -> f32 {
    (-1.0 / (ms / 1_000.0 * SAMPLE_RATE as f32)).exp()
}

#[cfg(test)]
pub(crate) mod test_signals {
    use crate::SAMPLE_RATE;

    pub fn sine(frequency: f32, amplitude: f32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                amplitude
                    * (index as f32 * frequency * std::f32::consts::TAU / SAMPLE_RATE as f32).sin()
            })
            .collect()
    }

    /// Deterministic white noise in [-amplitude, amplitude] (xorshift).
    pub fn noise(amplitude: f32, samples: usize, seed: u32) -> Vec<f32> {
        let mut state = seed.max(1);
        (0..samples)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                amplitude * (state as f32 / u32::MAX as f32 * 2.0 - 1.0)
            })
            .collect()
    }

    /// Noise weighted towards low frequencies, like a room's (fans, traffic, air).
    pub fn brown_noise(amplitude: f32, samples: usize, seed: u32) -> Vec<f32> {
        const LEAK: f32 = 0.99;
        let mut level = 0.0;
        noise(amplitude * (1.0 - LEAK), samples, seed)
            .into_iter()
            .map(|step| {
                level = LEAK * level + step;
                level
            })
            .collect()
    }
}
