use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use std::collections::VecDeque;
use std::io::Cursor;
use std::path::Path;

const MAX_COVER_DIM: u32 = 256;
const MAX_LRU_ITEMS: usize = 20;

#[derive(Clone)]
pub struct CoverImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub struct CoverCache {
    entries: VecDeque<(String, CoverImage)>,
}

impl CoverCache {
    pub fn new() -> Self {
        Self {
            entries: VecDeque::with_capacity(MAX_LRU_ITEMS),
        }
    }

    pub fn get_or_load_local(&mut self, path: &str) -> Option<CoverImage> {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == path) {
            let item = self.entries.remove(pos)?;
            let img = item.1.clone();
            self.entries.push_front(item);
            return Some(img);
        }

        let img = load_cover_from_file(Path::new(path))?;
        if self.entries.len() >= MAX_LRU_ITEMS {
            self.entries.pop_back();
        }
        self.entries.push_front((path.to_string(), img.clone()));
        Some(img)
    }
}

fn load_cover_from_file(path: &Path) -> Option<CoverImage> {
    let tagged = Probe::open(path).ok()?.read().ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    let pic = tag
        .pictures()
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| tag.pictures().first())?;

    decode_and_downscale(pic.data())
}

pub fn decode_and_downscale(bytes: &[u8]) -> Option<CoverImage> {
    let (w, h, rgba) = if bytes.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg(bytes)?
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        decode_png(bytes)?
    } else {
        decode_jpeg(bytes).or_else(|| decode_png(bytes))?
    };

    if w == 0 || h == 0 {
        return None;
    }

    if w <= MAX_COVER_DIM && h <= MAX_COVER_DIM {
        return Some(CoverImage { width: w, height: h, rgba });
    }

    let scale = (MAX_COVER_DIM as f32 / w.max(h) as f32).min(1.0);
    let nw = ((w as f32 * scale).round() as u32).max(1);
    let nh = ((h as f32 * scale).round() as u32).max(1);
    let out = downscale_bilinear_rgba(&rgba, w, h, nw, nh);
    Some(CoverImage {
        width: nw,
        height: nh,
        rgba: out,
    })
}

fn decode_jpeg(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = zune_jpeg::JpegDecoder::new(Cursor::new(bytes));
    let pixels = decoder.decode().ok()?;
    let info = decoder.info()?;
    let w = info.width as u32;
    let h = info.height as u32;
    let expected = (w * h) as usize;
    let rgba = if pixels.len() == expected * 3 {
        let mut out = Vec::with_capacity(expected * 4);
        for chunk in pixels.chunks_exact(3) {
            out.extend_from_slice(&[chunk[0], chunk[1], chunk[2], 255]);
        }
        out
    } else if pixels.len() == expected * 4 {
        pixels
    } else if pixels.len() == expected {
        let mut out = Vec::with_capacity(expected * 4);
        for &g in &pixels {
            out.extend_from_slice(&[g, g, g, 255]);
        }
        out
    } else {
        return None;
    };
    Some((w, h, rgba))
}

