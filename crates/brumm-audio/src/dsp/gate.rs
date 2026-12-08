//! Noise gate: mutes the microphone while its level stays below a threshold, so steady room
//! noise is not sent between sentences. It opens within milliseconds, stays open for a hold
//! time after the level drops (word endings, short pauses), then fades out. It closes a few dB
//! below where it opens, so a level near the threshold does not flutter.

use super::{rms_db, time_constant};
use crate::SAMPLE_RATE;

pub const DEFAULT_THRESHOLD_DB: f32 = -50.0;
/// Level detection runs on blocks this long (5 ms).
const DETECT_SAMPLES: usize = SAMPLE_RATE as usize / 200;
const HOLD_MS: u32 = 250;
const ATTACK_MS: f32 = 2.0;
const RELEASE_MS: f32 = 60.0;
/// Closing threshold below the opening one.
const HYSTERESIS_DB: f32 = 4.0;

pub struct NoiseGate {
    open: bool,
    /// Samples the gate stays open after the level fell below the threshold.
    hold_left: u32,
    gain: f32,
    attack: f32,
    release: f32,
}

impl NoiseGate {
    pub fn new() -> Self {
        Self {
            open: false,
            hold_left: 0,
            gain: 0.0,
            attack: time_constant(ATTACK_MS),
            release: time_constant(RELEASE_MS),
        }
    }

    /// Gates `samples` in place; returns whether the gate is open at the end.
    pub fn process(&mut self, samples: &mut [f32], threshold_db: f32) -> bool {
        let hold_samples = HOLD_MS * SAMPLE_RATE / 1_000;
        for block in samples.chunks_mut(DETECT_SAMPLES) {
            let level = rms_db(block);
            if level >= threshold_db || (self.open && level >= threshold_db - HYSTERESIS_DB) {
                self.open = true;
                self.hold_left = hold_samples;
            } else if self.hold_left > 0 {
                self.hold_left = self.hold_left.saturating_sub(block.len() as u32);
            } else {
                self.open = false;
            }
            let (target, coefficient) = if self.open {
                (1.0, self.attack)
            } else {
                (0.0, self.release)
            };
            for sample in block {
                self.gain = target + (self.gain - target) * coefficient;
                *sample *= self.gain;
            }
        }
        self.open
    }

    /// Fully open, for when the gate is switched off (so switching it on starts from open).
    pub fn bypass(&mut self) {
        self.open = true;
        self.gain = 1.0;
        self.hold_left = 0;
    }
}

impl Default for NoiseGate {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::{db_to_gain, test_signals::sine};

    const MS: usize = SAMPLE_RATE as usize / 1_000;

    fn run(gate: &mut NoiseGate, level_db: f32, ms: usize) -> (Vec<f32>, bool) {
        let mut samples = sine(440.0, db_to_gain(level_db + 3.0), ms * MS);
        let open = gate.process(&mut samples, DEFAULT_THRESHOLD_DB);
        (samples, open)
    }

    #[test]
    fn loud_signal_opens_within_milliseconds() {
        let mut gate = NoiseGate::new();
        let (samples, open) = run(&mut gate, -20.0, 20);
        assert!(open);
        let tail = rms_db(&samples[10 * MS..]);
        assert!((tail + 20.0).abs() < 0.5, "{tail}");
    }

    #[test]
    fn quiet_signal_stays_muted() {
        let mut gate = NoiseGate::new();
        let (samples, open) = run(&mut gate, -65.0, 200);
        assert!(!open);
        assert!(samples.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn short_pauses_are_held_then_the_gate_fades_out() {
        let mut gate = NoiseGate::new();
        run(&mut gate, -20.0, 100);
        let (pause, open) = run(&mut gate, -70.0, HOLD_MS as usize - 50);
        assert!(open, "held through a short pause");
        assert!(rms_db(&pause) > -75.0);
        let (after, open) = run(&mut gate, -70.0, 800);
        assert!(!open);
        // Ten release time constants after the hold ended: down to digital silence.
        assert_eq!(rms_db(&after[700 * MS..]), crate::dsp::SILENCE_DB);
    }

    #[test]
    fn level_just_below_the_threshold_keeps_an_open_gate_open() {
        let mut gate = NoiseGate::new();
        run(&mut gate, -45.0, 50);
        let (_, open) = run(&mut gate, DEFAULT_THRESHOLD_DB - HYSTERESIS_DB / 2.0, 1_000);
        assert!(open);
    }
}
