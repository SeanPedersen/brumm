//! Sample plumbing between a device's format and the codec's (48 kHz mono): a downmix and a
//! streaming band-limited resampler for devices that do not run at 48 kHz. Pure.
//!
//! The resampler is a windowed sinc (Blackman, [`HALF_TAPS`] input samples on each side), cut
//! off below the lower of the two Nyquist frequencies, so converting 44.1 kHz neither folds
//! high frequencies into the voice band (downsampling) nor leaves images above it
//! (upsampling). Linear interpolation did both. The kernel is tabulated at [`PHASES`] fractional
//! positions and interpolated between them. It adds [`HALF_TAPS`] input samples of latency
//! (about 0.5 ms).

use std::f64::consts::PI;

/// Kernel half-width in input samples.
const HALF_TAPS: usize = 24;
const TAPS: usize = HALF_TAPS * 2;
const PHASES: usize = 256;
/// Passband edge relative to the lower Nyquist frequency: the transition band fits below it.
const CUTOFF: f64 = 0.9;
/// Room for typical device blocks; bigger ones grow the buffer once.
const HISTORY_CAPACITY: usize = 16_384;

/// Appends the mono average of each interleaved frame of `interleaved` to `out`.
pub fn downmix(interleaved: &[f32], channels: usize, out: &mut Vec<f32>) {
    out.extend(
        interleaved
            .chunks_exact(channels)
            .map(|frame| frame.iter().sum::<f32>() / channels as f32),
    );
}

/// Streaming sample-rate conversion: blocks of any size, no seams at block borders.
#[derive(Debug, Clone)]
pub struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Kernel taps for phase p at `[p * TAPS .. (p + 1) * TAPS]`, phases 0..=PHASES.
    table: Vec<f32>,
    /// Input not yet fully used: `HALF_TAPS` samples before `position` and everything after.
    history: Vec<f32>,
    /// Position of the next output sample in `history`.
    position: f64,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32) -> Self {
        let step = f64::from(from_rate) / f64::from(to_rate);
        let mut history = Vec::with_capacity(HISTORY_CAPACITY);
        // Silence before the first sample, so the first output lines up with it.
        history.resize(HALF_TAPS, 0.0);
        Self {
            step,
            table: kernel_table(CUTOFF * step.recip().min(1.0)),
            history,
            position: HALF_TAPS as f64,
        }
    }

    pub fn is_identity(&self) -> bool {
        self.step == 1.0
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        self.history.extend_from_slice(input);
        // The kernel reaches HALF_TAPS samples past the position.
        let last_usable = self.history.len() as f64 - HALF_TAPS as f64;
        while self.position < last_usable {
            out.push(self.sample_at(self.position));
            self.position += self.step;
        }
        let consumed = (self.position as usize).saturating_sub(HALF_TAPS);
        self.history.drain(..consumed);
        self.position -= consumed as f64;
    }

    /// The band-limited value at a fractional position in `history`.
    fn sample_at(&self, position: f64) -> f32 {
        let index = position as usize;
        let phase = (position - index as f64) * PHASES as f64;
        let phase_index = phase as usize;
        let blend = (phase - phase_index as f64) as f32;
        let low = &self.table[phase_index * TAPS..][..TAPS];
        let high = &self.table[(phase_index + 1) * TAPS..][..TAPS];
        let window = &self.history[index + 1 - HALF_TAPS..][..TAPS];
        let mut sum = 0.0f32;
        for ((sample, low), high) in window.iter().zip(low).zip(high) {
            sum += sample * (low + (high - low) * blend);
        }
        sum
    }
}

