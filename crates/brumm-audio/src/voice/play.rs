//! Playing a voice message on the chosen speaker. The speaker callback decodes one packet at a
//! time (no decoded copy of the whole message in memory) and runs it through the
//! [`Stretcher`], so 1.5× and 2× keep the voice's pitch. Position, seeks and speed cross
//! between the UI and the callback as atomics. A newly chosen speaker reopens the stream at the
//! current position.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use anyhow::Result;
use brumm_core::voice::{PACKET_SAMPLES, Packets, SAMPLE_RATE};

use crate::{
    AudioThread, codec::FrameDecoder, controls::Controls, device::open_speaker,
    dsp::stretch::Stretcher, spawn_streams,
};

/// No seek pending.
const NO_SEEK: u64 = u64::MAX;
/// Packets decoded and dropped before a seek target, so the decoder has settled (80 ms, as
/// RFC 7845 advises).
const PREROLL_PACKETS: usize = 4;

/// A voice message playing; dropping it stops playback.
pub struct VoicePlayer {
    shared: Arc<Shared>,
    _thread: AudioThread,
    opened: mpsc::Receiver<Result<()>>,
    error: Option<String>,
    total_samples: u64,
}

struct Shared {
    /// Source samples played.
    position: AtomicU64,
    seek: AtomicU64,
    speed: AtomicU32,
    finished: AtomicBool,
}

impl VoicePlayer {
    /// Starts at `from` (a fraction of the length) without waiting for the speaker to open.
    pub fn start(controls: &Controls, clip: Arc<Packets>, from: f32, speed: f32) -> Result<Self> {
        controls.ensure_loaded();
        let total_samples = clip.samples();
        let shared = Arc::new(Shared {
            position: AtomicU64::new(0),
            seek: AtomicU64::new(fraction_to_samples(from, total_samples)),
            speed: AtomicU32::new(speed.to_bits()),
            finished: AtomicBool::new(false),
        });
        let (thread_controls, thread_shared) = (controls.clone(), shared.clone());
        let (thread, opened) =
            spawn_streams("brumm-voice-player", Some(controls.clone()), move || {
                let mut source = Source::new(clip.clone(), thread_shared.clone())?;
                open_speaker(&thread_controls, false, move |frame| source.fill(frame))
                    .map(|(stream, _)| stream)
            })?;
        Ok(Self {
            shared,
            _thread: thread,
            opened,
            error: None,
            total_samples,
        })
    }

    pub fn progress(&self) -> f32 {
        if self.total_samples == 0 {
            return 0.0;
        }
        (self.shared.position.load(Ordering::Relaxed) as f32 / self.total_samples as f32).min(1.0)
    }

    pub fn position(&self) -> Duration {
        let samples = self
            .shared
            .position
            .load(Ordering::Relaxed)
            .min(self.total_samples);
        Duration::from_secs_f64(samples as f64 / f64::from(SAMPLE_RATE))
    }

    pub fn seek(&self, fraction: f32) {
        let target = fraction_to_samples(fraction, self.total_samples);
        self.shared.position.store(target, Ordering::Relaxed);
        self.shared.seek.store(target, Ordering::Release);
    }

    pub fn set_speed(&self, speed: f32) {
        self.shared.speed.store(speed.to_bits(), Ordering::Relaxed);
    }

    pub fn is_finished(&self) -> bool {
        self.shared.finished.load(Ordering::Acquire)
    }

    /// Why the speaker could not be opened, once that is known.
    pub fn error(&mut self) -> Option<&str> {
        if let Ok(Err(err)) = self.opened.try_recv() {
            self.error = Some(format!("{err:#}"));
        }
        self.error.as_deref()
    }
}

fn fraction_to_samples(fraction: f32, total: u64) -> u64 {
    (f64::from(fraction.clamp(0.0, 1.0)) * total as f64) as u64
}

/// What the speaker callback owns.
struct Source {
    cursor: Cursor,
    stretcher: Stretcher,
    shared: Arc<Shared>,
    /// Source sample the stretcher started from.
    base: u64,
}

impl Source {
    fn new(packets: Arc<Packets>, shared: Arc<Shared>) -> Result<Self> {
        let mut source = Self {
            cursor: Cursor {
                packets,
                decoder: FrameDecoder::new()?,
                next: 0,
                skip: 0,
            },
            stretcher: Stretcher::new(),
            base: 0,
            shared,
        };
        // A reopened speaker (device switch) continues where the last one was.
        let start = match source.shared.seek.swap(NO_SEEK, Ordering::Acquire) {
            NO_SEEK => source.shared.position.load(Ordering::Relaxed),
            target => target,
        };
        source.jump(start);
        Ok(source)
    }

    fn jump(&mut self, sample: u64) {
        self.cursor.seek(sample);
        self.stretcher.reset();
        self.base = sample;
        self.shared.finished.store(false, Ordering::Release);
    }

