//! Image processing for chat photos, the sticker editor, Slint image conversion and file picking.
use image::{imageops::FilterType, Rgba, RgbaImage};
use std::path::PathBuf;

fn fit(w: u32, h: u32, max_side: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_side == 0 || (w <= max_side && h <= max_side) {
        return (w.max(1), h.max(1));
    }
    let scale = max_side as f32 / w.max(h) as f32;
    (((w as f32 * scale).round() as u32).max(1), ((h as f32 * scale).round() as u32).max(1))
}

use std::sync::Arc;

/// Sendable RGBA pixels shared between the worker thread and the Slint UI thread.
/// (Slint images themselves must only be created on the UI thread.)
#[derive(Clone)]
pub struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<Vec<u8>>,
}

/// Builds a Slint image from raw RGBA bytes. Must be called on the UI thread.
pub fn make_image(width: u32, height: u32, rgba: &[u8]) -> slint::Image {
    let (w, h) = (width.max(1), height.max(1));
    let mut buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::new(w, h);
    let need = (w * h * 4) as usize;
    let bytes = buf.make_mut_bytes();
    bytes.fill(0);
    if rgba.len() >= need {
        bytes.copy_from_slice(&rgba[..need]);
    }
    slint::Image::from_rgba8(buf)
}

pub fn raw_to_slint(raw: &RawImage) -> slint::Image {
    make_image(raw.width, raw.height, &raw.rgba)
}

/// Converts an RGBA image to a sendable raw image, downscaling to `max_side` when needed.
pub fn raw_from_rgba(img: &RgbaImage, max_side: u32) -> RawImage {
    let (w, h) = img.dimensions();
    let (nw, nh) = fit(w, h, max_side);
    let resized;
    let src: &RgbaImage = if (nw, nh) != (w, h) {
        resized = image::imageops::resize(img, nw, nh, FilterType::Triangle);
        &resized
    } else {
        img
    };
    RawImage { width: src.width(), height: src.height(), rgba: Arc::new(src.as_raw().clone()) }
}

/// Decodes any supported image file into a sendable raw image, scaled to `max_side`.
pub fn decode_raw(bytes: &[u8], max_side: u32) -> Option<RawImage> {
    let img = image::load_from_memory(bytes).ok()?.to_rgba8();
    Some(raw_from_rgba(&img, max_side))
}

/// Decodes an image and downscales it so its largest side is at most `max_side`.
pub fn load_rgba(bytes: &[u8], max_side: u32) -> Result<RgbaImage, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("Unsupported image: {e}"))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let (nw, nh) = fit(w, h, max_side);
    if (nw, nh) != (w, h) {
        Ok(image::imageops::resize(&rgba, nw, nh, FilterType::Triangle))
    } else {
        Ok(rgba)
    }
}

pub struct PreparedPhoto {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Re-encodes an attached photo as a reasonably sized JPEG.
pub fn prepare_photo(bytes: &[u8]) -> Result<PreparedPhoto, String> {
    let img = image::load_from_memory(bytes).map_err(|e| format!("Unsupported image: {e}"))?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Err("The image is empty".into());
    }
    let (nw, nh) = fit(w, h, 1600);
    let resized;
    let src: &RgbaImage = if (nw, nh) != (w, h) {
        resized = image::imageops::resize(&rgba, nw, nh, FilterType::Triangle);
        &resized
    } else {
        &rgba
    };
    let rgb = image::DynamicImage::ImageRgba8(src.clone()).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 82)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(PreparedPhoto { bytes: out, width: nw, height: nh })
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut buf), image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

pub fn encode_jpeg(img: &RgbaImage, quality: u8) -> Result<Vec<u8>, String> {
    let rgb = image::DynamicImage::ImageRgba8(img.clone()).to_rgb8();
    let mut buf = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality)
        .encode_image(&rgb)
        .map_err(|e| e.to_string())?;
    Ok(buf)
}

/// Center-crops any image to a square and scales it to `size` x `size`.
pub fn square_rgba(img: &RgbaImage, size: u32) -> RgbaImage {
    let (w, h) = img.dimensions();
    if w == 0 || h == 0 || size == 0 {
        return RgbaImage::new(size.max(1), size.max(1));
    }
    let side = w.min(h);
    let square = image::imageops::crop_imm(img, (w - side) / 2, (h - side) / 2, side, side).to_image();
    image::imageops::resize(&square, size, size, FilterType::Triangle)
}