/// Windowed-sinc taps for each fractional phase: tap `k` weights input `index + 1 - HALF + k`
/// for an output at `index + phase / PHASES`. `cutoff` is relative to the input's Nyquist.
fn kernel_table(cutoff: f64) -> Vec<f32> {
    let mut table = Vec::with_capacity((PHASES + 1) * TAPS);
    for phase in 0..=PHASES {
        let fraction = phase as f64 / PHASES as f64;
        let taps: Vec<f64> = (0..TAPS)
            .map(|tap| {
                let distance = tap as f64 + 1.0 - HALF_TAPS as f64 - fraction;
                cutoff * sinc(cutoff * distance) * blackman(distance / HALF_TAPS as f64)
            })
            .collect();
        // Unity gain at DC for every phase.
        let sum: f64 = taps.iter().sum();
        table.extend(taps.iter().map(|tap| (tap / sum) as f32));
    }
    table
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        (PI * x).sin() / (PI * x)
    }
}

/// Blackman window over `x` in [-1, 1].
fn blackman(x: f64) -> f64 {
    if x.abs() >= 1.0 {
        return 0.0;
    }
    let t = (x + 1.0) / 2.0;
    0.42 - 0.5 * (2.0 * PI * t).cos() + 0.08 * (4.0 * PI * t).cos()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(frequency: f64, rate: u32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| (2.0 * PI * frequency * index as f64 / f64::from(rate)).sin() as f32 * 0.5)
            .collect()
    }

    /// Resamples in uneven blocks, like device callbacks deliver them.
    fn resample(from: u32, to: u32, input: &[f32]) -> Vec<f32> {
        let mut resampler = Resampler::new(from, to);
        let mut out = Vec::new();
        for block in input.chunks(437) {
            resampler.process(block, &mut out);
        }
        out
    }

    fn rms(samples: &[f32]) -> f64 {
        (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / samples.len() as f64).sqrt()
    }

    #[test]
    fn downmix_averages_channels() {
        let mut out = Vec::new();
        downmix(&[1.0, 0.0, 0.5, 0.5], 2, &mut out);
        assert_eq!(out, vec![0.5, 0.5]);
    }

    #[test]
    fn resampling_keeps_the_rate_across_blocks() {
        let out = resample(44_100, 48_000, &vec![0.5; 44_100]);
        // One second of input is one second of output, minus the kernel's look-ahead.
        assert!(out.len().abs_diff(48_000) <= HALF_TAPS * 2, "{}", out.len());
        assert!(
            out[HALF_TAPS * 2..]
                .iter()
                .all(|sample| (*sample - 0.5).abs() < 1e-4)
        );
    }

    #[test]
    fn voice_band_tones_come_out_exact() {
        // Output n is input time n / 48 kHz, so it matches the same tone generated at 48 kHz.
        for frequency in [300.0, 3_000.0, 10_000.0] {
            let out = resample(44_100, 48_000, &sine(frequency, 44_100, 44_100));
            let expected = sine(frequency, 48_000, out.len());
            let settled = HALF_TAPS * 4..out.len() - HALF_TAPS * 4;
            let error: Vec<f32> = out[settled.clone()]
                .iter()
                .zip(&expected[settled])
                .map(|(a, b)| a - b)
                .collect();
            let error_db = 20.0 * (rms(&error) / 0.5f64.sqrt() * 2.0).log10();
            assert!(error_db < -50.0, "{frequency} Hz: {error_db:.1} dB");
        }
    }

    #[test]
    fn tones_above_the_target_nyquist_do_not_fold_back() {
        // 23 kHz is above 44.1 kHz's Nyquist: linear interpolation folds it to 21.1 kHz.
        let out = resample(48_000, 44_100, &sine(23_000.0, 48_000, 48_000));
        let level_db = 20.0 * (rms(&out[1_000..]) / (0.5 / 2f64.sqrt())).log10();
        assert!(level_db < -40.0, "{level_db:.1} dB");
    }

    #[test]
    fn same_rate_passes_through() {
        let mut resampler = Resampler::new(48_000, 48_000);
        let mut out = Vec::new();
        resampler.process(&[0.1, 0.2], &mut out);
        assert_eq!(out, vec![0.1, 0.2]);
    }
}
