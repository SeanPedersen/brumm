//! Noise floor of the raw microphone, by minimum tracking: the quietest recent 20 ms frame,
//! rising slowly so that a noisier room is noticed too. A floor far above a quiet room's
//! (−60 dBFS and lower) means the system's microphone gain or boost is set too high: hiss and
//! hum are amplified before brumm sees them, and no filter can undo clipping.

use super::SILENCE_DB;

/// A floor above this is "too loud" (a quiet room with a sane gain is well below).
pub const HIGH_FLOOR_DB: f32 = -40.0;
/// The floor follows a quieter frame at once and rises by this much per frame (~3 dB/s).
const RISE_PER_FRAME_DB: f32 = 0.06;
/// Frames before a verdict (3 s): a floor needs some pauses to be found.
const SETTLE_FRAMES: u32 = 150;

pub struct NoiseFloor {
    floor_db: f32,
    frames: u32,
}

impl NoiseFloor {
    pub fn new() -> Self {
        Self {
            floor_db: SILENCE_DB,
            frames: 0,
        }
    }

    /// Feeds one frame's level; returns the current floor.
    pub fn update(&mut self, level_db: f32) -> f32 {
        self.floor_db = if self.frames == 0 {
            level_db
        } else {
            level_db.min(self.floor_db + RISE_PER_FRAME_DB)
        };
        self.frames = self.frames.saturating_add(1);
        self.floor_db
    }

    pub fn is_high(&self) -> bool {
        self.frames >= SETTLE_FRAMES && self.floor_db > HIGH_FLOOR_DB
    }
}

impl Default for NoiseFloor {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_pauses_not_speech() {
        let mut floor = NoiseFloor::new();
        for frame in 0..SETTLE_FRAMES * 2 {
            // Speech at −20 with a pause every tenth frame at −65.
            floor.update(if frame % 10 == 0 { -65.0 } else { -20.0 });
        }
        assert!(!floor.is_high());
    }

    #[test]
    fn a_loud_floor_is_reported_after_settling() {
        let mut floor = NoiseFloor::new();
        for _ in 0..SETTLE_FRAMES - 1 {
            floor.update(-18.0);
        }
        assert!(!floor.is_high(), "not before it settled");
        floor.update(-18.0);
        assert!(floor.is_high());
    }
}
