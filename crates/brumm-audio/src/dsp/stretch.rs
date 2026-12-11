//! Time stretching that keeps the pitch (WSOLA, waveform-similarity overlap-add), for playing
//! voice messages at 1.5× or 2×. Hann-windowed frames are overlap-added at a fixed output hop;
//! the input advances by `hop × speed`, and each frame starts where the input looks most like
//! the natural continuation of the previous frame (within ±[`SEARCH`]), so the waveform has no
//! phase jumps. At speed 1 the frames are not moved and the output equals the input.
//!
//! Pull model for an audio callback: [`Stretcher::fill`] asks its source for input as needed.
//! Buffers are reserved up front; nothing allocates while it runs.

/// 30 ms at 48 kHz: several pitch periods of the lowest voices.
const WINDOW: usize = 1_440;
/// Output advance per frame: half a window, where periodic Hann windows sum to one.
const HOP: usize = WINDOW / 2;
/// How far a frame may move from its nominal position (7.5 ms, beyond half a pitch period).
const SEARCH: usize = 360;
/// The similarity search tries every second offset and compares every fourth sample.
const SEARCH_STEP: usize = 2;
const COMPARE_STEP: usize = 4;
pub const MIN_SPEED: f32 = 0.5;
pub const MAX_SPEED: f32 = 2.0;
/// Speeds this close to 1 play the input unchanged.
const UNITY_TOLERANCE: f32 = 1.0e-3;
/// Largest block a source pushes at once (120 ms, the longest Opus packet).
pub const MAX_PUSH: usize = 5_760;
const INPUT_CAPACITY: usize = 4 * (WINDOW + 2 * SEARCH) + MAX_PUSH;
/// Keeps the similarity score finite for silent candidates.
const ENERGY_FLOOR: f32 = 1.0e-9;

pub struct Stretcher {
    window: Vec<f32>,
    input: Vec<f32>,
    /// Nominal start of the next frame in `input`.
    next: f64,
    /// Where the previous frame would naturally continue in `input` (its start plus a hop);
    /// `None` before the first frame.
    continuation: Option<usize>,
    /// Input samples dropped from the front of `input` so far.
    dropped: u64,
    /// Length of the real input once the source ended (zeros follow).
    end: Option<usize>,
    overlap: Vec<f32>,
    ready: Vec<f32>,
    ready_read: usize,
    drained: bool,
}

impl Default for Stretcher {
    fn default() -> Self {
        Self::new()
    }
}

impl Stretcher {
    pub fn new() -> Self {
        let window = (0..WINDOW)
            .map(|index| 0.5 - 0.5 * (std::f32::consts::TAU * index as f32 / WINDOW as f32).cos())
            .collect();
        Self {
            window,
            input: Vec::with_capacity(INPUT_CAPACITY),
            next: 0.0,
            continuation: None,
            dropped: 0,
            end: None,
            overlap: vec![0.0; WINDOW],
            ready: Vec::with_capacity(HOP),
            ready_read: 0,
            drained: false,
        }
    }

    /// Back to empty, for a new position in the source.
    pub fn reset(&mut self) {
        self.input.clear();
        self.next = 0.0;
        self.continuation = None;
        self.dropped = 0;
        self.end = None;
        self.overlap.fill(0.0);
        self.ready.clear();
        self.ready_read = 0;
        self.drained = false;
    }

    /// Adds source samples (at most [`MAX_PUSH`] per call).
    pub fn push(&mut self, samples: &[f32]) {
        self.input.extend_from_slice(samples);
    }

    /// Input samples consumed since the last reset: what the output has reached in the source.
    pub fn source_position(&self) -> u64 {
        self.dropped + self.next as u64
    }

    /// Everything the source gave has been played.
    pub fn is_drained(&self) -> bool {
        self.drained && self.ready_read == self.ready.len()
    }

    /// Fills `out` at `speed`. `source` is called when more input is needed: it pushes some
    /// and returns `true`, or returns `false` once it has nothing more. Returns the samples
    /// written; fewer than `out.len()` only after the end.
    pub fn fill(
        &mut self,
        out: &mut [f32],
        speed: f32,
        mut source: impl FnMut(&mut Self) -> bool,
    ) -> usize {
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let mut written = 0;
        loop {
            written += self.pop(&mut out[written..]);
            if written == out.len() || self.is_drained() {
                return written;
            }
            if self.step(speed) {
                continue;
            }
            if self.end.is_some() {
                self.flush();
            } else if !source(self) {
                self.finish_input();
            }
        }
    }

    fn pop(&mut self, out: &mut [f32]) -> usize {
        let available = &self.ready[self.ready_read..];
        let count = available.len().min(out.len());
        out[..count].copy_from_slice(&available[..count]);
        self.ready_read += count;
        count
    }

    fn finish_input(&mut self) {
        self.end = Some(self.input.len());
        // Silence after the end lets the last frames be read whole.
        let padded = self.input.len() + WINDOW + 2 * SEARCH;
        self.input.resize(padded, 0.0);
    }

    /// The last half window, once no frame is left.
    fn flush(&mut self) {
        if self.drained {
            return;
        }
        self.ready.clear();
        self.ready.extend_from_slice(&self.overlap[..HOP]);
        self.ready_read = 0;
        self.drained = true;
    }

