//! cpal: finds the chosen (or default) microphone and speaker, opens them at a format the
//! codec can use (48 kHz when the device offers it, otherwise its default rate through the
//! resampler, as `f32` or `i16`), and builds the two paths every user of audio shares:
//!
//! - [`open_microphone`]: device → downmix → resample → 20 ms frames → [`MicChain`] → sink
//!   (the encoder in a call, nothing for the meter, encoder + decoder for the mic test).
//! - [`open_speaker`]: a 48 kHz frame source → [`PlaybackChain`] → resample → device.
//!
//! The callbacks are real-time safe: buffers are reserved before the stream starts, settings
//! come from atomics ([`Controls`]), and nothing waits on a lock.

use std::{collections::VecDeque, str::FromStr as _};

use anyhow::{Context, Result, bail};
use cpal::{
    Device, DeviceId, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    SupportedStreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

use crate::{
    FRAME_SAMPLES, SAMPLE_RATE,
    chain::{MicChain, PlaybackChain},
    codec::Framer,
    controls::Controls,
    mix::{Resampler, downmix},
    settings::DeviceChoice,
};

/// Samples per channel reserved for a device block; a bigger block grows the buffers once.
const BLOCK_CAPACITY: usize = 8_192;

/// Observes samples at a point of the path (diagnostics: the loopback example's WAV dumps).
/// It runs inside an audio callback, so it must not block.
pub type Tap = Box<dyn FnMut(&[f32]) + Send>;

/// A device as the settings screen lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

impl From<AudioDevice> for DeviceChoice {
    fn from(device: AudioDevice) -> Self {
        Self {
            id: device.id,
            name: device.name,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceList {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
}

/// Every microphone and speaker the host reports. Slow on some systems (ALSA probes each
/// device): call it off the UI thread.
pub fn list_devices() -> DeviceList {
    let host = cpal::default_host();
    let describe = |device: Device| {
        Some(AudioDevice {
            id: device.id().ok()?.to_string(),
            name: device.to_string(),
        })
    };
    DeviceList {
        inputs: host
            .input_devices()
            .map(|devices| devices.filter_map(describe).collect())
            .unwrap_or_default(),
        outputs: host
            .output_devices()
            .map(|devices| devices.filter_map(describe).collect())
            .unwrap_or_default(),
    }
}

/// The format a stream was opened with, for logs and diagnostics.
#[derive(Debug, Clone)]
pub struct StreamInfo {
    pub device: String,
    pub config: StreamConfig,
    pub format: SampleFormat,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Direction {
    Input,
    Output,
}

/// The chosen device, or the default one when none is chosen or it is gone (unplugged).
pub(crate) fn find_device(choice: Option<&DeviceChoice>, direction: Direction) -> Result<Device> {
    let host = cpal::default_host();
    if let Some(choice) = choice {
        let found = DeviceId::from_str(&choice.id)
            .ok()
            .and_then(|id| host.device_by_id(&id));
        match found {
            Some(device) => return Ok(device),
            None => tracing::warn!(
                device = choice.name,
                "chosen audio device missing, using the default"
            ),
        }
    }
    match direction {
        Direction::Input => host.default_input_device().context("no microphone found"),
        Direction::Output => host.default_output_device().context("no speaker found"),
    }
}

/// 48 kHz in a sample format we handle, fewest channels first; else the device default.
fn pick_config(device: &Device, direction: Direction) -> Result<SupportedStreamConfig> {
    let ranges: Vec<_> = match direction {
        Direction::Input => device.supported_input_configs()?.collect(),
        Direction::Output => device.supported_output_configs()?.collect(),
    };
    let preferred = ranges
        .into_iter()
        .filter(|range| matches!(range.sample_format(), SampleFormat::F32 | SampleFormat::I16))
        .filter_map(|range| range.try_with_sample_rate(SAMPLE_RATE))
        .min_by_key(|config| {
            (
                config.sample_format() != SampleFormat::F32,
                config.channels(),
            )
        });
    if let Some(config) = preferred {
        return Ok(config);
    }
    Ok(match direction {
        Direction::Input => device.default_input_config()?,
        Direction::Output => device.default_output_config()?,
    })
}

/// Optional observers of the microphone path.
#[derive(Default)]
pub struct MicTaps {
    /// As the device delivers it: interleaved, at the device's rate.
    pub raw: Option<Tap>,
    /// After the chain: exactly what the encoder gets.
    pub processed: Option<Tap>,
}

/// Opens the chosen microphone; `sink` gets each processed 20 ms frame. The stream is started.
pub(crate) fn open_microphone(
    controls: &Controls,
    mut taps: MicTaps,
    mut sink: impl FnMut(&[f32]) + Send + 'static,
) -> Result<(Stream, StreamInfo)> {
    let (choice, _) = controls.devices();
    let device = find_device(choice.as_ref(), Direction::Input)?;
    let config = pick_config(&device, Direction::Input)?;
    let mut to_codec = Resampler::new(config.sample_rate(), SAMPLE_RATE);
    let mut resampled = Vec::with_capacity(BLOCK_CAPACITY);
    let mut framer = Framer::new();
    let mut chain = MicChain::new();
    let controls = controls.clone();
    let stream = build_input(&device, &config, taps.raw.take(), move |mono| {
        resampled.clear();
        to_codec.process(mono, &mut resampled);
        framer.push(&resampled, |frame| {
            let report = chain.process(frame, &controls.mic_params());
            controls.publish(&report);
            if let Some(tap) = taps.processed.as_mut() {
                tap(frame);
            }
            sink(frame);
        });
    })?;
    stream.play().context("start the microphone")?;
    Ok((stream, info(&device, &config)))
}

/// Opens the chosen speaker; `source` fills one 48 kHz frame at a time. The stream is started.
pub(crate) fn open_speaker(
    controls: &Controls,
    mute: bool,
    mut source: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<(Stream, StreamInfo)> {
    let (_, choice) = controls.devices();
    let device = find_device(choice.as_ref(), Direction::Output)?;
    let config = pick_config(&device, Direction::Output)?;
    let mut to_device = Resampler::new(SAMPLE_RATE, config.sample_rate());
    let mut playback = PlaybackChain::new();
    let mut frame = [0.0f32; FRAME_SAMPLES];
    let mut converted = Vec::with_capacity(BLOCK_CAPACITY);
    let mut ready: VecDeque<f32> = VecDeque::with_capacity(BLOCK_CAPACITY + FRAME_SAMPLES * 2);
    let controls = controls.clone();
    let stream = build_output(&device, &config, move |out| {
        while ready.len() < out.len() {
            source(&mut frame);
            playback.process(&mut frame, controls.output_volume());
            converted.clear();
            to_device.process(&frame, &mut converted);
            ready.extend(&converted);
        }
        for sample in out.iter_mut() {
            let next = ready.pop_front().unwrap_or(0.0);
            *sample = if mute { 0.0 } else { next };
        }
    })?;
    stream.play().context("start the speaker")?;
    Ok((stream, info(&device, &config)))
}

/// Plays a mono generator on the chosen speaker (ring tones), unprocessed. `make` gets the
/// device's sample rate.
pub(crate) fn open_plain_output<G: FnMut() -> f32 + Send + 'static>(
    controls: &Controls,
    make: impl FnOnce(u32) -> G,
) -> Result<Stream> {
    let (_, choice) = controls.devices();
    let device = find_device(choice.as_ref(), Direction::Output)?;
    let config = pick_config(&device, Direction::Output)?;
    let mut next_sample = make(config.sample_rate());
    let stream = build_output(&device, &config, move |out| {
        out.fill_with(&mut next_sample);
    })?;
    stream.play().context("start the speaker")?;
    Ok(stream)
}

fn info(device: &Device, config: &SupportedStreamConfig) -> StreamInfo {
    StreamInfo {
        device: device.to_string(),
        config: config.config(),
        format: config.sample_format(),
    }
}

fn build_input(
    device: &Device,
    config: &SupportedStreamConfig,
    raw: Option<Tap>,
    on_mono: impl FnMut(&[f32]) + Send + 'static,
) -> Result<Stream> {
    match config.sample_format() {
        SampleFormat::F32 => build_input_as::<f32>(device, config, raw, on_mono),
        SampleFormat::I16 => build_input_as::<i16>(device, config, raw, on_mono),
        other => bail!("the microphone delivers {other:?} samples, which brumm does not read"),
    }
}

fn build_input_as<T>(
    device: &Device,
    config: &SupportedStreamConfig,
    mut raw: Option<Tap>,
    mut on_mono: impl FnMut(&[f32]) + Send + 'static,
) -> Result<Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels());
    let mut interleaved = Vec::with_capacity(BLOCK_CAPACITY * channels);
    let mut mono = Vec::with_capacity(BLOCK_CAPACITY);
    let stream = device.build_input_stream::<T, _, _>(
        config.config(),
        move |data: &[T], _| {
            interleaved.clear();
            interleaved.extend(data.iter().map(|sample| sample.to_sample::<f32>()));
            if let Some(tap) = raw.as_mut() {
                tap(&interleaved);
            }
            mono.clear();
            downmix(&interleaved, channels, &mut mono);
            on_mono(&mono);
        },
        |err| tracing::warn!(?err, "microphone error"),
        None,
    )?;
    Ok(stream)
}

fn build_output(
    device: &Device,
    config: &SupportedStreamConfig,
    fill_mono: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<Stream> {
    match config.sample_format() {
        SampleFormat::F32 => build_output_as::<f32>(device, config, fill_mono),
        SampleFormat::I16 => build_output_as::<i16>(device, config, fill_mono),
        other => bail!("the speaker wants {other:?} samples, which brumm does not write"),
    }
}

fn build_output_as<T>(
    device: &Device,
    config: &SupportedStreamConfig,
    mut fill_mono: impl FnMut(&mut [f32]) + Send + 'static,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels());
    let mut mono = Vec::with_capacity(BLOCK_CAPACITY);
    let stream = device.build_output_stream::<T, _, _>(
        config.config(),
        move |data: &mut [T], _| {
            mono.resize(data.len() / channels, 0.0);
            fill_mono(&mut mono);
            for (frame, sample) in data.chunks_exact_mut(channels).zip(&mono) {
                frame.fill(T::from_sample(*sample));
            }
        },
        |err| tracing::warn!(?err, "speaker error"),
        None,
    )?;
    Ok(stream)
}
