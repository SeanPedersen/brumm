//! Call tones, synthesized: the ring of an incoming call and the ringback a caller hears while
//! the other side rings. Pure sample generators; [`crate::play_tone`] puts them on the speaker.

use std::f32::consts::TAU;

use anyhow::Result;
use cpal::Stream;

use crate::{controls::Controls, device::open_plain_output};

/// Loud enough to notice, quiet enough not to startle.
const AMPLITUDE: f32 = 0.18;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// An incoming call: two short two-tone bursts, then a pause.
    Ring,
    /// Our outgoing call rings at the other side: a long beep, then a pause.
    Ringback,
}

/// One sounding part of a tone's cycle: `[start, end)` in ms and its frequencies in Hz.
struct Burst {
    start_ms: u32,
    end_ms: u32,
    frequencies: &'static [f32],
}

impl Tone {
    fn cycle_ms(self) -> u32 {
        match self {
            Tone::Ring => 3_000,
            Tone::Ringback => 4_000,
        }
    }

    fn bursts(self) -> &'static [Burst] {
        const RING: &[Burst] = &[
            Burst {
                start_ms: 0,
                end_ms: 400,
                frequencies: &[660.0, 880.0],
            },
            Burst {
                start_ms: 600,
                end_ms: 1_000,
                frequencies: &[660.0, 880.0],
            },
        ];
        const RINGBACK: &[Burst] = &[Burst {
            start_ms: 0,
            end_ms: 1_000,
            frequencies: &[425.0],
        }];
        match self {
            Tone::Ring => RING,
            Tone::Ringback => RINGBACK,
        }
    }
}

/// Mono samples of a tone, endlessly.
pub struct ToneGenerator {
    tone: Tone,
    sample_rate: u32,
    /// Samples produced so far.
    position: u64,
}

impl ToneGenerator {
    pub fn new(tone: Tone, sample_rate: u32) -> Self {
        Self {
            tone,
            sample_rate,
            position: 0,
        }
    }

    pub fn next_sample(&mut self) -> f32 {
        let rate = u64::from(self.sample_rate);
        let cycle_samples = u64::from(self.tone.cycle_ms()) * rate / 1_000;
        let in_cycle = self.position % cycle_samples;
        let ms = (in_cycle * 1_000 / rate) as u32;
        let time = self.position as f32 / self.sample_rate as f32;
        self.position += 1;
        let Some(burst) = self
            .tone
            .bursts()
            .iter()
            .find(|burst| (burst.start_ms..burst.end_ms).contains(&ms))
        else {
            return 0.0;
        };
        let mix: f32 = burst
            .frequencies
            .iter()
            .map(|frequency| (TAU * frequency * time).sin())
            .sum();
        AMPLITUDE * mix / burst.frequencies.len() as f32
    }
}

/// Opens the chosen speaker playing `tone`.
pub(crate) fn open_tone(tone: Tone, controls: &Controls) -> Result<Stream> {
    open_plain_output(controls, |rate| {
        let mut generator = ToneGenerator::new(tone, rate);
        move || generator.next_sample()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn energy(generator: &mut ToneGenerator, ms: u32) -> f32 {
        (0..ms * RATE / 1_000)
            .map(|_| generator.next_sample().abs())
            .sum()
    }

    #[test]
    fn ringback_beeps_then_pauses() {
        let mut generator = ToneGenerator::new(Tone::Ringback, RATE);
        assert!(energy(&mut generator, 1_000) > 1_000.0);
        assert_eq!(energy(&mut generator, 3_000), 0.0);
        assert!(energy(&mut generator, 1_000) > 1_000.0);
    }

    #[test]
    fn ring_has_two_bursts() {
        let mut generator = ToneGenerator::new(Tone::Ring, RATE);
        assert!(energy(&mut generator, 400) > 100.0);
        assert_eq!(energy(&mut generator, 200), 0.0);
        assert!(energy(&mut generator, 400) > 100.0);
        assert_eq!(energy(&mut generator, 2_000), 0.0);
    }

    #[test]
    fn samples_stay_in_range() {
        let mut generator = ToneGenerator::new(Tone::Ring, RATE);
        assert!((0..RATE).all(|_| generator.next_sample().abs() <= AMPLITUDE));
    }
}