/// Converts an RGBA image with even dimensions into planar I420 (Y, U, V concatenated).
pub fn rgba_to_i420_exact(img: &RgbaImage) -> Option<Vec<u8>> {
    let (w, h) = img.dimensions();
    if w < 2 || h < 2 || w % 2 != 0 || h % 2 != 0 {
        return None;
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut y = vec![16u8; wu * hu];
    let mut u = vec![128u8; (wu / 2) * (hu / 2)];
    let mut v = vec![128u8; (wu / 2) * (hu / 2)];
    let src = img.as_raw();
    for row in 0..hu {
        for col in 0..wu {
            let p = (row * wu + col) * 4;
            let (r, g, b) = (src[p] as i32, src[p + 1] as i32, src[p + 2] as i32);
            y[row * wu + col] = ((77 * r + 150 * g + 29 * b + 128) >> 8) as u8;
            if row % 2 == 0 && col % 2 == 0 {
                let uv = (row / 2) * (wu / 2) + col / 2;
                u[uv] = ((-43 * r - 85 * g + 128 * b + 128) >> 8).clamp(0, 255) as u8;
                v[uv] = ((128 * r - 107 * g - 21 * b + 128) >> 8).clamp(0, 255) as u8;
            }
        }
    }
    y.extend_from_slice(&u);
    y.extend_from_slice(&v);
    Some(y)
}

/// Tunable parameters of the sticker editor.
#[derive(Clone, Copy, Debug)]
pub struct StickerParams {
    /// Background removal strength 0..=100 (0 disables chroma keying).
    pub bg: f32,
    /// Zoom in percent, 100 = the largest centered square of the photo.
    pub zoom: f32,
    /// White outline width in pixels (0 disables the outline).
    pub outline: f32,
    /// Clip the sticker to a circle.
    pub circle: bool,
}

/// Renders a sticker from a source photo: zoom crop, corner-keyed background removal,
/// circle mask and a white outline. Pure Rust, no synthetic pixels.
pub fn render_sticker(source: &RgbaImage, p: &StickerParams, size: u32) -> RgbaImage {
    let size = size.max(16);
    let (sw, sh) = source.dimensions();
    if sw == 0 || sh == 0 {
        return RgbaImage::new(size, size);
    }
    let base = sw.min(sh) as f32;
    let zoom = p.zoom.clamp(50.0, 400.0) / 100.0;
    let crop = (base / zoom).max(8.0).min(base);
    let x0 = (sw as f32 - crop) * 0.5;
    let y0 = (sh as f32 - crop) * 0.5;
    let step = crop / size as f32;
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    let mut out = RgbaImage::new(size, size);
    for y in 0..size {
        let sy = (y0 + (y as f32 + 0.5) * step - 0.5).clamp(0.0, max_y);
        let iy = sy as u32;
        let iy1 = (iy + 1).min(sh - 1);
        let fy = sy - iy as f32;
        for x in 0..size {
            let sx = (x0 + (x as f32 + 0.5) * step - 0.5).clamp(0.0, max_x);
            let ix = sx as u32;
            let ix1 = (ix + 1).min(sw - 1);
            let fx = sx - ix as f32;
            let p00 = source.get_pixel(ix, iy).0;
            let p10 = source.get_pixel(ix1, iy).0;
            let p01 = source.get_pixel(ix, iy1).0;
            let p11 = source.get_pixel(ix1, iy1).0;
            let mut c = [0u8; 4];
            for k in 0..4 {
                let top = p00[k] as f32 * (1.0 - fx) + p10[k] as f32 * fx;
                let bot = p01[k] as f32 * (1.0 - fx) + p11[k] as f32 * fx;
                c[k] = (top * (1.0 - fy) + bot * fy + 0.5) as u8;
            }
            out.put_pixel(x, y, Rgba(c));
        }
    }

    // Chroma-key the background using the four corners as reference colors.
    if p.bg > 0.5 {
        let margin = (size / 24).max(2);
        let sample = |x: u32, y: u32| {
            let px = out.get_pixel(x, y).0;
            [px[0] as f32, px[1] as f32, px[2] as f32]
        };
        let corners = [
            sample(margin, margin),
            sample(size - 1 - margin, margin),
            sample(margin, size - 1 - margin),
            sample(size - 1 - margin, size - 1 - margin),
        ];
        let threshold = p.bg / 100.0 * 170.0;
        let feather = (threshold * 0.35).max(1.0);
        for px in out.pixels_mut() {
            let (r, g, b) = (px[0] as f32, px[1] as f32, px[2] as f32);
            let mut best = f32::MAX;
            for k in &corners {
                let (dr, dg, db) = (r - k[0], g - k[1], b - k[2]);
                let d = (dr * dr + dg * dg + db * db).sqrt();
                if d < best {
                    best = d;
                }
            }
            if best <= threshold {
                px[3] = 0;
            } else if best < threshold + feather {
                px[3] = ((px[3] as f32) * (best - threshold) / feather) as u8;
            }
        }
    }

    if p.circle {
        let c = (size as f32 - 1.0) * 0.5;
        let radius = size as f32 * 0.5 - 1.0;
        for y in 0..size {
            for x in 0..size {
                let (dx, dy) = (x as f32 - c, y as f32 - c);
                let d = (dx * dx + dy * dy).sqrt();
                if d > radius {
                    out.put_pixel(x, y, Rgba([0, 0, 0, 0]));
                } else if d > radius - 1.5 {
                    let px = out.get_pixel_mut(x, y);
                    px[3] = ((px[3] as f32) * (radius - d) / 1.5).clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    let outline = p.outline.round() as i32;
    if outline > 0 {
        let mut mask: Vec<bool> = out.pixels().map(|px| px[3] > 24).collect();
        for _ in 0..outline.min(12) {
            let prev = mask.clone();
            for y in 1..size - 1 {
                for x in 1..size - 1 {
                    let i = (y * size + x) as usize;
                    if !prev[i]
                        && (prev[i - 1] || prev[i + 1] || prev[i - size as usize] || prev[i + size as usize])
                    {
                        mask[i] = true;
                    }
                }
            }
        }
        for (i, px) in out.pixels_mut().enumerate() {
            if mask[i] && px[3] <= 24 {
                *px = Rgba([255, 255, 255, 255]);
            }
        }
    }
    out
}

/// Native image file picker on desktop; not available on Android yet.
#[cfg(not(target_os = "android"))]
pub fn pick_image_file() -> Option<PathBuf> {
    rfd::FileDialog::new()
        .add_filter("Images", &["png", "jpg", "jpeg", "gif", "webp", "bmp"])
        .pick_file()
}

#[cfg(target_os = "android")]
pub fn pick_image_file() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photo_roundtrip_and_sticker_render() {
        let src = RgbaImage::from_fn(64, 48, |x, y| {
            if x > 16 && x < 48 && y > 12 && y < 36 {
                Rgba([200, 60, 90, 255])
            } else {
                Rgba([30, 180, 60, 255])
            }
        });
        let png = encode_png(&src).unwrap();
        let prepared = prepare_photo(&png).unwrap();
        assert!(prepared.bytes.len() > 100);
        let loaded = load_rgba(&png, 1024).unwrap();
        let params = StickerParams { bg: 60.0, zoom: 100.0, outline: 3.0, circle: false };
        let out = render_sticker(&loaded, &params, 128);
        assert_eq!(out.dimensions(), (128, 128));
        // Corner was keyed out by background removal.
        assert_eq!(out.get_pixel(2, 2)[3], 0);
        // Center keeps the subject.
        assert_eq!(out.get_pixel(64, 64)[3], 255);
        // An outline pixel exists around the subject.
        assert!(out.pixels().any(|p| p[0] == 255 && p[1] == 255 && p[2] == 255 && p[3] == 255));
        let circle = render_sticker(&loaded, &StickerParams { circle: true, bg: 0.0, ..params }, 64);
        assert_eq!(circle.get_pixel(1, 1)[3], 0);
        let i420 = rgba_to_i420_exact(&square_rgba(&src, 320)).unwrap();
        assert_eq!(i420.len(), 320 * 320 * 3 / 2);
    }
}
