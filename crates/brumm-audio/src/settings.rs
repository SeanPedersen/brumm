//! The user's sound settings and their file: a few `key = value` lines in the profile dir
//! (`sound-settings`), read on first use, never at startup. Unknown keys are ignored and bad
//! values fall back to the defaults, so an old or hand-edited file never breaks a call.
//! The defaults are meant to just work: suppression and automatic gain on, gate off.

use std::{io::Write as _, path::Path};

use crate::dsp::gate::DEFAULT_THRESHOLD_DB;

pub const FILE_NAME: &str = "sound-settings";
pub const INPUT_GAIN_RANGE_DB: std::ops::RangeInclusive<f32> = -20.0..=20.0;
pub const GATE_THRESHOLD_RANGE_DB: std::ops::RangeInclusive<f32> = -80.0..=-20.0;
/// Output volume as a factor (1.0 = as decoded).
pub const OUTPUT_VOLUME_RANGE: std::ops::RangeInclusive<f32> = 0.0..=2.0;

/// A device the user picked: the id cpal finds it by, and the name to show if it is missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceChoice {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SoundSettings {
    /// `None`: the system default.
    pub input_device: Option<DeviceChoice>,
    pub output_device: Option<DeviceChoice>,
    pub input_gain_db: f32,
    pub output_volume: f32,
    pub noise_suppression: bool,
    pub auto_gain: bool,
    pub gate: bool,
    pub gate_threshold_db: f32,
}

impl Default for SoundSettings {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            input_gain_db: 0.0,
            output_volume: 1.0,
            noise_suppression: true,
            auto_gain: true,
            gate: false,
            gate_threshold_db: DEFAULT_THRESHOLD_DB,
        }
    }
}

impl SoundSettings {
    pub fn parse(text: &str) -> Self {
        let mut settings = Self::default();
        let (mut input_id, mut input_name, mut output_id, mut output_name) =
            (None, None, None, None);
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = value.trim();
            match key.trim() {
                "input_device_id" => input_id = Some(value.to_owned()),
                "input_device_name" => input_name = Some(value.to_owned()),
                "output_device_id" => output_id = Some(value.to_owned()),
                "output_device_name" => output_name = Some(value.to_owned()),
                "input_gain_db" => {
                    parse_in(value, INPUT_GAIN_RANGE_DB, &mut settings.input_gain_db)
                }
                "output_volume" => {
                    parse_in(value, OUTPUT_VOLUME_RANGE, &mut settings.output_volume)
                }
                "gate_threshold_db" => {
                    parse_in(
                        value,
                        GATE_THRESHOLD_RANGE_DB,
                        &mut settings.gate_threshold_db,
                    );
                }
                "noise_suppression" => parse_bool(value, &mut settings.noise_suppression),
                "auto_gain" => parse_bool(value, &mut settings.auto_gain),
                "gate" => parse_bool(value, &mut settings.gate),
                _ => {}
            }
        }
        settings.input_device = choice(input_id, input_name);
        settings.output_device = choice(output_id, output_name);
        settings
    }

    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for (prefix, device) in [
            ("input", &self.input_device),
            ("output", &self.output_device),
        ] {
            if let Some(device) = device {
                text += &format!("{prefix}_device_id = {}\n", one_line(&device.id));
                text += &format!("{prefix}_device_name = {}\n", one_line(&device.name));
            }
        }
        text += &format!("input_gain_db = {}\n", self.input_gain_db);
        text += &format!("output_volume = {}\n", self.output_volume);
        text += &format!("noise_suppression = {}\n", self.noise_suppression);
        text += &format!("auto_gain = {}\n", self.auto_gain);
        text += &format!("gate = {}\n", self.gate);
        text += &format!("gate_threshold_db = {}\n", self.gate_threshold_db);
        text
    }

    /// The saved settings, or the defaults when there is no (readable) file.
    pub fn load(path: &Path) -> Self {
        std::fs::read_to_string(path)
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    /// Writes atomically: a crash mid-write leaves the old file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let temporary = path.with_extension("tmp");
        let mut file = std::fs::File::create(&temporary)?;
        file.write_all(self.to_text().as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    }
}

fn parse_in(value: &str, range: std::ops::RangeInclusive<f32>, target: &mut f32) {
    if let Ok(parsed) = value.parse::<f32>()
        && parsed.is_finite()
    {
        *target = parsed.clamp(*range.start(), *range.end());
    }
}

fn parse_bool(value: &str, target: &mut bool) {
    if let Ok(parsed) = value.parse() {
        *target = parsed;
    }
}

fn choice(id: Option<String>, name: Option<String>) -> Option<DeviceChoice> {
    let id = id.filter(|id| !id.is_empty())?;
    let name = name.unwrap_or_else(|| id.clone());
    Some(DeviceChoice { id, name })
}

fn one_line(value: &str) -> String {
    value.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let settings = SoundSettings {
            input_device: Some(DeviceChoice {
                id: "alsa:front=CARD=PCH,DEV=0".into(),
                name: "HDA Intel PCH, ALC298 Analog".into(),
            }),
            output_device: None,
            input_gain_db: -3.5,
            output_volume: 0.8,
            noise_suppression: false,
            auto_gain: true,
            gate: true,
            gate_threshold_db: -42.0,
        };
        assert_eq!(SoundSettings::parse(&settings.to_text()), settings);
    }

    #[test]
    fn bad_or_missing_values_fall_back() {
        let parsed = SoundSettings::parse(
            "input_gain_db = loud\noutput_volume = 9\ngate = maybe\nfuture_key = 1\nno equals\n",
        );
        assert_eq!(parsed.input_gain_db, 0.0);
        assert_eq!(parsed.output_volume, *OUTPUT_VOLUME_RANGE.end());
        assert_eq!(parsed.gate, SoundSettings::default().gate);
        assert_eq!(SoundSettings::parse(""), SoundSettings::default());
    }

    #[test]
    fn names_cannot_break_the_format() {
        let settings = SoundSettings {
            output_device: Some(DeviceChoice {
                id: "x".into(),
                name: "two\nlines = trouble".into(),
            }),
            ..SoundSettings::default()
        };
        let parsed = SoundSettings::parse(&settings.to_text());
        assert_eq!(parsed.output_device.unwrap().name, "two lines = trouble");
    }
}
