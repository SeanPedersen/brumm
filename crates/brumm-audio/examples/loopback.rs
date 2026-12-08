//! Hear yourself through the call audio path: microphone → chain (high-pass, noise
//! suppression, gate, automatic gain, limiter) → Opus → jitter buffer → speaker, without a
//! network. Plays the ringback tone first. Use a headset (there is no echo cancellation).
//!
//! `cargo run -p brumm-audio --example loopback -- [seconds] [--dump DIR] [--mute]
//!  [--no-ns] [--no-agc] [--gate DB] [--gain DB] [--raw]`
//!
//! `--dump DIR` writes `raw.wav` (the microphone as delivered: device rate and channels),
//! `processed.wav` (mono 48 kHz after the chain, what Opus gets) and `decoded.wav` (what the
//! other side hears), then prints levels, clipping, DC offset, the noise floor, the energy
//! above 4 kHz and how often playout waited or concealed. `--mute` keeps the speaker silent
//! (no tone, no feedback through speakers). `--raw` turns every optional stage off (the
//! high-pass and limiter always run), to compare.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use brumm_audio::{Controls, MicTaps, SoundSettings, Taps, Tone, play_tone, start_call};
use brumm_core::call::{
    audio::{AudioLink, CAPTURE_QUEUE_FRAMES},
    frame::MediaFrame,
    jitter::{JitterBuffer, Step},
};

const DEFAULT_SECONDS: u64 = 5;
const TONE_SECONDS: u64 = 2;
const CODEC_RATE: u32 = brumm_audio::SAMPLE_RATE;
/// A sample this close to full scale counts as clipped.
const CLIP_LEVEL: f32 = 0.999;
/// Generous room for the raw dump: up to 8 channels at 192 kHz.
const RAW_SAMPLES_PER_SECOND: usize = 192_000 * 8;

struct Options {
    seconds: u64,
    dump: Option<PathBuf>,
    mute: bool,
    settings: SoundSettings,
}

fn parse_options() -> Options {
    let mut options = Options {
        seconds: DEFAULT_SECONDS,
        dump: None,
        mute: false,
        settings: SoundSettings::default(),
    };
    let mut args = std::env::args().skip(1);
    let number = |value: Option<String>| value.and_then(|value| value.parse::<f32>().ok());
    while let Some(arg) = args.next() {
        let settings = &mut options.settings;
        match arg.as_str() {
            "--dump" => options.dump = args.next().map(PathBuf::from),
            "--mute" => options.mute = true,
            "--no-ns" => settings.noise_suppression = false,
            "--no-agc" => settings.auto_gain = false,
            "--gate" => {
                settings.gate = true;
                settings.gate_threshold_db =
                    number(args.next()).unwrap_or(settings.gate_threshold_db);
            }
            "--gain" => settings.input_gain_db = number(args.next()).unwrap_or(0.0),
            "--raw" => {
                settings.noise_suppression = false;
                settings.auto_gain = false;
                settings.gate = false;
            }
            other => options.seconds = other.parse().unwrap_or(DEFAULT_SECONDS),
        }
    }
    options
}

type Recording = Arc<Mutex<Vec<f32>>>;

/// A tap that appends into a buffer reserved up front, so the callback does not allocate.
fn recorder(capacity: usize) -> (Recording, brumm_audio::Tap) {
    let recording: Recording = Arc::new(Mutex::new(Vec::with_capacity(capacity)));
    let sink = recording.clone();
    let tap = Box::new(move |samples: &[f32]| {
        if let Ok(mut buffer) = sink.try_lock() {
            let room = buffer.capacity() - buffer.len();
            buffer.extend_from_slice(&samples[..samples.len().min(room)]);
        }
    });
    (recording, tap)
}

#[derive(Default, Debug)]
struct PlayoutCounts {
    frames: u32,
    concealed: u32,
    waits: u32,
    silence: u32,
}

