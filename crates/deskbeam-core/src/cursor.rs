//! Open PC cursor shapes (Protocol §6.2.3): Desktop Duplication pointer shapes (monochrome, colour and masked
//! colour) → straight RGBA at most 64 px, with a content hash for the "send the bitmap once" scheme of §5.1.
//!
//! Screen-inverting pixels (the I-beam, XOR masks) cannot be drawn by the Mac: they become black with a white
//! outline, which stays visible on light and dark backgrounds alike.

use sha2::{Digest, Sha256};

use crate::protocol::{CursorImage, MAX_CURSOR_SIZE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeKind {
    /// 1 bpp: AND mask rows, then XOR mask rows (`height` counts both).
    Monochrome,
    /// 32 bpp BGRA with straight alpha.
    Color,
    /// 32 bpp BGRA; alpha 0x00 = opaque colour, 0xFF = XOR the colour with the screen.
    MaskedColor,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Px {
    Rgba([u8; 4]),
    Invert,
}

const CLEAR: Px = Px::Rgba([0, 0, 0, 0]);

/// None for an empty or truncated buffer. `width`, `height`, `pitch` and the hotspot are as DXGI reports them.
pub fn convert(kind: ShapeKind, width: u32, height: u32, pitch: u32, data: &[u8], hot_x: u32, hot_y: u32) -> Option<CursorImage> {
    let h = if kind == ShapeKind::Monochrome { height / 2 } else { height };
    let (w, h, pitch) = (width as usize, h as usize, pitch as usize);
    if w == 0 || h == 0 || w > 1024 || h > 1024 {
        return None;
    }
    let rows = if kind == ShapeKind::Monochrome { 2 * h } else { h };
    let row_bytes = if kind == ShapeKind::Monochrome { w.div_ceil(8) } else { w * 4 };
    if pitch < row_bytes || data.len() < (rows - 1) * pitch + row_bytes {
        return None;
    }
    let mut px = vec![CLEAR; w * h];
    for y in 0..h {
        for x in 0..w {
            px[y * w + x] = match kind {
                ShapeKind::Monochrome => {
                    let bit = |row: usize| data[row * pitch + x / 8] & (0x80 >> (x % 8)) != 0;
                    match (bit(y), bit(y + h)) {
                        (false, false) => Px::Rgba([0, 0, 0, 255]),
                        (false, true) => Px::Rgba([255, 255, 255, 255]),
                        (true, false) => CLEAR,
                        (true, true) => Px::Invert,
                    }
                }
                ShapeKind::Color | ShapeKind::MaskedColor => {
                    let p = &data[y * pitch + x * 4..y * pitch + x * 4 + 4];
                    let (b, g, r, a) = (p[0], p[1], p[2], p[3]);
                    match (kind, a) {
                        (ShapeKind::Color, _) => Px::Rgba([r, g, b, a]),
                        (_, 0) => Px::Rgba([r, g, b, 255]),
                        _ if (r, g, b) == (0, 0, 0) => CLEAR, // XOR with black changes nothing
                        _ => Px::Invert,
                    }
                }
            };
        }
    }
    let rgba = resolve_inverts(&px, w, h);
    let img = CursorImage { width: w as u32, height: h as u32, hot_x: hot_x.min(w as u32 - 1), hot_y: hot_y.min(h as u32 - 1), rgba };
    Some(fit(img, MAX_CURSOR_SIZE))
}

/// Invert pixels → black; clear pixels touching one → white.
fn resolve_inverts(px: &[Px], w: usize, h: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let c = match px[y * w + x] {
                Px::Invert => [0, 0, 0, 255],
                Px::Rgba(c) if c[3] == 0 => {
                    let near = (y.saturating_sub(1)..(y + 2).min(h)).any(|ny| (x.saturating_sub(1)..(x + 2).min(w)).any(|nx| px[ny * w + nx] == Px::Invert));
                    if near {
                        [255, 255, 255, 255]
                    } else {
                        c
                    }
                }
                Px::Rgba(c) => c,
            };
            out.extend_from_slice(&c);
        }
    }
    out
}

/// Box-filters an image larger than `max` down so both sides fit (aspect kept), averaging in premultiplied
/// space so transparent pixels do not darken edges; the hotspot is scaled along.
pub fn fit(img: CursorImage, max: u32) -> CursorImage {
    let (w, h) = (img.width, img.height);
    if w <= max && h <= max {
        return img;
    }
    let s = max as f64 / w.max(h) as f64;
    let (nw, nh) = (((w as f64 * s).round() as u32).clamp(1, max), ((h as f64 * s).round() as u32).clamp(1, max));
    let mut rgba = Vec::with_capacity((nw * nh * 4) as usize);
    for dy in 0..nh {
        let (y0, y1) = ((dy * h / nh) as usize, (((dy + 1) * h).div_ceil(nh)) as usize);
        for dx in 0..nw {
            let (x0, x1) = ((dx * w / nw) as usize, (((dx + 1) * w).div_ceil(nw)) as usize);
            let mut acc = [0f64; 4];
            let mut n = 0f64;
            for y in y0..y1.min(h as usize) {
                for x in x0..x1.min(w as usize) {
                    let p = &img.rgba[(y * w as usize + x) * 4..][..4];
                    let a = p[3] as f64 / 255.0;
                    acc[0] += p[0] as f64 * a;
                    acc[1] += p[1] as f64 * a;
                    acc[2] += p[2] as f64 * a;
                    acc[3] += a;
                    n += 1.0;
                }
            }
            let a = acc[3] / n.max(1.0);
            let un = |c: f64| if acc[3] > 0.0 { (c / acc[3]).round().clamp(0.0, 255.0) as u8 } else { 0 };
            rgba.extend_from_slice(&[un(acc[0]), un(acc[1]), un(acc[2]), (a * 255.0).round() as u8]);
        }
    }
    let hot = |v: u32, from: u32, to: u32| ((v as f64 * to as f64 / from as f64) as u32).min(to - 1);
    CursorImage { width: nw, height: nh, hot_x: hot(img.hot_x, w, nw), hot_y: hot(img.hot_y, h, nh), rgba }
}

