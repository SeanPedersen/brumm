//! Automatic gain control: brings speech to [`TARGET_DB`] whatever the microphone's level. It
//! learns only from frames the suppressor calls speech, so pauses and room noise never raise
//! the gain. The gain moves at most a few dB per second (no pumping) and is ramped across each
//! block (no zipper noise); the limiter after it catches peaks.

use super::{db_to_gain, rms_db};
use crate::SAMPLE_RATE;

/// Speech RMS we aim for; its peaks sit ~12 dB higher, below the limiter's ceiling.
pub const TARGET_DB: f32 = -18.0;
pub const MAX_GAIN_DB: f32 = 20.0;
pub const MIN_GAIN_DB: f32 = -20.0;
/// A frame counts as speech above this probability…
const SPEECH_PROBABILITY: f32 = 0.6;
/// …and above this level (a whisper at the far side of the room is not a level to aim at).
const MIN_SPEECH_DB: f32 = -65.0;
/// Weight of a new speech frame in the speech level (~200 ms of speech to follow a change).
const LEVEL_ADAPT: f32 = 0.1;
const MAX_RISE_DB_PER_SECOND: f32 = 8.0;
const MAX_FALL_DB_PER_SECOND: f32 = 20.0;

pub struct AutoGain {
    /// Smoothed level of recent speech, `None` before any.
    speech_db: Option<f32>,
    gain_db: f32,
    /// Linear gain at the end of the previous block (ramp start).
    applied: f32,
}

impl AutoGain {
    pub fn new() -> Self {
        Self {
            speech_db: None,
            gain_db: 0.0,
            applied: 1.0,
        }
    }

    /// Applies the gain to `samples` in place; `enabled == false` ramps back to unity.
    pub fn process(&mut self, samples: &mut [f32], speech_probability: f32, enabled: bool) {
        if samples.is_empty() {
            return;
        }
        let level = rms_db(samples);
        if enabled && speech_probability >= SPEECH_PROBABILITY && level > MIN_SPEECH_DB {
            let speech = match self.speech_db {
                Some(speech) => speech + (level - speech) * LEVEL_ADAPT,
                None => level,
            };
            self.speech_db = Some(speech);
            let wanted = (TARGET_DB - speech).clamp(MIN_GAIN_DB, MAX_GAIN_DB);
            let seconds = samples.len() as f32 / SAMPLE_RATE as f32;
            let step = (wanted - self.gain_db).clamp(
                -MAX_FALL_DB_PER_SECOND * seconds,
                MAX_RISE_DB_PER_SECOND * seconds,
            );
            self.gain_db += step;
        }
        let target = if enabled {
            db_to_gain(self.gain_db)
        } else {
            1.0
        };
        let start = self.applied;
        let increment = (target - start) / samples.len() as f32;
        for (index, sample) in samples.iter_mut().enumerate() {
            *sample *= start + increment * (index + 1) as f32;
        }
        self.applied = target;
    }

    pub fn gain_db(&self) -> f32 {
        self.gain_db
    }
}

impl Default for AutoGain {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FRAME_SAMPLES, dsp::test_signals::sine};

    const SPEECH: f32 = 0.9;
    const FRAMES_PER_SECOND: usize = 50;

    /// Output level of the last frame after `seconds` of a steady tone at `level_db`.
    fn settle(agc: &mut AutoGain, level_db: f32, probability: f32, seconds: usize) -> f32 {
        // A sine's RMS is 3 dB below its amplitude.
        let input = sine(500.0, db_to_gain(level_db + 3.01), FRAME_SAMPLES);
        let mut last = input.clone();
        for _ in 0..seconds * FRAMES_PER_SECOND {
            last.copy_from_slice(&input);
            agc.process(&mut last, probability, true);
        }
        rms_db(&last)
    }

    #[test]
    fn quiet_speech_is_raised_to_the_target() {
        let level = settle(&mut AutoGain::new(), -35.0, SPEECH, 5);
        assert!((level - TARGET_DB).abs() < 1.0, "{level}");
    }

    #[test]
    fn loud_speech_is_lowered_to_the_target() {
        let level = settle(&mut AutoGain::new(), -4.0, SPEECH, 2);
        assert!((level - TARGET_DB).abs() < 1.0, "{level}");
    }

    #[test]
    fn the_gain_is_capped() {
        let mut agc = AutoGain::new();
        settle(&mut agc, -60.0, SPEECH, 10);
        assert_eq!(agc.gain_db(), MAX_GAIN_DB);
    }

    #[test]
    fn noise_between_words_does_not_raise_the_gain() {
        let mut agc = AutoGain::new();
        let level = settle(&mut agc, -50.0, 0.1, 5);
        assert_eq!(agc.gain_db(), 0.0);
        assert!((level + 50.0).abs() < 0.1);
    }

    #[test]
    fn switched_off_it_is_unity() {
        let mut agc = AutoGain::new();
        settle(&mut agc, -35.0, SPEECH, 3);
        let input = sine(500.0, 0.1, FRAME_SAMPLES);
        let mut output = input.clone();
        agc.process(&mut output, SPEECH, false);
        agc.process(&mut output, SPEECH, false);
        output.copy_from_slice(&input);
        agc.process(&mut output, SPEECH, false);
        assert_eq!(output, input);
    }
}
