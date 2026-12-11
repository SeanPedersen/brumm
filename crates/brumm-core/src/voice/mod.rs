//! Voice messages, the pure part: a voice message is an ordinary file message (`Body::File`)
//! whose name is `voice-….ogg` and whose bytes are a standard Ogg Opus file (RFC 7845), 48 kHz
//! mono in 20 ms packets. Nothing on the wire changes, so voice messages flow through chats,
//! groups, the mailbox and history sync like any file, and a client without a player shows a
//! file that any audio player opens.
//!
//! The bubble's waveform travels inside the file as an OpusTags comment ([`WAVEFORM_TAG`],
//! [`WAVEFORM_BARS`] hex bytes), the duration is the last page's granule position. [`probe`]
//! reads both without decoding audio; [`read_packets`] collects the packets for playback.
//! Encoding and playback live in `brumm-audio` (native only).

pub mod ogg;

use crate::mailbox::MAX_MAILBOX_BYTES;

pub const FILE_PREFIX: &str = "voice-";
pub const FILE_EXTENSION: &str = ".ogg";
/// How a voice message shows in quotes, the chat list and notifications.
pub const SNIPPET: &str = "🎤 Voice message";
pub const SAMPLE_RATE: u32 = 48_000;
/// Samples per packet: the recorder always encodes 20 ms frames.
pub const PACKET_SAMPLES: u64 = 960;
/// Waveform resolution stored in the file; the bubble resamples it to its width.
pub const WAVEFORM_BARS: usize = 100;
/// Room for the file message's envelope (name, sealing) in the mailbox budget.
const ENVELOPE_MARGIN_BYTES: usize = 32 * 1024;
/// A recording stops at this size, so it still reaches a contact who is offline.
pub const MAX_VOICE_BYTES: usize = MAX_MAILBOX_BYTES - ENVELOPE_MARGIN_BYTES;
const WAVEFORM_TAG: &str = "BRUMM_WAVEFORM";
const VENDOR: &str = "brumm";
const OPUS_HEAD: &[u8; 8] = b"OpusHead";
const OPUS_TAGS: &[u8; 8] = b"OpusTags";
const OPUS_HEAD_VERSION: u8 = 1;
const OPUS_HEAD_BYTES: usize = 19;
const MONO: u8 = 1;
/// The bitstream serial number; a file holds one stream, so any value works.
const STREAM_SERIAL: u32 = 0x6272_6D6D;
const MS_PER_SECOND: u64 = 1_000;

/// Whether a file message is a voice message, judged by its name.
pub fn is_voice_name(name: &str) -> bool {
    name.starts_with(FILE_PREFIX) && name.ends_with(FILE_EXTENSION)
}

/// The file name of a voice message recorded at `stamp` (e.g. `2026-12-09_14-03-22`).
pub fn file_name(stamp: &str) -> String {
    format!("{FILE_PREFIX}{stamp}{FILE_EXTENSION}")
}

/// What the bubble needs before anything plays.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceInfo {
    pub duration_ms: u64,
    /// Loudness per bar, `0..=255`; empty when the file carries no waveform.
    pub waveform: Vec<u8>,
}

/// The encoded packets of a voice message, stored back to back.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Packets {
    data: Vec<u8>,
    ends: Vec<u32>,
    /// Decoder samples to drop at the start (the encoder's lookahead).
    pub pre_skip: u16,
}

impl Packets {
    pub fn with_capacity(pre_skip: u16, bytes: usize, packets: usize) -> Self {
        Self {
            data: Vec::with_capacity(bytes),
            ends: Vec::with_capacity(packets),
            pre_skip,
        }
    }

    pub fn push(&mut self, packet: &[u8]) {
        self.data.extend_from_slice(packet);
        self.ends.push(self.data.len() as u32);
    }

    pub fn len(&self) -> usize {
        self.ends.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }

    /// Encoded size of all packets.
    pub fn bytes(&self) -> usize {
        self.data.len()
    }

    pub fn get(&self, index: usize) -> Option<&[u8]> {
        let end = *self.ends.get(index)? as usize;
        let start = index
            .checked_sub(1)
            .map_or(0, |previous| self.ends[previous] as usize);
        Some(&self.data[start..end])
    }