/// 16 lowercase hex characters identifying a cursor image (size, hotspot and pixels).
pub fn hash(img: &CursorImage) -> String {
    let mut d = Sha256::new();
    for v in [img.width, img.height, img.hot_x, img.hot_y] {
        d.update(v.to_be_bytes());
    }
    d.update(&img.rgba);
    hex::encode(&d.finalize()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(img: &CursorImage, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * img.width + x) * 4) as usize;
        img.rgba[i..i + 4].try_into().unwrap()
    }

    #[test]
    fn monochrome() {
        // 4×2 cursor, pitch 2 (padded rows). Row 0: black, white, clear, invert. Row 1: all clear.
        // AND rows then XOR rows; bit 7 = x 0.
        let and = [0b0011_0000, 0, 0b1111_0000, 0];
        let xor = [0b0101_0000, 0, 0b0000_0000, 0];
        let data = [and, xor].concat();
        let img = convert(ShapeKind::Monochrome, 4, 4, 2, &data, 1, 9).unwrap();
        assert_eq!((img.width, img.height, img.hot_x, img.hot_y), (4, 2, 1, 1));
        assert_eq!(pixel(&img, 0, 0), [0, 0, 0, 255]);
        assert_eq!(pixel(&img, 1, 0), [255, 255, 255, 255]);
        assert_eq!(pixel(&img, 2, 0), [255, 255, 255, 255]); // clear, next to the invert pixel: outline
        assert_eq!(pixel(&img, 3, 0), [0, 0, 0, 255]); // invert → black
        assert_eq!(pixel(&img, 0, 1), [0, 0, 0, 0]); // clear, not near an invert pixel
        assert_eq!(pixel(&img, 3, 1), [255, 255, 255, 255]);
        assert!(convert(ShapeKind::Monochrome, 4, 4, 2, &data[..5], 0, 0).is_none());
    }

    #[test]
    fn color() {
        // 2×1, pitch 12 (padding): BGRA → straight RGBA as is.
        let mut data = vec![0u8; 12];
        data[..8].copy_from_slice(&[10, 20, 30, 255, 1, 2, 3, 128]);
        let img = convert(ShapeKind::Color, 2, 1, 12, &data, 0, 0).unwrap();
        assert_eq!(img.rgba, vec![30, 20, 10, 255, 3, 2, 1, 128]);
        assert!(convert(ShapeKind::Color, 2, 1, 4, &data, 0, 0).is_none()); // pitch below a row
        assert!(convert(ShapeKind::Color, 0, 1, 8, &data, 0, 0).is_none());
    }

    #[test]
    fn masked_color() {
        // 3×1: opaque colour, XOR black (no-op = clear), XOR white (invert).
        let data = [10, 20, 30, 0x00, 0, 0, 0, 0xFF, 255, 255, 255, 0xFF];
        let img = convert(ShapeKind::MaskedColor, 3, 1, 12, &data, 0, 0).unwrap();
        assert_eq!(pixel(&img, 0, 0), [30, 20, 10, 255]);
        assert_eq!(pixel(&img, 1, 0), [255, 255, 255, 255]); // clear next to invert → outline
        assert_eq!(pixel(&img, 2, 0), [0, 0, 0, 255]);
    }

    #[test]
    fn scales_down_to_64() {
        // 128×96 opaque red with a transparent left half: 64×48, hotspot halved, no dark fringe.
        let (w, h) = (128u32, 96u32);
        let mut data = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in w / 2..w {
                let i = ((y * w + x) * 4) as usize;
                data[i..i + 4].copy_from_slice(&[0, 0, 255, 255]);
            }
        }
        let img = convert(ShapeKind::Color, w, h, w * 4, &data, 100, 50).unwrap();
        assert_eq!((img.width, img.height, img.hot_x, img.hot_y), (64, 48, 50, 25));
        assert_eq!(img.rgba.len(), 64 * 48 * 4);
        assert_eq!(pixel(&img, 63, 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&img, 0, 0)[3], 0);
        let tall = fit(CursorImage { width: 10, height: 200, hot_x: 9, hot_y: 199, rgba: vec![255; 10 * 200 * 4] }, 64);
        assert_eq!((tall.width, tall.height, tall.hot_x, tall.hot_y), (3, 64, 2, 63));
        assert!(tall.rgba.iter().all(|&b| b == 255));
    }

    #[test]
    fn hashes() {
        let a = CursorImage { width: 1, height: 1, hot_x: 0, hot_y: 0, rgba: vec![1, 2, 3, 4] };
        let h = hash(&a);
        assert_eq!(h.len(), 16);
        assert!(h.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(h, hash(&a.clone()));
        assert_ne!(h, hash(&CursorImage { rgba: vec![1, 2, 3, 5], ..a.clone() }));
        assert_ne!(h, hash(&CursorImage { hot_y: 1, height: 2, rgba: vec![1, 2, 3, 4, 0, 0, 0, 0], ..a }));
    }
}