    fn fill(&mut self, frame: &mut [f32]) {
        let target = self.shared.seek.swap(NO_SEEK, Ordering::Acquire);
        if target != NO_SEEK {
            self.jump(target);
        }
        if self.shared.finished.load(Ordering::Relaxed) {
            frame.fill(0.0);
            return;
        }
        let speed = f32::from_bits(self.shared.speed.load(Ordering::Relaxed));
        let cursor = &mut self.cursor;
        let written = self
            .stretcher
            .fill(frame, speed, |stretcher| cursor.push_next(stretcher));
        frame[written..].fill(0.0);
        self.shared.position.store(
            self.base + self.stretcher.source_position(),
            Ordering::Relaxed,
        );
        if self.stretcher.is_drained() {
            self.shared.finished.store(true, Ordering::Release);
        }
    }
}

/// Reads packets in order and decodes them.
struct Cursor {
    packets: Arc<Packets>,
    decoder: FrameDecoder,
    next: usize,
    /// Decoded samples still to drop (pre-skip, or the part of a packet before a seek target).
    skip: usize,
}

impl Cursor {
    fn seek(&mut self, sample: u64) {
        let absolute = sample + u64::from(self.packets.pre_skip);
        let packet = (absolute / PACKET_SAMPLES) as usize;
        self.decoder.reset();
        for index in packet.saturating_sub(PREROLL_PACKETS)..packet {
            if let Some(bytes) = self.packets.get(index) {
                self.decoder.decode_packet(bytes);
            }
        }
        self.next = packet;
        self.skip = (absolute % PACKET_SAMPLES) as usize;
    }

    /// Pushes the next packet's samples; `false` at the end.
    fn push_next(&mut self, stretcher: &mut Stretcher) -> bool {
        let Some(bytes) = self.packets.get(self.next) else {
            return false;
        };
        self.next += 1;
        let samples = self.decoder.decode_packet(bytes);
        stretcher.push(&samples[self.skip.min(samples.len())..]);
        self.skip = 0;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FRAME_SAMPLES, codec::FrameEncoder};

    const SECONDS: usize = 2;

    /// A voice message of a steady tone, as the recorder would build it.
    fn tone_clip() -> Arc<Packets> {
        let mut encoder = FrameEncoder::for_voice_message().unwrap();
        let mut packets = Packets::with_capacity(encoder.lookahead().unwrap(), 0, 0);
        let samples = SECONDS * SAMPLE_RATE as usize;
        let tone: Vec<f32> = (0..samples)
            .map(|index| {
                0.3 * (index as f32 * 330.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin()
            })
            .collect();
        for frame in tone.as_chunks::<FRAME_SAMPLES>().0 {
            packets.push(encoder.encode(frame).unwrap());
        }
        let file = packets.to_file(&[]);
        Arc::new(brumm_core::voice::read_packets(&file).unwrap())
    }

    fn shared(seek: u64, speed: f32) -> Arc<Shared> {
        Arc::new(Shared {
            position: AtomicU64::new(0),
            seek: AtomicU64::new(seek),
            speed: AtomicU32::new(speed.to_bits()),
            finished: AtomicBool::new(false),
        })
    }

    /// Frames played until the source reports the end.
    fn frames_until_finished(source: &mut Source) -> (usize, f32) {
        let mut frame = [0.0; FRAME_SAMPLES];
        let mut energy = 0.0;
        for played in 1..10_000 {
            source.fill(&mut frame);
            energy += frame.iter().map(|sample| sample.abs()).sum::<f32>();
            if source.shared.finished.load(Ordering::Relaxed) {
                return (played, energy);
            }
        }
        panic!("never finished");
    }

    #[test]
    fn a_clip_plays_to_its_end_at_each_speed() {
        let clip = tone_clip();
        let frames_per_second = SAMPLE_RATE as usize / FRAME_SAMPLES;
        for speed in [1.0f32, 1.5, 2.0] {
            let shared = shared(0, speed);
            let mut source = Source::new(clip.clone(), shared.clone()).unwrap();
            let (frames, energy) = frames_until_finished(&mut source);
            let expected = (SECONDS * frames_per_second) as f32 / speed;
            assert!(
                (frames as f32 - expected).abs() < 4.0,
                "{speed}×: {frames} vs {expected}"
            );
            assert!(energy > 1_000.0, "{speed}×: silent ({energy})");
            let position = shared.position.load(Ordering::Relaxed);
            assert!(
                position.abs_diff(clip.samples()) < 2 * FRAME_SAMPLES as u64,
                "{position}"
            );
        }
    }

    #[test]
    fn a_seek_continues_from_the_target() {
        let clip = tone_clip();
        let shared = shared(clip.samples() / 2, 1.0);
        let mut source = Source::new(clip.clone(), shared).unwrap();
        let (frames, _) = frames_until_finished(&mut source);
        let half = SECONDS * SAMPLE_RATE as usize / FRAME_SAMPLES / 2;
        assert!(frames.abs_diff(half) <= 2, "{frames} vs {half}");
    }
}