    /// Playable length in samples (every packet holds [`PACKET_SAMPLES`]).
    pub fn samples(&self) -> u64 {
        (self.len() as u64 * PACKET_SAMPLES).saturating_sub(u64::from(self.pre_skip))
    }

    /// The complete Ogg Opus file.
    pub fn to_file(&self, waveform: &[u8]) -> Vec<u8> {
        let head = opus_head(self.pre_skip);
        let tags = opus_tags(waveform);
        ogg::write(
            STREAM_SERIAL,
            &[&head, &tags],
            (0..self.len()).map(|index| ogg::Packet {
                data: self.get(index).unwrap_or_default(),
                granule: (index as u64 + 1) * PACKET_SAMPLES,
            }),
        )
    }
}

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut head = Vec::with_capacity(OPUS_HEAD_BYTES);
    head.extend_from_slice(OPUS_HEAD);
    head.push(OPUS_HEAD_VERSION);
    head.push(MONO);
    head.extend_from_slice(&pre_skip.to_le_bytes());
    head.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes()); // output gain
    head.push(0); // channel mapping family: mono/stereo
    head
}

fn opus_tags(waveform: &[u8]) -> Vec<u8> {
    let comment = format!("{WAVEFORM_TAG}={}", hex(waveform));
    let mut tags = Vec::new();
    tags.extend_from_slice(OPUS_TAGS);
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR.as_bytes());
    tags.extend_from_slice(&1u32.to_le_bytes());
    tags.extend_from_slice(&(comment.len() as u32).to_le_bytes());
    tags.extend_from_slice(comment.as_bytes());
    tags
}

/// Duration and waveform, read from the headers and the last page only.
pub fn probe(bytes: &[u8]) -> Option<VoiceInfo> {
    let mut headers = HeaderReader::default();
    let mut last_granule = 0;
    for page in ogg::pages(bytes) {
        if !headers.done() {
            for (piece, ends) in page.pieces() {
                headers.feed(piece, ends)?;
            }
        }
        last_granule = page.granule;
    }
    let (pre_skip, waveform) = headers.finish()?;
    let samples = last_granule.saturating_sub(u64::from(pre_skip));
    Some(VoiceInfo {
        duration_ms: samples * MS_PER_SECOND / u64::from(SAMPLE_RATE),
        waveform,
    })
}

/// Every audio packet, for playback. `None` if this is not a mono Ogg Opus file.
pub fn read_packets(bytes: &[u8]) -> Option<Packets> {
    let mut headers = HeaderReader::default();
    let mut packets = Packets::with_capacity(0, bytes.len(), bytes.len() / 64);
    let mut partial: Vec<u8> = Vec::new();
    for page in ogg::pages(bytes) {
        for (piece, ends) in page.pieces() {
            if !headers.done() {
                headers.feed(piece, ends)?;
                continue;
            }
            if !ends {
                partial.extend_from_slice(piece);
            } else if partial.is_empty() {
                packets.push(piece);
            } else {
                partial.extend_from_slice(piece);
                packets.push(&partial);
                partial.clear();
            }
        }
    }
    let (pre_skip, _) = headers.finish()?;
    packets.pre_skip = pre_skip;
    Some(packets)
}

/// Collects the two header packets (OpusHead, OpusTags), which may span pages.
#[derive(Default)]
struct HeaderReader {
    current: Vec<u8>,
    pre_skip: Option<u16>,
    waveform: Option<Vec<u8>>,
}

impl HeaderReader {
    fn done(&self) -> bool {
        self.waveform.is_some()
    }

    /// `None` on a header that is not mono Opus.
    fn feed(&mut self, piece: &[u8], ends: bool) -> Option<()> {
        self.current.extend_from_slice(piece);
        if !ends {
            return Some(());
        }
        let packet = std::mem::take(&mut self.current);
        if self.pre_skip.is_none() {
            self.pre_skip = Some(parse_head(&packet)?);
        } else {
            self.waveform = Some(parse_tags(&packet)?);
        }
        Some(())
    }