fn main() -> anyhow::Result<()> {
    let options = parse_options();
    let controls = Controls::in_memory(options.settings.clone());

    if !options.mute {
        let tone = play_tone(Tone::Ringback, &controls)?;
        std::thread::sleep(Duration::from_secs(TONE_SECONDS));
        drop(tone);
    }

    let (capture, mut captured) = tokio::sync::mpsc::channel(CAPTURE_QUEUE_FRAMES);
    let playout = Arc::new(Mutex::new(JitterBuffer::new()));
    let link = AudioLink {
        capture,
        playout: playout.clone(),
    };
    let seconds = options.seconds as usize;
    let codec_capacity = (seconds + 1) * CODEC_RATE as usize;
    let (raw, raw_tap) = recorder(seconds * RAW_SAMPLES_PER_SECOND);
    let (processed, processed_tap) = recorder(codec_capacity);
    let (decoded, decoded_tap) = recorder(codec_capacity);
    let counts = Arc::new(Mutex::new(PlayoutCounts::default()));
    let counter = counts.clone();
    let taps = Taps {
        mic: MicTaps {
            raw: Some(raw_tap),
            processed: Some(processed_tap),
        },
        decoded: Some(decoded_tap),
        playout: Some(Box::new(move |step: Step| {
            let Ok(mut counts) = counter.try_lock() else {
                return;
            };
            match step {
                Step::Frame(_) => counts.frames += 1,
                Step::Conceal { .. } => counts.concealed += 1,
                Step::Wait => counts.waits += 1,
                Step::Silence => counts.silence += 1,
            }
        })),
        mute_speaker: options.mute,
    };
    let (audio, formats) = start_call(link, &controls, taps)?;

    let deadline = std::time::Instant::now() + Duration::from_secs(options.seconds);
    let mut seq = 0;
    let mut bytes = 0;
    while std::time::Instant::now() < deadline {
        match captured.try_recv() {
            Ok(frame) => {
                bytes += frame.as_bytes().len();
                let payload = frame.as_bytes().to_vec();
                playout
                    .lock()
                    .unwrap()
                    .push(MediaFrame::Audio { seq, payload });
                seq += 1;
            }
            Err(_) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    drop(audio);
    println!(
        "{seq} frames, {} bytes/frame on average",
        bytes / seq.max(1) as usize
    );
    let meter = controls.meter();
    println!(
        "settings: {:?}\nmeter: floor {:.1} dBFS{}",
        options.settings,
        meter.floor_db,
        if meter.high_floor {
            " (too loud: lower the system microphone gain/boost)"
        } else {
            ""
        }
    );

    let Some(dir) = options.dump else {
        return Ok(());
    };
    std::fs::create_dir_all(&dir)?;
    let raw = raw.lock().unwrap();
    let channels = formats.input.config.channels;
    let input_rate = formats.input.config.sample_rate;
    write_wav(&dir.join("raw.wav"), &raw, channels, input_rate)?;
    write_wav(
        &dir.join("processed.wav"),
        &processed.lock().unwrap(),
        1,
        CODEC_RATE,
    )?;
    write_wav(
        &dir.join("decoded.wav"),
        &decoded.lock().unwrap(),
        1,
        CODEC_RATE,
    )?;

    for (name, info) in [("microphone", &formats.input), ("speaker", &formats.output)] {
        println!(
            "{name:10}: {} · {} ch, {} Hz, {:?}, buffer {:?}",
            info.device,
            info.config.channels,
            info.config.sample_rate,
            info.format,
            info.config.buffer_size
        );
    }
    for channel in 0..usize::from(channels) {
        let samples: Vec<f32> = raw
            .iter()
            .skip(channel)
            .step_by(usize::from(channels))
            .copied()
            .collect();
        report(&format!("raw ch{channel}"), &samples, input_rate);
    }
    report("processed", &processed.lock().unwrap(), CODEC_RATE);
    report("decoded", &decoded.lock().unwrap(), CODEC_RATE);
    println!("playout: {:?}", counts.lock().unwrap());
    println!("wrote {}", dir.display());
    Ok(())
}

fn write_wav(path: &Path, samples: &[f32], channels: u16, rate: u32) -> anyhow::Result<()> {
    let spec = hound::WavSpec {
        channels,
        sample_rate: rate,
        bits_per_sample: 32,
        sample_format: hound::SampleFormat::Float,
    };
    let mut writer = hound::WavWriter::create(path, spec)?;
    for sample in samples {
        writer.write_sample(*sample)?;
    }
    writer.finalize()?;
    Ok(())
}

fn dbfs(level: f64) -> f64 {
    20.0 * level.max(1e-10).log10()
}

/// Peak, RMS, clipping, DC, the quietest 10 % of 20 ms windows (noise floor) and the loudest
/// (speech level), and the share of energy above 4 kHz.
fn report(name: &str, samples: &[f32], rate: u32) {
    if samples.is_empty() {
        println!("{name}: no samples");
        return;
    }
    let count = samples.len() as f64;
    let peak = samples.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    let clipped = samples.iter().filter(|s| s.abs() >= CLIP_LEVEL).count();
    let dc = samples.iter().map(|s| f64::from(*s)).sum::<f64>() / count;
    let rms = (samples.iter().map(|s| f64::from(*s).powi(2)).sum::<f64>() / count).sqrt();
    let window = (rate as usize / 50).max(1);
    let mut windows: Vec<f64> = samples
        .chunks_exact(window)
        .map(|chunk| {
            (chunk
                .iter()
                .map(|s| f64::from(*s - dc as f32).powi(2))
                .sum::<f64>()
                / window as f64)
                .sqrt()
        })
        .collect();
    windows.sort_by(f64::total_cmp);
    let decile = (windows.len() / 10).max(1);
    let floor = windows.iter().take(decile).sum::<f64>() / decile as f64;
    let loud = windows.iter().rev().take(decile).sum::<f64>() / decile as f64;
    println!(
        "{name:12} peak {:6.1} dBFS  rms {:6.1}  clipped {clipped:6}  dc {dc:+.4}  \
         floor {:6.1}  loud {:6.1}  >4kHz {:5.1}%",
        dbfs(f64::from(peak)),
        dbfs(rms),
        dbfs(floor),
        dbfs(loud),
        high_band_share(samples, rate) * 100.0,
    );
}

/// Share of the signal's energy above 4 kHz, from a first-order split (cheap, rough).
fn high_band_share(samples: &[f32], rate: u32) -> f64 {
    let cutoff = 4_000.0;
    let alpha = (-std::f64::consts::TAU * cutoff / f64::from(rate)).exp();
    let mut low = 0.0f64;
    let (mut total, mut high) = (0.0f64, 0.0f64);
    for sample in samples {
        let x = f64::from(*sample);
        low = (1.0 - alpha) * x + alpha * low;
        total += x * x;
        high += (x - low).powi(2);
    }
    if total == 0.0 { 0.0 } else { high / total }
}