fn decode_png(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).ok()?;
    let raw = &buf[..info.buffer_size()];
    let w = info.width;
    let h = info.height;
    let rgba = match info.color_type {
        png::ColorType::Rgba => raw.to_vec(),
        png::ColorType::Rgb => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for c in raw.chunks_exact(3) {
                out.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for c in raw.chunks_exact(2) {
                out.extend_from_slice(&[c[0], c[0], c[0], c[1]]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity((w * h * 4) as usize);
            for &g in raw {
                out.extend_from_slice(&[g, g, g, 255]);
            }
            out
        }
        _ => return None,
    };
    Some((w, h, rgba))
}

/// Builds a small, heavily blurred RGBA backdrop from an album cover for ambient glassmorphism.
pub fn make_blurred_backdrop(rgba: &[u8], w: u32, h: u32) -> Option<CoverImage> {
    if w == 0 || h == 0 || rgba.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    const BACKDROP_DIM: u32 = 64;
    let mut cur = downscale_bilinear_rgba(rgba, w, h, BACKDROP_DIM, BACKDROP_DIM);
    let mut tmp = vec![0u8; cur.len()];
    let dim = BACKDROP_DIM as usize;
    let radius: isize = 5;

    for _ in 0..3 {
        box_blur_pass(&cur, &mut tmp, dim, dim, radius, true);
        box_blur_pass(&tmp, &mut cur, dim, dim, radius, false);
    }

    Some(CoverImage {
        width: BACKDROP_DIM,
        height: BACKDROP_DIM,
        rgba: cur,
    })
}

fn box_blur_pass(src: &[u8], dst: &mut [u8], w: usize, h: usize, radius: isize, horizontal: bool) {
    let kernel = (radius * 2 + 1) as u32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = [0u32; 4];
            for k in -radius..=radius {
                let (sx, sy) = if horizontal {
                    ((x as isize + k).clamp(0, w as isize - 1) as usize, y)
                } else {
                    (x, (y as isize + k).clamp(0, h as isize - 1) as usize)
                };
                let idx = (sy * w + sx) * 4;
                sum[0] += src[idx] as u32;
                sum[1] += src[idx + 1] as u32;
                sum[2] += src[idx + 2] as u32;
                sum[3] += src[idx + 3] as u32;
            }
            let out_idx = (y * w + x) * 4;
            dst[out_idx] = (sum[0] / kernel) as u8;
            dst[out_idx + 1] = (sum[1] / kernel) as u8;
            dst[out_idx + 2] = (sum[2] / kernel) as u8;
            dst[out_idx + 3] = (sum[3] / kernel) as u8;
        }
    }
}

fn downscale_bilinear_rgba(src: &[u8], sw: u32, sh: u32, dw: u32, dh: u32) -> Vec<u8> {
    let mut dst = vec![0u8; (dw * dh * 4) as usize];
    for dy in 0..dh {
        let sy = (dy as f32 + 0.5) * (sh as f32 / dh as f32) - 0.5;
        let y0 = (sy.floor().max(0.0) as u32).min(sh - 1);
        let y1 = (y0 + 1).min(sh - 1);
        let fy = (sy - y0 as f32).clamp(0.0, 1.0);

        for dx in 0..dw {
            let sx = (dx as f32 + 0.5) * (sw as f32 / dw as f32) - 0.5;
            let x0 = (sx.floor().max(0.0) as u32).min(sw - 1);
            let x1 = (x0 + 1).min(sw - 1);
            let fx = (sx - x0 as f32).clamp(0.0, 1.0);

            let idx00 = ((y0 * sw + x0) * 4) as usize;
            let idx10 = ((y0 * sw + x1) * 4) as usize;
            let idx01 = ((y1 * sw + x0) * 4) as usize;
            let idx11 = ((y1 * sw + x1) * 4) as usize;
            let dst_idx = ((dy * dw + dx) * 4) as usize;

            for c in 0..4 {
                let top = src[idx00 + c] as f32 * (1.0 - fx) + src[idx10 + c] as f32 * fx;
                let bot = src[idx01 + c] as f32 * (1.0 - fx) + src[idx11 + c] as f32 * fx;
                dst[dst_idx + c] = (top * (1.0 - fy) + bot * fy).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    dst
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blurred_backdrop_handles_valid_and_empty_inputs() {
        assert!(make_blurred_backdrop(&[], 0, 0).is_none());
        let src = vec![200u8; 4 * 4 * 4];
        let blurred = make_blurred_backdrop(&src, 4, 4).expect("valid blur output");
        assert_eq!(blurred.width, 64);
        assert_eq!(blurred.height, 64);
        assert_eq!(blurred.rgba.len(), 64 * 64 * 4);
    }
}
