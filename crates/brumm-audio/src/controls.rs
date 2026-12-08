//! [`Controls`]: the sound settings shared by the UI and the audio threads, live.
//!
//! The UI edits a [`SoundSettings`] and hands it to [`Controls::set`]. The numbers and switches
//! go into atomics that the audio callbacks read every 20 ms frame, so a change is heard at
//! once and no stream restarts. A different device bumps a generation counter instead; the
//! thread that owns the streams (not a callback) reopens them. The other way round, the
//! microphone chain publishes each frame's [`MicReport`] for the level meter.
//!
//! The file is read on first use (a call, the settings screen), not when the app starts.

use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, Once,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
};

use crate::{
    chain::{MicParams, MicReport},
    dsp::SILENCE_DB,
    settings::{DeviceChoice, SoundSettings},
};

/// Cheap to clone; every clone shares the same settings and meter.
#[derive(Clone)]
pub struct Controls(Arc<Shared>);

struct Shared {
    path: Option<PathBuf>,
    loaded: Once,
    settings: Mutex<SoundSettings>,
    saved: Mutex<Option<SoundSettings>>,
    live: LiveParams,
    meter: MeterCells,
    devices_generation: AtomicU64,
}

/// What the callbacks read; written only by [`Controls::set`].
struct LiveParams {
    input_gain_db: AtomicF32,
    output_volume: AtomicF32,
    gate_threshold_db: AtomicF32,
    noise_suppression: AtomicBool,
    auto_gain: AtomicBool,
    gate: AtomicBool,
}

/// What the microphone chain last measured.
struct MeterCells {
    level_db: AtomicF32,
    floor_db: AtomicF32,
    speech: AtomicF32,
    frames: AtomicU64,
    clipped_frames: AtomicU64,
    gate_open: AtomicBool,
    high_floor: AtomicBool,
}

/// A snapshot of the level meter.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MeterReading {
    pub level_db: f32,
    pub floor_db: f32,
    pub speech: f32,
    /// Frames measured so far; it stops moving when no microphone stream runs.
    pub frames: u64,
    /// Frames with clipping so far; a change means it just clipped.
    pub clipped_frames: u64,
    pub gate_open: bool,
    pub high_floor: bool,
}

