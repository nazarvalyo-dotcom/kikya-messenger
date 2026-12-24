//! Real camera / screen / window capture, VP8 encoding and decoding.
use image::RgbaImage;
use std::sync::{Arc, Mutex};
use vp8_decoder::Picture as DecPicture;
use vp8_encoder::{Encoder as Vp8Encoder, EncoderConfig, Picture as EncPicture};

pub const FRAME_W: u32 = 640;
pub const FRAME_H: u32 = 360;
pub const FPS: u32 = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideoSource {
    None,
    Camera(u32),
    Screen(u32),
    Window(u32),
}

/// Latest decoded RGBA frame, shared with the Slint UI timer without blocking.
#[derive(Clone, Default)]
pub struct SharedFrame {
    data: Arc<Mutex<(u32, u32, u64, Vec<u8>)>>,
}

impl SharedFrame {
    pub fn publish(&self, width: u32, height: u32, rgba: Vec<u8>) {
        let mut slot = self.data.lock().unwrap_or_else(|e| e.into_inner());
        slot.3 = rgba;
        slot.0 = width;
        slot.1 = height;
        slot.2 = slot.2.wrapping_add(1);
    }

    pub fn latest(&self, seen: &mut u64) -> Option<(u32, u32, Vec<u8>)> {
        let slot = self.data.lock().unwrap_or_else(|e| e.into_inner());
        if slot.2 == 0 || slot.2 == *seen {
            return None;
        }
        *seen = slot.2;
        Some((slot.0, slot.1, slot.3.clone()))
    }
}

/// Enumerates real cameras, displays and windows available on this device.
#[cfg(not(target_os = "android"))]
pub fn list_sources() -> Vec<(String, VideoSource)> {
    use nokhwa::utils::ApiBackend;
    let mut out = vec![("Off".to_owned(), VideoSource::None)];

    match nokhwa::query(ApiBackend::Auto) {
        Ok(cams) => {
            for cam in cams {
                if let Ok(i) = cam.index().as_index() {
                    let name = cam.human_name();
                    out.push((format!("Camera: {}", if name.is_empty() { format!("#{i}") } else { name }), VideoSource::Camera(i)));
                }
            }
        }
        Err(e) => eprintln!("camera query: {e}"),
    }
    if let Ok(monitors) = xcap::Monitor::all() {
        for (i, m) in monitors.iter().enumerate() {
            let name = m.name().unwrap_or_else(|_| format!("Display {}", i + 1));
            if let Ok(id) = m.id() {
                out.push((format!("Screen: {name}"), VideoSource::Screen(id)));
            }
        }
    }
    if let Ok(windows) = xcap::Window::all() {
        for w in windows {
            let title = w.title().unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            if let Ok(id) = w.id() {
                let title: String = title.chars().take(48).collect();
                out.push((format!("Window: {title}"), VideoSource::Window(id)));
            }
        }
    }
    out
}

#[cfg(target_os = "android")]
pub fn list_sources() -> Vec<(String, VideoSource)> {
    vec![("Off".to_owned(), VideoSource::None)]
}

/// An open capture source; cameras stay open between frames instead of reopening per frame.
#[cfg(not(target_os = "android"))]
pub enum Grabber {
    Camera(Box<nokhwa::Camera>),
    Screen(u32),
    Window(u32),
}

#[cfg(not(target_os = "android"))]
pub fn open(source: &VideoSource) -> Option<Grabber> {
    use nokhwa::{
        pixel_format::RgbFormat,
        utils::{CameraIndex, RequestedFormat, RequestedFormatType},
        Camera,
    };
    match source {
        VideoSource::None => None,
        VideoSource::Camera(i) => {
            let format = RequestedFormat::new::<RgbFormat>(
                RequestedFormatType::HighestFrameRate(30),
            );
            Camera::new(CameraIndex::Index(*i), format).ok().map(|c| Grabber::Camera(Box::new(c)))
        }
        VideoSource::Screen(id) => Some(Grabber::Screen(*id)),
        VideoSource::Window(id) => Some(Grabber::Window(*id)),
    }
}

