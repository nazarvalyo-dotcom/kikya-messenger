//! Real microphone capture and speaker playback through CPAL, Opus coded with rusty-opus.
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, I24, Sample, SampleFormat, SizedSample, Stream, StreamConfig, U24,
};
use rusty_opus::{Application, OpusDecoder, OpusEncoder};
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender},
        Arc,
    },
};

const RATE: u32 = 48_000;
const FRAME: usize = 960; // 20 ms at 48 kHz

fn device_name(device: &cpal::Device) -> Option<String> {
    let info = device.description().ok()?;
    let name = info.name().trim().to_owned();
    (!name.is_empty()).then_some(name)
}

pub fn list_inputs() -> Vec<String> {
    names(cpal::default_host().input_devices())
}

pub fn list_outputs() -> Vec<String> {
    names(cpal::default_host().output_devices())
}

fn names<I>(devices: Result<I, cpal::Error>) -> Vec<String>
where
    I: Iterator<Item = cpal::Device>,
{
    let mut out: Vec<String> = devices
        .into_iter()
        .flatten()
        .filter_map(|d| device_name(&d))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn find_device<I>(devices: Result<I, cpal::Error>, name: &str) -> Option<cpal::Device>
where
    I: Iterator<Item = cpal::Device>,
{
    devices
        .ok()?
        .into_iter()
        .find(|d| device_name(d).as_deref() == Some(name))
}

fn pick_input(name: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    if let Some(d) = name.and_then(|n| find_device(host.input_devices(), n)) {
        return Ok(d);
    }
    host.default_input_device()
        .ok_or_else(|| "No microphone found".into())
}

fn pick_output(name: Option<&str>) -> Result<cpal::Device, String> {
    let host = cpal::default_host();
    if let Some(d) = name.and_then(|n| find_device(host.output_devices(), n)) {
        return Ok(d);
    }
    host.default_output_device()
        .ok_or_else(|| "No speaker found".into())
}

/// Candidate input formats, most reliable first: the device's native default format, then any
/// 48 kHz-capable formats, then everything else the device reports. Every candidate is tried
/// until one really opens, which matters on Windows where shared-mode capture only accepts
/// native formats.
fn input_candidates(device: &cpal::Device) -> Vec<(StreamConfig, SampleFormat)> {
    let mut out: Vec<(StreamConfig, SampleFormat)> = Vec::new();
    let mut push = |cfg: StreamConfig, fmt: SampleFormat| {
        let duplicate = out.iter().any(|(c, f)| {
            c.channels == cfg.channels && c.sample_rate == cfg.sample_rate && *f == fmt
        });
        if !duplicate && cfg.channels >= 1 && cfg.sample_rate > 0 {
            out.push((cfg, fmt));
        }
    };

    if let Ok(default) = device.default_input_config() {
        let fmt = default.sample_format();
        push(default.config(), fmt);
    }
    if let Ok(ranges) = device.supported_input_configs() {
        let ranges: Vec<_> = ranges.filter(|c| c.channels() >= 1).collect();
        for r in &ranges {
            if r.min_sample_rate() <= RATE && r.max_sample_rate() >= RATE {
                let chosen = r.with_sample_rate(RATE);
                push(chosen.config(), chosen.sample_format());
            }
        }
        for r in &ranges {
            let chosen = if r.min_sample_rate() <= RATE && r.max_sample_rate() >= RATE {
                r.with_sample_rate(RATE)
            } else {
                r.with_max_sample_rate()
            };
            push(chosen.config(), chosen.sample_format());
        }
    }
    out
}

/// Captures the chosen microphone and emits 20 ms Opus packets.
pub fn capture(name: Option<String>, tx: SyncSender<Vec<u8>>, stop: Arc<AtomicBool>) -> Result<Stream, String> {
    let device = pick_input(name.as_deref())?;
    let candidates = input_candidates(&device);
    if candidates.is_empty() {
        return Err("Microphone reports no supported input format".into());
    }
    let mut last_err = String::new();
    for (config, format) in candidates {
        match open_input(&device, config, format, &tx, &stop) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = e,
        }
    }
    Err(if last_err.is_empty() { "Microphone could not be opened".into() } else { last_err })
}