    /// Synthesizes one hop of output; `false` when more input is needed (or the input ended).
    fn step(&mut self, speed: f32) -> bool {
        let nominal = self.next.round() as usize;
        if self.end.is_some_and(|end| nominal >= end) {
            return false;
        }
        let natural = self.continuation;
        let needed = (nominal + SEARCH).max(natural.unwrap_or(0)) + WINDOW;
        if self.input.len() < needed {
            return false;
        }
        let start = match natural {
            Some(natural) if (speed - 1.0).abs() > UNITY_TOLERANCE => {
                self.most_similar(nominal, natural)
            }
            _ => nominal,
        };
        let frame = &self.input[start..start + WINDOW];
        for ((sum, sample), weight) in self.overlap.iter_mut().zip(frame).zip(&self.window) {
            *sum += sample * weight;
        }
        self.ready.clear();
        self.ready.extend_from_slice(&self.overlap[..HOP]);
        self.ready_read = 0;
        self.overlap.copy_within(HOP.., 0);
        self.overlap[WINDOW - HOP..].fill(0.0);
        self.continuation = Some(start + HOP);
        self.next += HOP as f64 * f64::from(speed);
        self.compact();
        true
    }

    /// The frame start near `nominal` whose samples best match those at `natural`.
    fn most_similar(&self, nominal: usize, natural: usize) -> usize {
        let target = &self.input[natural..natural + WINDOW];
        let first = nominal.saturating_sub(SEARCH);
        let mut best = (nominal, f32::MIN);
        for start in (first..=nominal + SEARCH).step_by(SEARCH_STEP) {
            let candidate = &self.input[start..start + WINDOW];
            let (mut correlation, mut energy) = (0.0f32, ENERGY_FLOOR);
            for index in (0..WINDOW).step_by(COMPARE_STEP) {
                correlation += candidate[index] * target[index];
                energy += candidate[index] * candidate[index];
            }
            let score = correlation / energy.sqrt();
            if score > best.1 {
                best = (start, score);
            }
        }
        best.0
    }

    /// Drops input no later frame can reach, keeping `input` within its reserved capacity.
    fn compact(&mut self) {
        let reachable = (self.next as usize)
            .saturating_sub(SEARCH)
            .min(self.continuation.unwrap_or(0));
        if reachable == 0 {
            return;
        }
        self.input.drain(..reachable);
        self.dropped += reachable as u64;
        self.next -= reachable as f64;
        self.continuation = self.continuation.map(|natural| natural - reachable);
        self.end = self.end.map(|end| end.saturating_sub(reachable));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f32 = 48_000.0;
    const BLOCK: usize = 960;

    fn tone(frequency: f32, samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| 0.5 * (std::f32::consts::TAU * frequency * index as f32 / RATE).sin())
            .collect()
    }

    /// Runs `input` through at `speed` in callback-sized blocks.
    fn stretch(input: &[f32], speed: f32) -> Vec<f32> {
        let mut stretcher = Stretcher::new();
        let mut chunks = input.chunks(BLOCK);
        let mut output = Vec::new();
        let mut block = [0.0; BLOCK];
        loop {
            let written = stretcher.fill(&mut block, speed, |stretcher| match chunks.next() {
                Some(chunk) => {
                    stretcher.push(chunk);
                    true
                }
                None => false,
            });
            output.extend_from_slice(&block[..written]);
            if written < BLOCK {
                return output;
            }
        }
    }

    fn zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0))
            .count()
    }

    #[test]
    fn speed_one_returns_the_input_after_the_fade_in() {
        let input = tone(220.0, 48_000);
        let output = stretch(&input, 1.0);
        assert!(
            output.len().abs_diff(input.len()) <= WINDOW,
            "{}",
            output.len()
        );
        for (index, (out, original)) in output.iter().zip(&input).enumerate().skip(HOP) {
            assert!(
                (out - original).abs() < 1.0e-4,
                "sample {index}: {out} vs {original}"
            );
        }
    }

    #[test]
    fn faster_playback_is_shorter_and_keeps_the_pitch() {
        let input = tone(200.0, 96_000);
        for speed in [1.5f32, 2.0] {
            let output = stretch(&input, speed);
            let expected = input.len() as f32 / speed;
            assert!(
                (output.len() as f32 - expected).abs() < 2.0 * WINDOW as f32,
                "{speed}: {} vs {expected}",
                output.len()
            );
            // Same tone: the zero-crossing rate per second stays the same.
            let middle = &output[WINDOW..output.len() - WINDOW];
            let rate = zero_crossings(middle) as f32 / middle.len() as f32 * RATE / 2.0;
            assert!((rate - 200.0).abs() < 10.0, "{speed}: {rate} Hz");
        }
    }

    #[test]
    fn the_position_follows_the_source() {
        let input = tone(300.0, 48_000);
        let mut stretcher = Stretcher::new();
        let mut chunks = input.chunks(BLOCK);
        let mut block = [0.0; BLOCK];
        for _ in 0..10 {
            stretcher.fill(&mut block, 2.0, |stretcher| match chunks.next() {
                Some(chunk) => {
                    stretcher.push(chunk);
                    true
                }
                None => false,
            });
        }
        let position = stretcher.source_position() as f32;
        let expected = 10.0 * BLOCK as f32 * 2.0;
        assert!(
            (position - expected).abs() < WINDOW as f32 * 2.0,
            "{position} vs {expected}"
        );
    }
}