#[cfg(not(target_os = "android"))]
impl Grabber {
    /// Grabs one real RGBA frame from this source (never synthetic).
    pub fn grab(&mut self) -> Option<RgbaImage> {
        match self {
            Grabber::Camera(cam) => {
                let buf = cam.frame().ok()?;
                let res = buf.resolution();
                RgbaImage::from_raw(res.width(), res.height(), rgb_to_rgba(buf.buffer()))
            }
            Grabber::Screen(id) => xcap::Monitor::all().ok()?
                .into_iter().find(|m| m.id().ok() == Some(*id))?.capture_image().ok(),
            Grabber::Window(id) => xcap::Window::all().ok()?
                .into_iter().find(|w| w.id().ok() == Some(*id))?.capture_image().ok(),
        }
    }
}

#[cfg(target_os = "android")]
pub struct Grabber;

#[cfg(target_os = "android")]
pub fn open(_source: &VideoSource) -> Option<Grabber> {
    None
}

#[cfg(target_os = "android")]
impl Grabber {
    pub fn grab(&mut self) -> Option<RgbaImage> {
        None
    }
}

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for px in rgb.chunks_exact(3) {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    out
}

/// Downscales a captured frame for the local preview so the UI thread uploads small buffers.
pub fn preview_rgba(img: &RgbaImage) -> (u32, u32, Vec<u8>) {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 {
        return (0, 0, Vec::new());
    }
    let max_w = 480u32;
    let (pw, ph) = if w > max_w { (max_w, (h * max_w / w).max(1)) } else { (w, h) };
    if (pw, ph) == (w, h) {
        return (w, h, img.as_raw().clone());
    }
    let src = img.as_raw();
    let mut out = Vec::with_capacity((pw * ph * 4) as usize);
    for y in 0..ph {
        let sy = (y * h / ph) as usize;
        for x in 0..pw {
            let sx = (x * w / pw) as usize;
            let p = (sy * w as usize + sx) * 4;
            out.extend_from_slice(&src[p..p + 4]);
        }
    }
    (pw, ph, out)
}

/// Scales any RGBA image into a letterboxed I420 picture of FRAME_W x FRAME_H.
pub fn rgba_to_i420(img: &RgbaImage) -> Vec<u8> {
    let (sw, sh) = img.dimensions();
    let scale = (FRAME_W as f32 / sw as f32).min(FRAME_H as f32 / sh as f32);
    let dw = (sw as f32 * scale).round() as u32;
    let dh = (sh as f32 * scale).round() as u32;
    let ox = (FRAME_W - dw) / 2;
    let oy = (FRAME_H - dh) / 2;
    let src = img.as_raw();
    let y_size = (FRAME_W * FRAME_H) as usize;
    let uv_size = ((FRAME_W / 2) * (FRAME_H / 2)) as usize;
    let mut y = vec![16u8; y_size];
    let mut u = vec![128u8; uv_size];
    let mut v = vec![128u8; uv_size];

    for dy in 0..dh {
        let sy = (dy * sh / dh.max(1)).min(sh - 1);
        for dx in 0..dw {
            let sx = (dx * sw / dw.max(1)).min(sw - 1);
            let p = ((sy * sw + sx) * 4) as usize;
            let (r, g, b) = (src[p] as i32, src[p + 1] as i32, src[p + 2] as i32);
            let yy = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
            y[((oy + dy) * FRAME_W + (ox + dx)) as usize] = yy;
            if dy % 2 == 0 && dx % 2 == 0 {
                let uv = (((oy + dy) / 2) * (FRAME_W / 2) + (ox + dx) / 2) as usize;
                u[uv] = ((-43 * r - 85 * g + 128 * b + 128) >> 8).clamp(0, 255) as u8;
                v[uv] = ((128 * r - 107 * g - 21 * b + 128) >> 8).clamp(0, 255) as u8;
            }
        }
    }
    y.extend_from_slice(&u);
    y.extend_from_slice(&v);
    y
}

