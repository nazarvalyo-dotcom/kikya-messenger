//! Short synthesized sounds played through the default output device via CPAL:
//! a quick "bloop" when sending and a softer two-tone pop when receiving.

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    FromSample, SampleFormat, SizedSample, StreamConfig,
};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub enum Kind {
    Send,
    Receive,
}

/// Builds the mono sample buffer for a sound at the device's sample rate.
fn samples(kind: Kind, rate: u32) -> Vec<f32> {
    let mut out: Vec<f32> = Vec::new();
    let push_tone = |out: &mut Vec<f32>, start: f32, end: f32, secs: f32, gain: f32| {
        let n = (rate as f32 * secs) as usize;
        let mut phase = 0.0f32;
        for i in 0..n {
            let t = i as f32 / n.max(1) as f32;
            let freq = start + (end - start) * t;
            phase += 2.0 * std::f32::consts::PI * freq / rate as f32;
            let envelope = (t * 18.0).min(1.0) * (1.0 - t).powf(1.6);
            out.push(phase.sin() * envelope * gain);
        }
    };
    match kind {
        Kind::Send => {
            // Rising bubble "bloop".
            push_tone(&mut out, 520.0, 1040.0, 0.12, 0.22);
            out.extend(std::iter::repeat_n(0.0, (rate as f32 * 0.015) as usize));
            push_tone(&mut out, 980.0, 1240.0, 0.05, 0.10);
        }
        Kind::Receive => {
            // Two soft descending pops.
            push_tone(&mut out, 760.0, 440.0, 0.14, 0.20);
            out.extend(std::iter::repeat_n(0.0, (rate as f32 * 0.05) as usize));
            push_tone(&mut out, 680.0, 390.0, 0.16, 0.18);
        }
    }
    out
}

pub fn play(kind: Kind) {
    std::thread::spawn(move || {
        let _ = play_blocking(kind);
    });
}

type Cb = Arc<Mutex<dyn FnMut(&mut [f32]) + Send>>;

fn play_blocking(kind: Kind) -> Result<(), String> {
    let host = cpal::default_host();
    let Some(device) = host.default_output_device() else { return Ok(()) };
    let default = device.default_output_config().map_err(|e| e.to_string())?;
    let format = default.sample_format();
    let config: StreamConfig = default.config();
    let rate = config.sample_rate.max(8_000);
    let mono = samples(kind, rate);
    let total = mono.len() as f32 / rate as f32;
    let state = Arc::new(Mutex::new((mono, 0usize)));
    let cb: Cb = Arc::new(Mutex::new(move |dst: &mut [f32]| {
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        for slot in dst.iter_mut() {
            *slot = g.0.get(g.1).copied().unwrap_or(0.0);
            g.1 += 1;
        }
    }));
    let stream = match format {
        SampleFormat::F32 => build_output::<f32>(&device, config, cb.clone()),
        SampleFormat::F64 => build_output::<f64>(&device, config, cb.clone()),
        SampleFormat::I16 => build_output::<i16>(&device, config, cb.clone()),
        SampleFormat::U16 => build_output::<u16>(&device, config, cb.clone()),
        SampleFormat::I8 => build_output::<i8>(&device, config, cb.clone()),
        SampleFormat::U8 => build_output::<u8>(&device, config, cb.clone()),
        SampleFormat::I32 => build_output::<i32>(&device, config, cb.clone()),
        SampleFormat::U32 => build_output::<u32>(&device, config, cb.clone()),
        SampleFormat::I64 => build_output::<i64>(&device, config, cb.clone()),
        SampleFormat::U64 => build_output::<u64>(&device, config, cb.clone()),
        SampleFormat::I24 => build_output::<cpal::I24>(&device, config, cb.clone()),
        SampleFormat::U24 => build_output::<cpal::U24>(&device, config, cb.clone()),
        other => return Err(format!("Unsupported speaker format: {other}")),
    }?;
    stream.play().map_err(|e| e.to_string())?;
    std::thread::sleep(Duration::from_secs_f32(total + 0.15));
    drop(stream);
    Ok(())
}

fn build_output<T>(device: &cpal::Device, config: StreamConfig, cb: Cb) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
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
                if let Ok(mut f) = cb.lock() {
                    f(&mut mono);
                } else {
                    mono.fill(0.0);
                }
                for (frame, sample) in data.chunks_mut(channels).zip(mono.iter()) {
                    let value: T = T::from_sample(*sample);
                    for slot in frame.iter_mut() {
                        *slot = value;
                    }
                }
            },
            |e| eprintln!("sound error: {e}"),
            None,
        )
        .map_err(|e| e.to_string())
}
