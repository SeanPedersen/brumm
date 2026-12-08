//! Jitter buffer between the network and the speaker: datagrams arrive late, early, twice or
//! never; the speaker takes one 20 ms frame per tick. Frames are held in a ring indexed by
//! sequence number. Playout starts once [`TARGET_FRAMES`] are buffered; a frame that arrives
//! after its playout time is dropped. A gap is reported as [`Playout::Conceal`] (with the next
//! frame for Opus forward error correction), and latency that piled up (clock drift, a burst
//! after a stall) is cut back to the target.
//!
//! The speaker's audio callback uses [`JitterBuffer::pop_into`]: it copies the packet into the
//! caller's buffer and keeps the spent payload, so the next [`JitterBuffer::push`] (on the
//! network task) frees it. The callback then neither allocates nor frees.

use std::collections::VecDeque;

use super::{MAX_FRAME_BYTES, frame::MediaFrame};

/// Frames buffered before playout starts (60 ms).
pub const TARGET_FRAMES: usize = 3;
/// More buffered than this (300 ms) and the oldest frames are dropped down to the target.
pub const MAX_LATENCY_FRAMES: usize = 15;
/// A frame this far ahead of playout (1 s) means a long stall: playout restarts from it.
pub const MAX_AHEAD_FRAMES: usize = 50;
/// Gaps longer than this (100 ms) go quiet instead of extrapolating the last sound.
pub const MAX_CONCEALED_RUN: u32 = 5;
/// Spent payloads kept for the network task to free: more than a full buffer can retire at once.
const SPENT_CAPACITY: usize = MAX_AHEAD_FRAMES + 1;

/// What the speaker plays next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Playout {
    /// Nothing to play yet (start, or after a long gap): output silence.
    Wait,
    /// The sender is muted.
    Silence,
    Frame(Vec<u8>),
    /// This frame was lost: let the decoder conceal it, from `next` (its FEC data) if present.
    Conceal {
        next: Option<Vec<u8>>,
    },
}

