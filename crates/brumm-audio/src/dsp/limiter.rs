//! Peak limiter with instant attack: a sample that would pass the ceiling lowers the gain
//! before it is written, so the output never exceeds the ceiling. The gain then recovers
//! smoothly. The last stage before the encoder and the speaker.

use super::{db_to_gain, time_constant};

/// −1 dBFS: headroom for the codec's own overshoot.
pub const CEILING_DB: f32 = -1.0;
const RELEASE_MS: f32 = 80.0;

pub struct Limiter {
    ceiling: f32,
    gain: f32,
    release: f32,
}

impl Limiter {
    pub fn new(ceiling_db: f32) -> Self {
        Self {
            ceiling: db_to_gain(ceiling_db),
            gain: 1.0,
            release: time_constant(RELEASE_MS),
        }
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        for sample in samples {
            if !sample.is_finite() {
                *sample = 0.0;
                continue;
            }
            let recovered = 1.0 - (1.0 - self.gain) * self.release;
            let peak = sample.abs();
            let allowed = if peak > self.ceiling {
                self.ceiling / peak
            } else {
                1.0
            };
            self.gain = recovered.min(allowed);
            *sample = (*sample * self.gain).clamp(-self.ceiling, self.ceiling);
        }
    }

    /// Current gain reduction, for tests and meters.
    pub fn gain(&self) -> f32 {
        self.gain
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new(CEILING_DB)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        SAMPLE_RATE,
        dsp::test_signals::{noise, sine},
    };

    #[test]
    fn never_exceeds_the_ceiling() {
        let mut limiter = Limiter::default();
        let ceiling = db_to_gain(CEILING_DB);
        let mut loud = noise(20.0, SAMPLE_RATE as usize, 7);
        loud.extend(sine(200.0, 8.0, SAMPLE_RATE as usize));
        loud.extend([f32::INFINITY, f32::NAN, -1e30]);
        limiter.process(&mut loud);
        assert!(loud.iter().all(|sample| sample.abs() <= ceiling));
    }

    #[test]
    fn quiet_signals_pass_untouched() {
        let mut limiter = Limiter::default();
        let input = sine(1_000.0, 0.5, 4_800);
        let mut output = input.clone();
        limiter.process(&mut output);
        assert_eq!(input, output);
    }

    #[test]
    fn gain_recovers_after_a_peak() {
        let mut limiter = Limiter::default();
        limiter.process(&mut [4.0]);
        assert!(limiter.gain() < 0.3);
        limiter.process(&mut vec![0.1; SAMPLE_RATE as usize / 2]);
        assert!(limiter.gain() > 0.99);
    }
}
