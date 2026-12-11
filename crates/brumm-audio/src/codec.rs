//! Opus at 48 kHz mono in 20 ms frames. [`Framer`] cuts a sample stream into frames,
//! [`FrameEncoder`] encodes one, and [`FrameDecoder`] turns a jitter-buffer step (a frame, a
//! loss, silence) into samples, using the next frame's forward error correction or the codec's
//! loss concealment for gaps. Nothing here allocates after construction.

use anyhow::{Context, Result};
use brumm_core::call::{MAX_FRAME_BYTES, jitter::Step};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};

use crate::{FRAME_SAMPLES, SAMPLE_RATE};

/// Voice is clear at this rate, and it is light even through a relay.
const BITRATE_BPS: i32 = 32_000;
/// Loss the encoder plans its forward error correction for.
const EXPECTED_LOSS_PERCENT: i32 = 10;
/// Voice messages: clear speech at about 3 KB per second, so minutes fit a mailbox letter.
const VOICE_MESSAGE_BITRATE_BPS: i32 = 24_000;

/// Collects samples into whole frames.
pub struct Framer {
    frame: [f32; FRAME_SAMPLES],
    filled: usize,
}

impl Framer {
    pub fn new() -> Self {
        Self {
            frame: [0.0; FRAME_SAMPLES],
            filled: 0,
        }
    }

    /// Adds samples; `on_frame` gets each completed frame (and may change it in place).
    pub fn push(&mut self, mut samples: &[f32], mut on_frame: impl FnMut(&mut [f32])) {
        while !samples.is_empty() {
            let take = (FRAME_SAMPLES - self.filled).min(samples.len());
            self.frame[self.filled..self.filled + take].copy_from_slice(&samples[..take]);
            self.filled += take;
            samples = &samples[take..];
            if self.filled == FRAME_SAMPLES {
                on_frame(&mut self.frame);
                self.filled = 0;
            }
        }
    }
}

impl Default for Framer {
    fn default() -> Self {
        Self::new()
    }
}

pub struct FrameEncoder {
    encoder: Encoder,
    packet: [u8; MAX_FRAME_BYTES],
}

impl FrameEncoder {
    pub fn new() -> Result<Self> {
        let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)
            .context("create Opus encoder")?;
        encoder.set_bitrate(Bitrate::Bits(BITRATE_BPS))?;
        encoder.set_inband_fec(true)?;
        encoder.set_packet_loss_perc(EXPECTED_LOSS_PERCENT)?;
        Ok(Self {
            encoder,
            packet: [0; MAX_FRAME_BYTES],
        })
    }

    /// For a voice message: lower rate, and no forward error correction (a file loses nothing).
    pub fn for_voice_message() -> Result<Self> {
        let mut encoder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)
            .context("create Opus encoder")?;
        encoder.set_bitrate(Bitrate::Bits(VOICE_MESSAGE_BITRATE_BPS))?;
        Ok(Self {
            encoder,
            packet: [0; MAX_FRAME_BYTES],
        })
    }

    /// Samples the decoder outputs before the first real one (Ogg Opus pre-skip).
    pub fn lookahead(&mut self) -> Result<u16> {
        let samples = self
            .encoder
            .get_lookahead()
            .context("read the encoder lookahead")?;
        Ok(u16::try_from(samples).unwrap_or(0))
    }

    /// Encodes one frame of [`FRAME_SAMPLES`].
    pub fn encode(&mut self, frame: &[f32]) -> Option<&[u8]> {
        match self.encoder.encode_float(frame, &mut self.packet) {
            Ok(length) => Some(&self.packet[..length]),
            Err(err) => {
                tracing::warn!(?err, "Opus encoding failed");
                None
            }
        }
    }
}

pub struct FrameDecoder {
    decoder: Decoder,
    frame: [f32; FRAME_SAMPLES],
}

impl FrameDecoder {
    pub fn new() -> Result<Self> {
        Ok(Self {
            decoder: Decoder::new(SAMPLE_RATE, Channels::Mono).context("create Opus decoder")?,
            frame: [0.0; FRAME_SAMPLES],
        })
    }

    /// The samples of one playout step (always one frame long). `packet` holds the bytes the
    /// step refers to (see [`brumm_core::call::jitter::JitterBuffer::pop_into`]).
    pub fn decode(&mut self, step: Step, packet: &[u8]) -> &[f32] {
        let decoded = match step {
            Step::Frame(len) => self
                .decoder
                .decode_float(&packet[..len], &mut self.frame, false),
            Step::Conceal { next: Some(len) } => {
                self.decoder
                    .decode_float(&packet[..len], &mut self.frame, true)
            }
            Step::Conceal { next: None } => self.decoder.decode_float(&[], &mut self.frame, false),
            Step::Wait | Step::Silence => Ok(0),
        };
        let length = decoded.unwrap_or_else(|err| {
            tracing::debug!(?err, "Opus decoding failed");
            0
        });
        self.frame[length.min(FRAME_SAMPLES)..].fill(0.0);
        &self.frame
    }

    /// Forgets the previous packets, before decoding from a new position.
    pub fn reset(&mut self) {
        if let Err(err) = self.decoder.reset_state() {
            tracing::debug!(?err, "Opus decoder reset failed");
        }
    }

    /// Decodes one complete packet.
    pub fn decode_packet(&mut self, packet: &[u8]) -> &[f32] {
        self.decode(Step::Frame(packet.len()), packet)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(samples: usize) -> Vec<f32> {
        (0..samples)
            .map(|index| {
                0.3 * (index as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin()
            })
            .collect()
    }

    #[test]
    fn the_framer_emits_whole_frames_only() {
        let mut framer = Framer::new();
        let mut frames = 0;
        // 2.5 frames in odd blocks: two complete ones, the rest waits.
        for block in sine(FRAME_SAMPLES * 5 / 2).chunks(333) {
            framer.push(block, |frame| {
                assert_eq!(frame.len(), FRAME_SAMPLES);
                frames += 1;
            });
        }
        assert_eq!(frames, 2);
    }

    #[test]
    fn frames_survive_the_round_trip() {
        let mut encoder = FrameEncoder::new().unwrap();
        let input = sine(FRAME_SAMPLES * 2);
        let packets: Vec<Vec<u8>> = input
            .as_chunks::<FRAME_SAMPLES>()
            .0
            .iter()
            .map(|frame| encoder.encode(frame).unwrap().to_vec())
            .collect();
        assert!(packets.iter().all(|packet| packet.len() <= MAX_FRAME_BYTES));

        let mut decoder = FrameDecoder::new().unwrap();
        decoder.decode_packet(&packets[0]);
        let energy: f32 = decoder
            .decode_packet(&packets[1])
            .iter()
            .map(|s| s.abs())
            .sum();
        assert!(energy > 10.0, "{energy}");
    }

    #[test]
    fn gaps_and_silence_decode_to_full_frames() {
        let mut decoder = FrameDecoder::new().unwrap();
        assert_eq!(
            decoder.decode(Step::Conceal { next: None }, &[]).len(),
            FRAME_SAMPLES
        );
        let silent = decoder.decode(Step::Silence, &[]);
        assert_eq!(silent.len(), FRAME_SAMPLES);
        assert!(silent.iter().all(|sample| *sample == 0.0));
    }
}
