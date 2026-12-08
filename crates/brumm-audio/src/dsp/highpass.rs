//! Second-order Butterworth high-pass (RBJ biquad): removes DC offset, handling noise, desk
//! thumps and mains hum below the voice. Internally `f64`, since a cutoff this low relative to
//! 48 kHz puts the poles close to the unit circle.

use crate::SAMPLE_RATE;

/// Below the lowest male voice fundamentals (~85 Hz) still carry little energy.
pub const CUTOFF_HZ: f32 = 90.0;

pub struct HighPass {
    b: [f64; 3],
    a: [f64; 2],
    /// Transposed direct form II state.
    state: [f64; 2],
}

impl HighPass {
    pub fn new(cutoff_hz: f32) -> Self {
        let omega = std::f64::consts::TAU * f64::from(cutoff_hz) / f64::from(SAMPLE_RATE);
        let alpha = omega.sin() / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
        let cos = omega.cos();
        let a0 = 1.0 + alpha;
        Self {
            b: [
                (1.0 + cos) / 2.0 / a0,
                -(1.0 + cos) / a0,
                (1.0 + cos) / 2.0 / a0,
            ],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            state: [0.0; 2],
        }
    }

    pub fn process(&mut self, samples: &mut [f32]) {
        let ([b0, b1, b2], [a1, a2]) = (self.b, self.a);
        let [mut s1, mut s2] = self.state;
        for sample in samples {
            let x = f64::from(*sample);
            let y = b0 * x + s1;
            s1 = b1 * x - a1 * y + s2;
            s2 = b2 * x - a2 * y;
            *sample = y as f32;
        }
        self.state = [s1, s2];
    }
}

impl Default for HighPass {
    fn default() -> Self {
        Self::new(CUTOFF_HZ)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{rms_db, test_signals::sine};

    /// Gain in dB of a steady sine after the filter settled.
    fn response_db(frequency: f32) -> f32 {
        let mut filter = HighPass::default();
        let input = sine(frequency, 0.5, SAMPLE_RATE as usize * 2);
        let mut output = input.clone();
        filter.process(&mut output);
        let settled = SAMPLE_RATE as usize;
        rms_db(&output[settled..]) - rms_db(&input[settled..])
    }

    #[test]
    fn voice_passes() {
        for frequency in [300.0, 1_000.0, 4_000.0] {
            assert!(response_db(frequency).abs() < 0.2, "{frequency} Hz");
        }
    }

    #[test]
    fn cutoff_is_minus_three_db() {
        assert!((response_db(CUTOFF_HZ) + 3.0).abs() < 0.3);
    }

    #[test]
    fn rumble_and_hum_are_cut() {
        // Second order: 12 dB per octave below the cutoff.
        assert!(response_db(20.0) < -24.0);
        assert!(response_db(45.0) < -11.0);
    }

    #[test]
    fn dc_offset_disappears() {
        let mut filter = HighPass::default();
        let mut samples = vec![0.25; SAMPLE_RATE as usize];
        filter.process(&mut samples);
        assert!(
            samples[SAMPLE_RATE as usize / 2..]
                .iter()
                .all(|sample| sample.abs() < 1e-3)
        );
    }
}