/// [`Playout`] with the packet copied into the caller's buffer: the lengths of the bytes there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Wait,
    Silence,
    Frame(usize),
    Conceal { next: Option<usize> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Slot {
    Missing,
    Silence,
    Audio(Vec<u8>),
}

#[derive(Debug, Default)]
pub struct JitterBuffer {
    /// Sequence number of `slots[0]`; `None` until the first frame.
    next_seq: Option<u32>,
    slots: VecDeque<Slot>,
    buffering: bool,
    /// Frames concealed in a row.
    missing_run: u32,
    /// Payloads already played, freed by the next push.
    spent: Vec<Vec<u8>>,
}

impl JitterBuffer {
    pub fn new() -> Self {
        Self {
            buffering: true,
            slots: VecDeque::with_capacity(MAX_AHEAD_FRAMES),
            spent: Vec::with_capacity(SPENT_CAPACITY),
            ..Self::default()
        }
    }

    pub fn push(&mut self, frame: MediaFrame) {
        self.spent.clear();
        let seq = frame.seq();
        let next = *self.next_seq.get_or_insert(seq);
        if seq < next {
            return;
        }
        let offset = (seq - next) as usize;
        if offset >= MAX_AHEAD_FRAMES {
            // Far ahead of playout (a long stall): restart from this frame.
            self.slots.clear();
            self.next_seq = Some(seq);
            self.buffering = true;
            return self.push(frame);
        }
        if self.slots.len() <= offset {
            self.slots.resize(offset + 1, Slot::Missing);
        }
        let slot = &mut self.slots[offset];
        if *slot == Slot::Missing {
            *slot = match frame {
                MediaFrame::Audio { payload, .. } => Slot::Audio(payload),
                MediaFrame::Silence { .. } => Slot::Silence,
            };
        }
    }

    /// The next 20 ms of playout; call once per frame interval.
    pub fn pop(&mut self) -> Playout {
        let mut packet = [0; MAX_FRAME_BYTES];
        match self.pop_into(&mut packet) {
            Step::Wait => Playout::Wait,
            Step::Silence => Playout::Silence,
            Step::Frame(len) => Playout::Frame(packet[..len].to_vec()),
            Step::Conceal { next } => Playout::Conceal {
                next: next.map(|len| packet[..len].to_vec()),
            },
        }
    }

    /// Like [`Self::pop`], for an audio callback: the packet (or, when concealing, the next one)
    /// is copied into `packet`, and nothing is allocated or freed.
    pub fn pop_into(&mut self, packet: &mut [u8; MAX_FRAME_BYTES]) -> Step {
        let Some(next) = self.next_seq else {
            return Step::Wait;
        };
        if self.slots.is_empty() {
            // Underrun: time moves on, frames for the past are useless when they come.
            self.next_seq = Some(next.wrapping_add(1));
            self.buffering = true;
            self.missing_run += 1;
            return if self.missing_run <= MAX_CONCEALED_RUN {
                Step::Conceal { next: None }
            } else {
                Step::Wait
            };
        }
        if self.buffering {
            if self.slots.len() < TARGET_FRAMES {
                return Step::Wait;
            }
            self.buffering = false;
        }
        let slot = self.slots.pop_front().expect("checked non-empty");
        self.next_seq = Some(next.wrapping_add(1));
        let step = match slot {
            Slot::Audio(payload) => {
                self.missing_run = 0;
                let len = copy_packet(&payload, packet);
                self.retire(Slot::Audio(payload));
                Step::Frame(len)
            }
            Slot::Silence => {
                self.missing_run = 0;
                Step::Silence
            }
            Slot::Missing => {
                self.missing_run += 1;
                let next = match self.slots.front() {
                    Some(Slot::Audio(payload)) => Some(copy_packet(payload, packet)),
                    _ => None,
                };
                Step::Conceal { next }
            }
        };
        self.trim_latency();
        step
    }

    /// Keeps a played payload for the next push to free; drops it only if that list is full.
    fn retire(&mut self, slot: Slot) {
        if let Slot::Audio(payload) = slot
            && self.spent.len() < self.spent.capacity()
        {
            self.spent.push(payload);
        }
    }

    fn trim_latency(&mut self) {
        if self.slots.len() <= MAX_LATENCY_FRAMES {
            return;
        }
        let excess = self.slots.len() - TARGET_FRAMES;
        for _ in 0..excess {
            if let Some(slot) = self.slots.pop_front() {
                self.retire(slot);
            }
        }
        self.next_seq = self.next_seq.map(|seq| seq.wrapping_add(excess as u32));
    }

    /// Frames waiting for playout (including gaps).
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// Copies `payload` into `packet` (frames never exceed it); returns the length.
fn copy_packet(payload: &[u8], packet: &mut [u8; MAX_FRAME_BYTES]) -> usize {
    let len = payload.len().min(MAX_FRAME_BYTES);
    packet[..len].copy_from_slice(&payload[..len]);
    len
}

#[cfg(test)]
mod tests {
    use super::*;

    fn audio(seq: u32) -> MediaFrame {
        MediaFrame::Audio {
            seq,
            payload: seq.to_le_bytes().to_vec(),
        }
    }

    fn played(seq: u32) -> Playout {
        Playout::Frame(seq.to_le_bytes().to_vec())
    }

    #[test]
    fn waits_for_the_target_then_plays_in_order() {
        let mut buffer = JitterBuffer::new();
        assert_eq!(buffer.pop(), Playout::Wait);
        buffer.push(audio(10));
        buffer.push(audio(11));
        assert_eq!(buffer.pop(), Playout::Wait);
        buffer.push(audio(12));
        assert_eq!(buffer.pop(), played(10));
        assert_eq!(buffer.pop(), played(11));
        assert_eq!(buffer.pop(), played(12));
    }

    #[test]
    fn reorders_and_ignores_duplicates_and_late_frames() {
        let mut buffer = JitterBuffer::new();
        for seq in [0, 2, 1, 2] {
            buffer.push(audio(seq));
        }
        assert_eq!(buffer.pop(), played(0));
        buffer.push(audio(0));
        assert_eq!(buffer.pop(), played(1));
        assert_eq!(buffer.pop(), played(2));
    }

    #[test]
    fn a_gap_is_concealed_with_the_next_frame() {
        let mut buffer = JitterBuffer::new();
        for seq in [0, 2, 3] {
            buffer.push(audio(seq));
        }
        assert_eq!(buffer.pop(), played(0));
        assert_eq!(
            buffer.pop(),
            Playout::Conceal {
                next: Some(2u32.to_le_bytes().to_vec())
            }
        );
        assert_eq!(buffer.pop(), played(2));
    }

    #[test]
    fn silence_is_not_a_loss() {
        let mut buffer = JitterBuffer::new();
        buffer.push(MediaFrame::Silence { seq: 0 });
        buffer.push(audio(1));
        buffer.push(audio(2));
        assert_eq!(buffer.pop(), Playout::Silence);
    }

    #[test]
    fn underrun_conceals_briefly_then_waits_and_rebuffers() {
        let mut buffer = JitterBuffer::new();
        for seq in 0..3 {
            buffer.push(audio(seq));
        }
        for seq in 0..3 {
            assert_eq!(buffer.pop(), played(seq));
        }
        for _ in 0..MAX_CONCEALED_RUN {
            assert_eq!(buffer.pop(), Playout::Conceal { next: None });
        }
        assert_eq!(buffer.pop(), Playout::Wait);
        // Playout moved on by 6 frames: frames 3..9 are too late now.
        let resumed = 3 + MAX_CONCEALED_RUN + 1;
        buffer.push(audio(resumed - 1));
        for seq in resumed..resumed + TARGET_FRAMES as u32 {
            buffer.push(audio(seq));
        }
        assert_eq!(buffer.pop(), played(resumed));
    }

    #[test]
    fn piled_up_latency_is_cut_to_the_target() {
        let mut buffer = JitterBuffer::new();
        let newest = MAX_LATENCY_FRAMES as u32 + 5;
        for seq in 0..=newest {
            buffer.push(audio(seq));
        }
        assert_eq!(buffer.pop(), played(0));
        assert_eq!(buffer.len(), TARGET_FRAMES);
        assert_eq!(buffer.pop(), played(newest + 1 - TARGET_FRAMES as u32));
    }

    #[test]
    fn pop_into_copies_and_keeps_spent_payloads_for_push() {
        let mut buffer = JitterBuffer::new();
        for seq in [0, 2, 3] {
            buffer.push(audio(seq));
        }
        let mut packet = [0; MAX_FRAME_BYTES];
        assert_eq!(buffer.pop_into(&mut packet), Step::Frame(4));
        assert_eq!(&packet[..4], &0u32.to_le_bytes());
        assert_eq!(buffer.spent.len(), 1);
        assert_eq!(
            buffer.pop_into(&mut packet),
            Step::Conceal { next: Some(4) }
        );
        assert_eq!(&packet[..4], &2u32.to_le_bytes());
        buffer.push(audio(4));
        assert!(buffer.spent.is_empty());
    }

    #[test]
    fn a_far_jump_restarts_playout() {
        let mut buffer = JitterBuffer::new();
        for seq in 0..3 {
            buffer.push(audio(seq));
        }
        let far = 1000;
        for seq in far..far + TARGET_FRAMES as u32 {
            buffer.push(audio(seq));
        }
        assert_eq!(buffer.pop(), played(far));
    }
}
