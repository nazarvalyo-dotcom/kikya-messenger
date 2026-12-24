//! Video notes ("circles"): record camera + microphone into a compact KYKV container and play it back.
//! Pure Rust end to end: VP8 video, Opus audio, no platform codecs.
use crate::call::{audio, video};
use crate::media;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc::sync_channel,
    Arc,
};
use std::time::{Duration, Instant};

pub const NOTE_W: u32 = 320;
pub const NOTE_H: u32 = 320;
pub const NOTE_FPS: u32 = 15;
pub const MAX_NOTE_MS: u32 = 15_000;
const MAGIC: &[u8; 5] = b"KYKV1";

pub struct Chunk {
    pub tag: u8,
    pub t_ms: u32,
    pub data: Vec<u8>,
}

pub struct NoteFile {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub duration_ms: u32,
    pub chunks: Vec<Chunk>,
}

impl NoteFile {
    pub fn encode(&self) -> Vec<u8> {
        let cap = 25 + self.chunks.iter().map(|c| c.data.len() + 9).sum::<usize>();
        let mut out = Vec::with_capacity(cap);
        out.extend_from_slice(MAGIC);
        for v in [self.width, self.height, self.fps, self.duration_ms, self.chunks.len() as u32] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for c in &self.chunks {
            out.push(c.tag);
            out.extend_from_slice(&c.t_ms.to_le_bytes());
            out.extend_from_slice(&(c.data.len() as u32).to_le_bytes());
            out.extend_from_slice(&c.data);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, String> {
        if bytes.len() < 25 || &bytes[..5] != MAGIC {
            return Err("Not a Kikya video note".into());
        }
        let rd = |o: usize| u32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
        let (width, height, fps, duration_ms, count) = (rd(5), rd(9), rd(13), rd(17), rd(21));
        if !(2..=1080).contains(&width) || !(2..=1080).contains(&height)
            || width % 2 != 0 || height % 2 != 0 || !(1..=60).contains(&fps)
            || duration_ms > 120_000 || count > 20_000
        {
            return Err("Corrupt video note header".into());
        }
        let mut off = 25usize;
        let mut chunks = Vec::with_capacity(count as usize);
        for _ in 0..count {
            if off + 9 > bytes.len() {
                return Err("Truncated video note".into());
            }
            let tag = bytes[off];
            let t_ms = rd(off + 1);
            let len = rd(off + 5) as usize;
            off += 9;
            if t_ms > 120_000 || off + len > bytes.len() {
                return Err("Corrupt video note chunk".into());
            }
            chunks.push(Chunk { tag, t_ms, data: bytes[off..off + len].to_vec() });
            off += len;
        }
        Ok(Self { width, height, fps, duration_ms: duration_ms.max(1), chunks })
    }
}

pub struct Recording {
    pub bytes: Vec<u8>,
    pub thumb_jpeg: Vec<u8>,
    pub duration_ms: u32,
    pub width: u32,
    pub height: u32,
}

/// Records up to 15 seconds from the default camera and microphone until `stop` is set.
#[cfg(not(target_os = "android"))]
pub fn record(stop: Arc<AtomicBool>, preview: video::SharedFrame) -> Result<Recording, String> {
    use nokhwa::utils::ApiBackend;
    use vp8_encoder::{Encoder as Vp8Encoder, EncoderConfig, Picture as EncPicture};

    let cameras = nokhwa::query(ApiBackend::Auto).map_err(|e| format!("Camera: {e}"))?;
    let idx = cameras
        .iter()
        .find_map(|c| c.index().as_index().ok())
        .ok_or_else(|| "No camera found for video notes".to_owned())?;
    let mut grabber = video::open(&video::VideoSource::Camera(idx))
        .ok_or_else(|| "Cannot open the camera for video notes".to_owned())?;

    let (audio_tx, audio_rx) = sync_channel::<Vec<u8>>(32);
    let _audio_stream = audio::capture(None, audio_tx, stop.clone()).ok();

    let mut enc = Vp8Encoder::new(
        EncoderConfig::new(NOTE_W, NOTE_H, NOTE_FPS, 420_000)
            .with_keyframe_interval(Some(NOTE_FPS * 2)),
    )
    .map_err(|e| format!("VP8 encoder: {e:?}"))?;

    let mut chunks: Vec<Chunk> = Vec::new();
    let mut thumb: Option<Vec<u8>> = None;
    let start = Instant::now();
    let frame_gap = Duration::from_millis(1000 / NOTE_FPS as u64);
    let mut tick = Instant::now();
    let mut first = true;

    while !stop.load(Ordering::Relaxed) {
        let elapsed = start.elapsed().as_millis() as u32;
        if elapsed >= MAX_NOTE_MS {
            break;
        }
        if let Some(raw) = grabber.grab() {
            let sq = media::square_rgba(&raw, NOTE_W);
            preview.publish(NOTE_W, NOTE_H, sq.as_raw().clone());
            if thumb.is_none() {
                thumb = media::encode_jpeg(&sq, 80).ok();
            }
            if let Some(i420) = media::rgba_to_i420_exact(&sq) {
                let y_size = (NOTE_W * NOTE_H) as usize;
                let uv_size = y_size / 4;
                let pic = EncPicture {
                    width: NOTE_W,
                    height: NOTE_H,
                    y: &i420[..y_size],
                    u: &i420[y_size..y_size + uv_size],
                    v: &i420[y_size + uv_size..y_size + 2 * uv_size],
                    y_stride: NOTE_W as usize,
                    uv_stride: (NOTE_W / 2) as usize,
                };
                if let Ok(Some(encoded)) = enc.encode(&pic, first) {
                    chunks.push(Chunk { tag: 0, t_ms: elapsed, data: encoded.data });
                }
            }
            first = false;
        }
        while let Ok(pkt) = audio_rx.try_recv() {
            chunks.push(Chunk { tag: 1, t_ms: start.elapsed().as_millis() as u32, data: pkt });
        }
        let wait = frame_gap.saturating_sub(tick.elapsed());
        tick = Instant::now();
        let mut slept = Duration::ZERO;
        while slept < wait && !stop.load(Ordering::Relaxed) {
            let s = Duration::from_millis(15).min(wait - slept);
            std::thread::sleep(s);
            slept += s;
        }
    }
    while let Ok(pkt) = audio_rx.try_recv() {
        chunks.push(Chunk { tag: 1, t_ms: start.elapsed().as_millis() as u32, data: pkt });
    }
    drop(_audio_stream);

    if !chunks.iter().any(|c| c.tag == 0) {
        return Err("The camera returned no frames".into());
    }
    let duration_ms = (start.elapsed().as_millis() as u32).clamp(200, MAX_NOTE_MS);
    let note = NoteFile { width: NOTE_W, height: NOTE_H, fps: NOTE_FPS, duration_ms, chunks };
    Ok(Recording {
        bytes: note.encode(),
        thumb_jpeg: thumb.unwrap_or_default(),
        duration_ms,
        width: NOTE_W,
        height: NOTE_H,
    })
}

#[cfg(target_os = "android")]
pub fn record(_stop: Arc<AtomicBool>, _preview: video::SharedFrame) -> Result<Recording, String> {
    Err("Video notes are not available on Android yet".into())
}

/// Plays a note file: publishes decoded frames, plays Opus audio and updates progress (0..=1000).
pub fn play(
    bytes: &[u8],
    stop: Arc<AtomicBool>,
    frame: video::SharedFrame,
    progress: Arc<AtomicU32>,
) -> Result<(), String> {
    let note = NoteFile::decode(bytes)?;
    let (spk_tx, spk_rx) = sync_channel::<Vec<u8>>(64);
    let _audio_stream = audio::playback(None, spk_rx, stop.clone()).ok();
    let mut dec = vp8_decoder::Decoder::new();
    let start = Instant::now();
    let dur = note.duration_ms.max(1) as f32;
    for chunk in &note.chunks {
        let target = Duration::from_millis(chunk.t_ms as u64);
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            let now = start.elapsed();
            if now >= target {
                break;
            }
            std::thread::sleep((target - now).min(Duration::from_millis(20)));
        }
        match chunk.tag {
            0 => {
                if let Ok(Some(pic)) = dec.decode(&chunk.data) {
                    let (w, h, rgba) = video::i420_to_rgba(&pic);
                    frame.publish(w, h, rgba);
                }
            }
            1 => {
                let _ = spk_tx.try_send(chunk.data.clone());
            }
            _ => {}
        }
        progress.store(((chunk.t_ms as f32 / dur) * 1000.0) as u32, Ordering::Relaxed);
    }
    progress.store(1000, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_roundtrip_and_playback() {
        // Build a tiny real VP8 note and play it back into a SharedFrame.
        let base = image::RgbaImage::from_fn(64, 64, |x, y| {
            image::Rgba([(x * 4) as u8, (y * 4) as u8, 128, 255])
        });
        let sq = media::square_rgba(&base, NOTE_W);
        let i420 = media::rgba_to_i420_exact(&sq).unwrap();
        let mut enc = vp8_encoder::Encoder::new(vp8_encoder::EncoderConfig::new(NOTE_W, NOTE_H, NOTE_FPS, 200_000)).unwrap();
        let y_size = (NOTE_W * NOTE_H) as usize;
        let pic = vp8_encoder::Picture {
            width: NOTE_W, height: NOTE_H,
            y: &i420[..y_size], u: &i420[y_size..y_size + y_size / 4],
            v: &i420[y_size + y_size / 4..],
            y_stride: NOTE_W as usize, uv_stride: (NOTE_W / 2) as usize,
        };
        let encoded = enc.encode(&pic, true).unwrap().unwrap();
        let note = NoteFile {
            width: NOTE_W, height: NOTE_H, fps: NOTE_FPS, duration_ms: 100,
            chunks: vec![Chunk { tag: 0, t_ms: 0, data: encoded.data }],
        };
        let bytes = note.encode();
        let parsed = NoteFile::decode(&bytes).unwrap();
        assert_eq!(parsed.chunks.len(), 1);
        let frame = video::SharedFrame::default();
        let progress = Arc::new(AtomicU32::new(0));
        play(&bytes, Arc::new(AtomicBool::new(false)), frame.clone(), progress.clone()).unwrap();
        let mut seen = 0;
        let got = frame.latest(&mut seen).expect("decoded frame");
        assert_eq!((got.0, got.1), (NOTE_W, NOTE_H));
        assert_eq!(got.2.len(), (NOTE_W * NOTE_H * 4) as usize);
        assert_eq!(progress.load(Ordering::Relaxed), 1000);
        assert!(NoteFile::decode(b"nope").is_err());
    }
}