pub fn encoder() -> Option<Vp8Encoder> {
    Vp8Encoder::new(
        EncoderConfig::new(FRAME_W, FRAME_H, FPS, 700_000)
            .with_keyframe_interval(Some(FPS * 3)),
    )
    .ok()
}

pub fn encode(i420: &[u8], enc: &mut Vp8Encoder, force_keyframe: bool) -> Option<Vec<u8>> {
    let y_size = (FRAME_W * FRAME_H) as usize;
    let uv_size = ((FRAME_W / 2) * (FRAME_H / 2)) as usize;
    if i420.len() < y_size + 2 * uv_size {
        return None;
    }
    let pic = EncPicture {
        width: FRAME_W,
        height: FRAME_H,
        y: &i420[..y_size],
        u: &i420[y_size..y_size + uv_size],
        v: &i420[y_size + uv_size..y_size + 2 * uv_size],
        y_stride: FRAME_W as usize,
        uv_stride: (FRAME_W / 2) as usize,
    };
    enc.encode(&pic, force_keyframe).ok()?.map(|f| f.data)
}

/// Reassembles VP8 frames from RTP payloads (RFC 7741 descriptor stripped).
pub struct Vp8Assembler {
    timestamp: Option<u32>,
    buf: Vec<u8>,
}

impl Default for Vp8Assembler {
    fn default() -> Self {
        Self { timestamp: None, buf: Vec::new() }
    }
}

/// Returns the byte offset where the VP8 payload starts after the RFC 7741 descriptor.
fn vp8_payload_offset(payload: &[u8]) -> usize {
    if payload.is_empty() {
        return 0;
    }
    let mut offset = 1usize;
    if payload[0] & 0x80 != 0 {
        // X: extended control bits present.
        if offset >= payload.len() {
            return payload.len();
        }
        let ext = payload[offset];
        offset += 1;
        if ext & 0x80 != 0 {
            // I: PictureID, 7 or 15 bits.
            if offset >= payload.len() {
                return payload.len();
            }
            offset += if payload[offset] & 0x80 != 0 { 2 } else { 1 };
        }
        if ext & 0x40 != 0 {
            offset += 1; // L: TL0PICIDX
        }
        if ext & 0x30 != 0 {
            offset += 1; // T or K: TID/Y/KEYIDX
        }
    }
    offset.min(payload.len())
}

impl Vp8Assembler {
    pub fn push(&mut self, timestamp: u32, marker: bool, payload: &[u8]) -> Option<Vec<u8>> {
        let offset = vp8_payload_offset(payload);
        if offset >= payload.len() {
            return None;
        }
        let mut done = None;
        if self.timestamp != Some(timestamp) {
            if !self.buf.is_empty() {
                done = Some(std::mem::take(&mut self.buf));
            }
            self.timestamp = Some(timestamp);
        }
        self.buf.extend_from_slice(&payload[offset..]);
        if marker {
            done = Some(std::mem::take(&mut self.buf));
            self.timestamp = None;
        }
        done
    }
}

/// Converts an I420 decoded picture into RGBA for display in Slint.
pub fn i420_to_rgba(pic: &DecPicture<'_>) -> (u32, u32, Vec<u8>) {
    let (w, h) = (pic.width, pic.height);
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let yy = pic.y[(y as usize) * pic.y_stride + x as usize] as i32 - 16;
            let u = pic.u[((y / 2) as usize) * pic.uv_stride + (x / 2) as usize] as i32 - 128;
            let v = pic.v[((y / 2) as usize) * pic.uv_stride + (x / 2) as usize] as i32 - 128;
            let r = ((yy * 298 + v * 409 + 128) >> 8).clamp(0, 255) as u8;
            let g = ((yy * 298 - u * 100 - v * 208 + 128) >> 8).clamp(0, 255) as u8;
            let b = ((yy * 298 + u * 516 + 128) >> 8).clamp(0, 255) as u8;
            out.extend_from_slice(&[r, g, b, 255]);
        }
    }
    (w, h, out)
}