fn open_input(
    device: &cpal::Device,
    config: StreamConfig,
    format: SampleFormat,
    tx: &SyncSender<Vec<u8>>,
    stop: &Arc<AtomicBool>,
) -> Result<Stream, String> {
    let hw_rate = config.sample_rate.max(1) as f64;
    let step = hw_rate / RATE as f64;
    let tx = tx.clone();
    let stop = stop.clone();
    let mut encoder = OpusEncoder::new(RATE as i32, 1, Application::Voip)
        .map_err(|e| format!("Opus encoder: {e}"))?;
    encoder.bitrate_bps = 24_000;
    encoder.complexity = 3;

    let mut pending: Vec<f32> = Vec::with_capacity(4096);
    let mut source: Vec<f32> = Vec::with_capacity(4096);
    let mut pos: f64 = 0.0;
    let mut packet = [0u8; 400];
    let cb = move |mono: &[f32]| {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        if (step - 1.0).abs() < 1e-9 || mono.is_empty() {
            pending.extend_from_slice(mono);
        } else {
            // Streaming linear-interpolation resampler from the device rate to 48 kHz.
            source.extend_from_slice(mono);
            while (pos as usize) + 1 < source.len() {
                let i = pos as usize;
                let frac = (pos - i as f64) as f32;
                pending.push(source[i] * (1.0 - frac) + source[i + 1] * frac);
                pos += step;
            }
            let drop_n = (pos as usize).min(source.len().saturating_sub(1));
            if drop_n > 0 {
                source.drain(..drop_n);
                pos -= drop_n as f64;
            }
            if pending.len() > RATE as usize {
                // Never let an unexpectedly stalled consumer grow the buffer without bound.
                let excess = pending.len() - RATE as usize;
                pending.drain(..excess);
            }
        }
        while pending.len() >= FRAME {
            if let Ok(len) = encoder.encode(&pending[..FRAME], FRAME, &mut packet) {
                let _ = tx.try_send(packet[..len].to_vec());
            }
            pending.drain(..FRAME);
        }
    };

    let stream = match format {
        SampleFormat::F32 => build_input::<f32, _>(device, config, cb),
        SampleFormat::F64 => build_input::<f64, _>(device, config, cb),
        SampleFormat::I16 => build_input::<i16, _>(device, config, cb),
        SampleFormat::U16 => build_input::<u16, _>(device, config, cb),
        SampleFormat::I8 => build_input::<i8, _>(device, config, cb),
        SampleFormat::U8 => build_input::<u8, _>(device, config, cb),
        SampleFormat::I32 => build_input::<i32, _>(device, config, cb),
        SampleFormat::U32 => build_input::<u32, _>(device, config, cb),
        SampleFormat::I64 => build_input::<i64, _>(device, config, cb),
        SampleFormat::U64 => build_input::<u64, _>(device, config, cb),
        SampleFormat::I24 => build_input::<I24, _>(device, config, cb),
        SampleFormat::U24 => build_input::<U24, _>(device, config, cb),
        other => Err(format!("Unsupported microphone sample format: {other}")),
    }?;
    stream.play().map_err(|e| format!("Microphone start failed: {e}"))?;
    Ok(stream)
}

fn build_input<T, F>(device: &cpal::Device, config: StreamConfig, mut cb: F) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
    f32: FromSample<T>,
    F: FnMut(&[f32]) + Send + 'static,
{
    let channels = config.channels.max(1) as usize;
    device
        .build_input_stream::<T, _, _>(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut mono = Vec::with_capacity(data.len() / channels + 1);
                for frame in data.chunks(channels) {
                    let sum: f32 = frame.iter().map(|s| f32::from_sample(*s)).sum();
                    mono.push(sum / channels as f32);
                }
                cb(&mono);
            },
            |e| eprintln!("microphone error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}

/// Decodes incoming 20 ms Opus packets and plays them on the chosen speaker.
pub fn playback(name: Option<String>, rx: Receiver<Vec<u8>>, stop: Arc<AtomicBool>) -> Result<Stream, String> {
    let device = pick_output(name.as_deref())?;
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let config = default.config();
    let format = default.sample_format();

    let mut decoder = OpusDecoder::new(RATE as i32, 1).map_err(|e| format!("Opus decoder: {e}"))?;
    let mut queue: VecDeque<f32> = VecDeque::with_capacity(4800);
    let mut decoded = vec![0.0f32; FRAME];
    let out = move |dst: &mut [f32]| {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        while let Ok(pkt) = rx.try_recv() {
            if let Ok(len) = decoder.decode(&pkt, FRAME, &mut decoded) {
                queue.extend(decoded[..len.min(FRAME)].iter().copied());
                if queue.len() > 4800 {
                    // 100 ms max jitter buffer
                    let excess = queue.len() - 4800;
                    queue.drain(..excess);
                }
            }
        }
        for sample in dst.iter_mut() {
            *sample = queue.pop_front().unwrap_or(0.0);
        }
    };

    let stream = match format {
        SampleFormat::F32 => build_output::<f32, _>(&device, config, out),
        SampleFormat::F64 => build_output::<f64, _>(&device, config, out),
        SampleFormat::I16 => build_output::<i16, _>(&device, config, out),
        SampleFormat::U16 => build_output::<u16, _>(&device, config, out),
        SampleFormat::I8 => build_output::<i8, _>(&device, config, out),
        SampleFormat::U8 => build_output::<u8, _>(&device, config, out),
        SampleFormat::I32 => build_output::<i32, _>(&device, config, out),
        SampleFormat::U32 => build_output::<u32, _>(&device, config, out),
        SampleFormat::I64 => build_output::<i64, _>(&device, config, out),
        SampleFormat::U64 => build_output::<u64, _>(&device, config, out),
        SampleFormat::I24 => build_output::<I24, _>(&device, config, out),
        SampleFormat::U24 => build_output::<U24, _>(&device, config, out),
        other => return Err(format!("Unsupported speaker sample format: {other}")),
    }?;
    stream.play().map_err(|e| format!("Speaker start failed: {e}"))?;
    Ok(stream)
}

fn build_output<T, F>(device: &cpal::Device, config: StreamConfig, mut cb: F) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
    F: FnMut(&mut [f32]) + Send + 'static,
{
    let channels = config.channels.max(1) as usize;
    let mut mono: Vec<f32> = Vec::new();
    device
        .build_output_stream::<T, _, _>(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                let frames = data.len() / channels;
                mono.clear();
                mono.resize(frames, 0.0);
                cb(&mut mono);
                for (frame, sample) in data.chunks_mut(channels).zip(mono.iter()) {
                    let value: T = T::from_sample(*sample);
                    for slot in frame.iter_mut() {
                        *slot = value;
                    }
                }
            },
            |e| eprintln!("speaker error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}