    fn finish(self) -> Option<(u16, Vec<u8>)> {
        Some((self.pre_skip?, self.waveform?))
    }
}

fn parse_head(packet: &[u8]) -> Option<u16> {
    if packet.len() < OPUS_HEAD_BYTES || &packet[..8] != OPUS_HEAD || packet[9] != MONO {
        return None;
    }
    Some(u16::from_le_bytes([packet[10], packet[11]]))
}

/// The waveform comment, or an empty waveform when the tags carry none.
fn parse_tags(packet: &[u8]) -> Option<Vec<u8>> {
    let rest = packet.strip_prefix(OPUS_TAGS)?;
    let (_vendor, mut rest) = take_string(rest)?;
    let count = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
    rest = &rest[4..];
    let prefix = format!("{WAVEFORM_TAG}=");
    for _ in 0..count {
        let (comment, next) = take_string(rest)?;
        rest = next;
        if let Some(value) = comment.strip_prefix(prefix.as_bytes()) {
            return Some(unhex(value).unwrap_or_default());
        }
    }
    Some(Vec::new())
}

fn take_string(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let length = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    let rest = &bytes[4..];
    Some((rest.get(..length)?, &rest[length..]))
}

/// [`WAVEFORM_BARS`] loudness values from one level per 20 ms frame (linear, `0..=1`),
/// scaled so the loudest bar is full height.
pub fn waveform(levels: &[f32]) -> Vec<u8> {
    if levels.is_empty() {
        return Vec::new();
    }
    let bars: Vec<f32> = (0..WAVEFORM_BARS)
        .map(|bar| {
            let start = bar * levels.len() / WAVEFORM_BARS;
            let end = ((bar + 1) * levels.len() / WAVEFORM_BARS)
                .max(start + 1)
                .min(levels.len());
            let bucket = &levels[start.min(levels.len() - 1)..end];
            bucket.iter().copied().fold(0.0, f32::max)
        })
        .collect();
    let loudest = bars.iter().copied().fold(0.0, f32::max);
    if loudest <= 0.0 {
        return vec![0; WAVEFORM_BARS];
    }
    bars.iter()
        .map(|bar| (bar / loudest * f32::from(u8::MAX)).round() as u8)
        .collect()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &[u8]) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    text.chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_packets(count: usize) -> Packets {
        let mut packets = Packets::with_capacity(312, 0, count);
        for index in 0..count {
            packets.push(&vec![index as u8; 40 + index % 30]);
        }
        packets
    }

    #[test]
    fn names_mark_voice_messages() {
        let name = file_name("2026-12-09_14-03-22");
        assert_eq!(name, "voice-2026-12-09_14-03-22.ogg");
        assert!(is_voice_name(&name));
        assert!(!is_voice_name("voice-notes.txt"));
        assert!(!is_voice_name("song.ogg"));
    }

    #[test]
    fn a_file_round_trips_duration_waveform_and_packets() {
        let packets = sample_packets(250); // 5 s
        let wave = waveform(
            &(0..250)
                .map(|index| index as f32 / 250.0)
                .collect::<Vec<_>>(),
        );
        let file = packets.to_file(&wave);

        let info = probe(&file).expect("probe");
        assert_eq!(info.waveform, wave);
        assert_eq!(info.duration_ms, (250 * 960 - 312) * 1000 / 48_000);

        let read = read_packets(&file).expect("packets");
        assert_eq!(read, packets);
        assert_eq!(read.samples(), 250 * 960 - 312);
    }

    #[test]
    fn other_files_are_not_voice() {
        assert_eq!(probe(b"not an ogg file"), None);
        assert_eq!(read_packets(&[]), None);
    }

    #[test]
    fn the_waveform_is_normalized_to_the_loudest_bar() {
        let wave = waveform(&[0.0, 0.1, 0.2, 0.4]);
        assert_eq!(wave.len(), WAVEFORM_BARS);
        assert_eq!(wave.iter().copied().max(), Some(u8::MAX));
        assert_eq!(wave[0], 0);
        assert_eq!(waveform(&[]), Vec::<u8>::new());
        assert_eq!(waveform(&[0.0; 3]), vec![0; WAVEFORM_BARS]);
    }
}