impl Controls {
    /// Settings kept in `path` (read on first use).
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::build(Some(path.into()), SoundSettings::default())
    }

    /// Settings that are never saved (examples, tests).
    pub fn in_memory(settings: SoundSettings) -> Self {
        let controls = Self::build(None, SoundSettings::default());
        controls.0.loaded.call_once(|| {});
        controls.set(settings);
        controls
    }

    fn build(path: Option<PathBuf>, settings: SoundSettings) -> Self {
        let shared = Shared {
            path,
            loaded: Once::new(),
            live: LiveParams {
                input_gain_db: AtomicF32::new(settings.input_gain_db),
                output_volume: AtomicF32::new(settings.output_volume),
                gate_threshold_db: AtomicF32::new(settings.gate_threshold_db),
                noise_suppression: AtomicBool::new(settings.noise_suppression),
                auto_gain: AtomicBool::new(settings.auto_gain),
                gate: AtomicBool::new(settings.gate),
            },
            meter: MeterCells {
                level_db: AtomicF32::new(SILENCE_DB),
                floor_db: AtomicF32::new(SILENCE_DB),
                speech: AtomicF32::new(0.0),
                frames: AtomicU64::new(0),
                clipped_frames: AtomicU64::new(0),
                gate_open: AtomicBool::new(false),
                high_floor: AtomicBool::new(false),
            },
            settings: Mutex::new(settings),
            saved: Mutex::new(None),
            devices_generation: AtomicU64::new(0),
        };
        Self(Arc::new(shared))
    }

    /// Reads the file the first time; later calls return at once.
    pub fn ensure_loaded(&self) {
        self.0.loaded.call_once(|| {
            let Some(path) = &self.0.path else { return };
            let settings = SoundSettings::load(path);
            *lock(&self.0.saved) = Some(settings.clone());
            self.apply(settings);
        });
    }

    pub fn settings(&self) -> SoundSettings {
        self.ensure_loaded();
        lock(&self.0.settings).clone()
    }

    /// Applies `settings` to running streams at once; a new device reopens them.
    pub fn set(&self, settings: SoundSettings) {
        self.ensure_loaded();
        self.apply(settings);
    }

    fn apply(&self, settings: SoundSettings) {
        let live = &self.0.live;
        live.input_gain_db.store(settings.input_gain_db);
        live.output_volume.store(settings.output_volume);
        live.gate_threshold_db.store(settings.gate_threshold_db);
        live.noise_suppression
            .store(settings.noise_suppression, Ordering::Relaxed);
        live.auto_gain.store(settings.auto_gain, Ordering::Relaxed);
        live.gate.store(settings.gate, Ordering::Relaxed);
        let mut current = lock(&self.0.settings);
        let devices_changed = current.input_device != settings.input_device
            || current.output_device != settings.output_device;
        *current = settings;
        if devices_changed {
            self.0.devices_generation.fetch_add(1, Ordering::Release);
        }
    }

    /// Writes the file if the settings changed since they were read or last saved.
    pub fn save(&self) -> std::io::Result<()> {
        let Some(path) = &self.0.path else {
            return Ok(());
        };
        let settings = self.settings();
        let mut saved = lock(&self.0.saved);
        if saved.as_ref() == Some(&settings) {
            return Ok(());
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        settings.save(path)?;
        *saved = Some(settings);
        Ok(())
    }

    pub fn meter(&self) -> MeterReading {
        let meter = &self.0.meter;
        MeterReading {
            level_db: meter.level_db.load(),
            floor_db: meter.floor_db.load(),
            speech: meter.speech.load(),
            frames: meter.frames.load(Ordering::Relaxed),
            clipped_frames: meter.clipped_frames.load(Ordering::Relaxed),
            gate_open: meter.gate_open.load(Ordering::Relaxed),
            high_floor: meter.high_floor.load(Ordering::Relaxed),
        }
    }

    /// For the microphone callback: lock-free.
    pub(crate) fn mic_params(&self) -> MicParams {
        let live = &self.0.live;
        MicParams {
            input_gain_db: live.input_gain_db.load(),
            noise_suppression: live.noise_suppression.load(Ordering::Relaxed),
            auto_gain: live.auto_gain.load(Ordering::Relaxed),
            gate: live.gate.load(Ordering::Relaxed),
            gate_threshold_db: live.gate_threshold_db.load(),
        }
    }

    /// For the speaker callback: lock-free.
    pub(crate) fn output_volume(&self) -> f32 {
        self.0.live.output_volume.load()
    }

    /// From the microphone callback: lock-free.
    pub(crate) fn publish(&self, report: &MicReport) {
        let meter = &self.0.meter;
        meter.level_db.store(report.level_db);
        meter.floor_db.store(report.floor_db);
        meter.speech.store(report.speech);
        meter.gate_open.store(report.gate_open, Ordering::Relaxed);
        meter.high_floor.store(report.high_floor, Ordering::Relaxed);
        if report.clipped {
            meter.clipped_frames.fetch_add(1, Ordering::Relaxed);
        }
        meter.frames.fetch_add(1, Ordering::Relaxed);
    }

    /// The chosen devices (not for callbacks: takes a lock).
    pub(crate) fn devices(&self) -> (Option<DeviceChoice>, Option<DeviceChoice>) {
        let settings = self.settings();
        (settings.input_device, settings.output_device)
    }

    /// Changes whenever a different device is chosen.
    pub(crate) fn devices_generation(&self) -> u64 {
        self.0.devices_generation.load(Ordering::Acquire)
    }
}

/// A poisoned lock only means another thread panicked mid-update; the value is still usable.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn new(value: f32) -> Self {
        Self(AtomicU32::new(value.to_bits()))
    }

    fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn store(&self, value: f32) {
        self.0.store(value.to_bits(), Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_is_live_and_devices_bump_the_generation() {
        let controls = Controls::in_memory(SoundSettings::default());
        let generation = controls.devices_generation();
        controls.set(SoundSettings {
            input_gain_db: 6.0,
            gate: true,
            ..SoundSettings::default()
        });
        assert_eq!(controls.mic_params().input_gain_db, 6.0);
        assert!(controls.mic_params().gate);
        assert_eq!(controls.devices_generation(), generation);
        controls.set(SoundSettings {
            input_device: Some(DeviceChoice {
                id: "a".into(),
                name: "A".into(),
            }),
            ..SoundSettings::default()
        });
        assert_eq!(controls.devices_generation(), generation + 1);
    }

    #[test]
    fn loads_lazily_and_saves_only_changes() {
        let dir = std::env::temp_dir().join(format!("brumm-audio-controls-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(crate::settings::FILE_NAME);
        SoundSettings {
            auto_gain: false,
            ..SoundSettings::default()
        }
        .save(&path)
        .unwrap();
        let controls = Controls::new(&path);
        assert!(
            controls.mic_params().auto_gain,
            "nothing read before first use"
        );
        assert!(!controls.settings().auto_gain);
        assert!(!controls.mic_params().auto_gain);

        std::fs::remove_file(&path).unwrap();
        controls.save().unwrap();
        assert!(!path.exists(), "unchanged settings are not written");
        controls.set(SoundSettings::default());
        controls.save().unwrap();
        assert_eq!(SoundSettings::load(&path), SoundSettings::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
