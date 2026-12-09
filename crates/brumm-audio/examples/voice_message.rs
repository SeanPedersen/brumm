//! Record a voice message the way the app does, then play it back: microphone → chain → Opus
//! → Ogg Opus file → decoder → time stretch → speaker. Prints the file's size, duration and
//! waveform, and can keep the file (any audio player opens it).
//!
//! `cargo run -p brumm-audio --example voice_message -- [seconds] [--speed X] [--save FILE]`

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use brumm_audio::{
    Controls, SoundSettings,
    voice::{VoicePlayer, VoiceRecorder},
};
use brumm_core::voice;

const DEFAULT_SECONDS: u64 = 4;
const POLL: Duration = Duration::from_millis(20);
const WAVEFORM_GLYPHS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

fn main() -> anyhow::Result<()> {
    let mut seconds = DEFAULT_SECONDS;
    let mut speed = 1.0f32;
    let mut save: Option<PathBuf> = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--speed" => speed = args.next().unwrap_or_default().parse()?,
            "--save" => save = args.next().map(PathBuf::from),
            other => seconds = other.parse()?,
        }
    }
    let controls = Controls::in_memory(SoundSettings::default());

    println!("recording {seconds} s …");
    let mut recorder = VoiceRecorder::start(&controls);
    std::thread::sleep(Duration::from_secs(seconds));
    recorder.finish();
    let recorded = loop {
        if let Some(result) = recorder.poll() {
            break result?;
        }
        std::thread::sleep(POLL);
    };
    let info = voice::probe(&recorded.file).ok_or_else(|| anyhow::anyhow!("unreadable file"))?;
    let glyphs: String = info
        .waveform
        .iter()
        .map(|value| WAVEFORM_GLYPHS[usize::from(*value) * WAVEFORM_GLYPHS.len() / 256])
        .collect();
    println!(
        "{} bytes, {} ms ({:.1} KB/s)\n{glyphs}",
        recorded.file.len(),
        info.duration_ms,
        recorded.file.len() as f64 / info.duration_ms.max(1) as f64
    );
    if let Some(path) = &save {
        std::fs::write(path, &recorded.file)?;
        println!("saved {}", path.display());
    }

    println!("playing at {speed}× …");
    let clip = Arc::new(voice::read_packets(&recorded.file).expect("packets"));
    let mut player = VoicePlayer::start(&controls, clip, 0.0, speed)?;
    let started = Instant::now();
    while !player.is_finished() {
        if let Some(error) = player.error() {
            anyhow::bail!("playback failed: {error}");
        }
        std::thread::sleep(POLL);
    }
    println!("played in {:.2} s", started.elapsed().as_secs_f32());
    Ok(())
}
