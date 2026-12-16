//! Tray icon artwork, drawn in code (no image files): a rounded tile in the state colour with a
//! white monitor glyph. Output is premultiplied BGRA, top-down rows, ready for a 32-bit DIB.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Disconnected,
    Connected,
    Streaming,
}

impl TrayState {
    /// RGB tile colour: gray, emerald, cyan.
    pub fn color(self) -> (u8, u8, u8) {
        match self {
            TrayState::Disconnected => (0x6B, 0x72, 0x80),
            TrayState::Connected => (0x10, 0xB9, 0x81),
            TrayState::Streaming => (0x06, 0xB6, 0xD4),
        }
    }
}

/// Signed distance to a rounded rectangle (negative inside). Coordinates in a 32-unit space.
fn rounded_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, radius: f32) -> f32 {
    let cx = (l + r) / 2.0;
    let cy = (t + b) / 2.0;
    let hx = (r - l) / 2.0 - radius;
    let hy = (b - t) / 2.0 - radius;
    let dx = (x - cx).abs() - hx;
    let dy = (y - cy).abs() - hy;
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    outside + dx.max(dy).min(0.0) - radius
}

/// (tile coverage, glyph coverage) at a point.
fn shape(x: f32, y: f32) -> (bool, bool) {
    let tile = rounded_rect(x, y, 1.0, 1.0, 31.0, 31.0, 7.0) <= 0.0;
    let outer = rounded_rect(x, y, 6.5, 8.0, 25.5, 21.5, 2.0) <= 0.0;
    let inner = rounded_rect(x, y, 9.0, 10.5, 23.0, 19.0, 0.5) <= 0.0;
    let stand = (14.0..=18.0).contains(&x) && (21.5..=24.5).contains(&y);
    let base = (11.0..=21.0).contains(&x) && (24.0..=26.0).contains(&y);
    (tile, (outer && !inner) || stand || base)
}

/// `size`×`size` premultiplied BGRA pixels (4×4 supersampled anti-aliasing).
pub fn render(state: TrayState, size: u32) -> Vec<u8> {
    let (cr, cg, cb) = state.color();
    let mut px = Vec::with_capacity((size * size * 4) as usize);
    let k = 32.0 / size as f32;
    for py in 0..size {
        for pxl in 0..size {
            let (mut tile, mut glyph) = (0.0f32, 0.0f32);
            for sy in 0..4 {
                for sx in 0..4 {
                    let x = (pxl as f32 + (sx as f32 + 0.5) / 4.0) * k;
                    let y = (py as f32 + (sy as f32 + 0.5) / 4.0) * k;
                    let (t, g) = shape(x, y);
                    if t {
                        tile += 1.0 / 16.0;
                        if g {
                            glyph += 1.0 / 16.0;
                        }
                    }
                }
            }
            // Glyph is white over the tile; both premultiplied by tile coverage.
            let mix = |c: u8| ((c as f32 * (tile - glyph) + 255.0 * glyph).round()).clamp(0.0, 255.0) as u8;
            px.extend_from_slice(&[mix(cb), mix(cg), mix(cr), (tile * 255.0).round() as u8]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_premultiplied_pixels() {
        let p = render(TrayState::Connected, 32);
        assert_eq!(p.len(), 32 * 32 * 4);
        let at = |x: usize, y: usize| &p[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
        assert_eq!(at(0, 0)[3], 0); // transparent corner
        assert_eq!(at(3, 16), &[0x81, 0xB9, 0x10, 255]); // tile colour, BGRA
        assert_eq!(at(7, 15), &[255, 255, 255, 255]); // monitor frame
        for c in p.chunks(4) {
            assert!(c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3], "premultiplied");
        }
        assert_ne!(render(TrayState::Disconnected, 32), render(TrayState::Streaming, 32));
        assert_eq!(render(TrayState::Streaming, 16).len(), 16 * 16 * 4);
    }
}
