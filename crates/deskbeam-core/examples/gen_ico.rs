//! Regenerates `crates/deskbeam-win/assets/DeskBeam.ico` from the artwork in `deskbeam_core::icon`:
//!
//! ```text
//! cargo run -p deskbeam-core --example gen_ico -- crates/deskbeam-win/assets/DeskBeam.ico
//! ```
//!
//! 16, 24, 32, 48 and 64 px as 32-bit BMP entries (crisp, straight alpha + AND mask), 256 px as PNG.

use deskbeam_core::icon;

const SIZES: [u32; 6] = [16, 24, 32, 48, 64, 256];

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Straight-alpha BGRA → RGBA PNG.
fn png(size: u32, bgra: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((size * (size * 4 + 1)) as usize);
    for row in bgra.chunks((size * 4) as usize) {
        raw.push(0); // filter: none
        for p in row.chunks(4) {
            raw.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&size.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8-bit RGBA
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 10));
    png_chunk(&mut out, b"IEND", &[]);
    out
}

/// Straight-alpha BGRA (top-down) → ICO DIB: BITMAPINFOHEADER (height doubled), bottom-up XOR pixels, AND mask.
fn bmp(size: u32, bgra: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for v in [40u32, size, size * 2] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bit count
    out.extend_from_slice(&[0u8; 24]); // BI_RGB, image size, resolution, palette
    let stride = (size * 4) as usize;
    for row in bgra.chunks(stride).rev() {
        out.extend_from_slice(row);
    }
    let mask_stride = (size as usize).div_ceil(32) * 4;
    for row in bgra.chunks(stride).rev() {
        let mut m = vec![0u8; mask_stride];
        for (x, p) in row.chunks(4).enumerate() {
            if p[3] == 0 {
                m[x / 8] |= 0x80 >> (x % 8);
            }
        }
        out.extend_from_slice(&m);
    }
    out
}

fn main() {
    let path = std::env::args().nth(1).unwrap_or_else(|| "crates/deskbeam-win/assets/DeskBeam.ico".into());
    let images: Vec<(u32, Vec<u8>)> = SIZES
        .iter()
        .map(|&s| {
            let px = icon::unpremultiply(&icon::render_app(s));
            (s, if s >= 256 { png(s, &px) } else { bmp(s, &px) })
        })
        .collect();
    let mut ico = vec![0, 0, 1, 0];
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());
    let mut offset = 6 + 16 * images.len() as u32;
    for (s, data) in &images {
        let dim = if *s >= 256 { 0 } else { *s as u8 };
        ico.extend_from_slice(&[dim, dim, 0, 0]);
        ico.extend_from_slice(&1u16.to_le_bytes());
        ico.extend_from_slice(&32u16.to_le_bytes());
        ico.extend_from_slice(&(data.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += data.len() as u32;
    }
    for (_, data) in &images {
        ico.extend_from_slice(data);
    }
    std::fs::write(&path, &ico).expect("write icon");
    println!("{path}: {} bytes, sizes {SIZES:?}", ico.len());
}
