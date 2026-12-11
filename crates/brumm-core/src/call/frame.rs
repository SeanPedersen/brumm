//! Media datagram format: `kind (1 byte) ‖ seq (u32 LE) ‖ payload`. One datagram carries one
//! 20 ms frame; `seq` counts frames from the start of the call, also while muted, so the
//! receiver can tell lost frames from silence.

use super::MAX_FRAME_BYTES;

const HEADER_BYTES: usize = 5;
const KIND_AUDIO: u8 = 0;
/// Muted (or no audio yet): keeps the sequence and shows the sender is alive.
const KIND_SILENCE: u8 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaFrame {
    /// An encoded audio frame.
    Audio {
        seq: u32,
        payload: Vec<u8>,
    },
    Silence {
        seq: u32,
    },
}

impl MediaFrame {
    pub fn seq(&self) -> u32 {
        match self {
            MediaFrame::Audio { seq, .. } | MediaFrame::Silence { seq } => *seq,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let (kind, seq, payload): (u8, u32, &[u8]) = match self {
            MediaFrame::Audio { seq, payload } => (KIND_AUDIO, *seq, payload),
            MediaFrame::Silence { seq } => (KIND_SILENCE, *seq, &[]),
        };
        let mut bytes = Vec::with_capacity(HEADER_BYTES + payload.len());
        bytes.push(kind);
        bytes.extend_from_slice(&seq.to_le_bytes());
        bytes.extend_from_slice(payload);
        bytes
    }

    /// `None` for anything malformed, unknown or oversized (dropped like a lost datagram).
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let (&kind, rest) = bytes.split_first()?;
        let seq = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?);
        let payload = &rest[4..];
        match kind {
            KIND_AUDIO if !payload.is_empty() && payload.len() <= MAX_FRAME_BYTES => {
                Some(MediaFrame::Audio {
                    seq,
                    payload: payload.to_vec(),
                })
            }
            KIND_SILENCE if payload.is_empty() => Some(MediaFrame::Silence { seq }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        for frame in [
            MediaFrame::Audio {
                seq: 7,
                payload: vec![1, 2, 3],
            },
            MediaFrame::Silence { seq: u32::MAX },
        ] {
            assert_eq!(MediaFrame::decode(&frame.encode()), Some(frame));
        }
    }

    #[test]
    fn malformed_frames_are_dropped() {
        assert_eq!(MediaFrame::decode(&[]), None);
        assert_eq!(MediaFrame::decode(&[KIND_AUDIO, 1, 0, 0]), None);
        assert_eq!(MediaFrame::decode(&[KIND_AUDIO, 1, 0, 0, 0]), None);
        assert_eq!(MediaFrame::decode(&[KIND_SILENCE, 1, 0, 0, 0, 9]), None);
        assert_eq!(MediaFrame::decode(&[9, 1, 0, 0, 0, 9]), None);
        let oversized = MediaFrame::Audio {
            seq: 1,
            payload: vec![0; MAX_FRAME_BYTES + 1],
        };
        assert_eq!(MediaFrame::decode(&oversized.encode()), None);
    }
}
