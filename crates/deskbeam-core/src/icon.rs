//! DeskBeam artwork, drawn in code: a dark squircle (`#11161F`) carrying a glowing cyan (`#22D3EE`)
//! dual-display "beam" glyph. The tray variant adds a status dot (gray / emerald / cyan). The same
//! function renders the 16–256 px images of `DeskBeam.ico` (see `examples/gen_ico.rs`).
//! Output is premultiplied BGRA, top-down rows, ready for a 32-bit DIB.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Disconnected,
    Connected,
    Streaming,
}

impl TrayState {
    /// RGB status-dot colour: gray, emerald, bright cyan.
    pub fn color(self) -> (u8, u8, u8) {
        match self {
            TrayState::Disconnected => (0x8E, 0x96, 0xA4),
            TrayState::Connected => (0x34, 0xD3, 0x99),
            TrayState::Streaming => (0x22, 0xD3, 0xEE),
        }
    }
}

/// Signed distance to a rounded rectangle (negative inside). Coordinates in a 32-unit space.
pub fn rounded_rect(x: f32, y: f32, l: f32, t: f32, r: f32, b: f32, radius: f32) -> f32 {
    let cx = (l + r) / 2.0;
    let cy = (t + b) / 2.0;
    let hx = (r - l) / 2.0 - radius;
    let hy = (b - t) / 2.0 - radius;
    let dx = (x - cx).abs() - hx;
    let dy = (y - cy).abs() - hy;
    let outside = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt();
    outside + dx.max(dy).min(0.0) - radius
}

type Rgb = [f32; 3];

const CYAN: Rgb = [0x22 as f32 / 255.0, 0xD3 as f32 / 255.0, 0xEE as f32 / 255.0];
const TILE_TOP: Rgb = [0x17 as f32 / 255.0, 0x1E as f32 / 255.0, 0x2B as f32 / 255.0];
const TILE_BOTTOM: Rgb = [0x0C as f32 / 255.0, 0x10 as f32 / 255.0, 0x17 as f32 / 255.0];
const RIM: Rgb = [0x2C as f32 / 255.0, 0x36 as f32 / 255.0, 0x48 as f32 / 255.0];
const SCREEN: Rgb = [0x0B as f32 / 255.0, 0x1A as f32 / 255.0, 0x24 as f32 / 255.0];

/// Premultiplied RGBA accumulator: paint `rgb` at coverage `a` over it.
fn over(px: &mut [f32; 4], rgb: Rgb, a: f32) {
    let a = a.clamp(0.0, 1.0);
    for i in 0..3 {
        px[i] = rgb[i] * a + px[i] * (1.0 - a);
    }
    px[3] = a + px[3] * (1.0 - a);
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Superellipse (n = 5) "squircle" test, centred in the 32-unit canvas.
fn in_squircle(x: f32, y: f32, half: f32) -> bool {
    let nx = ((x - 16.0) / half).abs();
    let ny = ((y - 16.0) / half).abs();
    nx.powi(5) + ny.powi(5) <= 1.0
}

/// One sample of the artwork at (x, y) in 32-unit space; `dot` adds the tray status dot.
fn sample(x: f32, y: f32, dot: Option<Rgb>) -> [f32; 4] {
    let mut px = [0.0f32; 4];
    if !in_squircle(x, y, 15.0) {
        return px;
    }
    // Tile: subtle vertical gradient around #11161F with a faint rim so it reads on dark taskbars.
    over(&mut px, mix(TILE_TOP, TILE_BOTTOM, (y - 1.0) / 30.0), 1.0);
    if !in_squircle(x, y, 14.2) {
        over(&mut px, RIM, 0.9);
    }

    // Back display: dimmer outline, up-left.
    let back = rounded_rect(x, y, 5.0, 7.0, 20.5, 18.5, 2.0);
    if back.abs() <= 1.0 {
        over(&mut px, CYAN, 0.5);
    }

    // Front display: soft glow, occluding screen with a diagonal "beam" sheen, bright outline.
    let front = rounded_rect(x, y, 11.5, 12.0, 27.0, 23.0, 2.2);
    if front > 1.1 && front < 4.0 {
        let g = 1.0 - (front - 1.1) / 2.9;
        over(&mut px, CYAN, 0.32 * g * g);
    }
    if front <= 0.0 {
        let t = (((x - 11.5) + (y - 12.0)) / 26.5).clamp(0.0, 1.0);
        over(&mut px, mix(CYAN, SCREEN, 0.55 + 0.35 * t), 1.0);
    }
    if front.abs() <= 1.1 {
        over(&mut px, CYAN, 1.0);
    }
    // Stand + base.
    if rounded_rect(x, y, 17.25, 23.0, 21.25, 25.5, 0.0) <= 0.0 || rounded_rect(x, y, 14.0, 24.8, 24.5, 27.0, 1.1) <= 0.0 {
        over(&mut px, CYAN, 1.0);
    }

    if let Some(c) = dot {
        let d = ((x - 25.5).powi(2) + (y - 25.5).powi(2)).sqrt();
        if d <= 6.3 {
            over(&mut px, mix(TILE_TOP, TILE_BOTTOM, 0.8), 1.0); // cut-out ring
        }
        if d <= 4.6 {
            over(&mut px, c, 1.0);
        }
    }
    px
}

fn render_with(size: u32, dot: Option<(u8, u8, u8)>) -> Vec<u8> {
    let dot = dot.map(|(r, g, b)| [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0]);
    let n = if size <= 32 { 6 } else { 4 }; // finer supersampling where every pixel counts
    let w = 1.0 / (n * n) as f32;
    let k = 32.0 / size as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for py in 0..size {
        for pxl in 0..size {
            let mut acc = [0.0f32; 4];
            for sy in 0..n {
                for sx in 0..n {
                    let x = (pxl as f32 + (sx as f32 + 0.5) / n as f32) * k;
                    let y = (py as f32 + (sy as f32 + 0.5) / n as f32) * k;
                    let s = sample(x, y, dot);
                    for i in 0..4 {
                        acc[i] += s[i] * w;
                    }
                }
            }
            let a = (acc[3] * 255.0).round().clamp(0.0, 255.0) as u8;
            let c = |v: f32| ((v * 255.0).round().clamp(0.0, 255.0) as u8).min(a);
            out.extend_from_slice(&[c(acc[2]), c(acc[1]), c(acc[0]), a]);
        }
    }
    out
}

/// Tray icon: the app artwork plus the status dot. `size`×`size` premultiplied BGRA.
pub fn render(state: TrayState, size: u32) -> Vec<u8> {
    render_with(size, Some(state.color()))
}

/// Application icon (no status dot). `size`×`size` premultiplied BGRA.
pub fn render_app(size: u32) -> Vec<u8> {
    render_with(size, None)
}

/// Premultiplied → straight alpha (what ICO / PNG files store).
pub fn unpremultiply(bgra: &[u8]) -> Vec<u8> {
    bgra.chunks(4)
        .flat_map(|p| {
            let a = p[3] as u32;
            let u = |c: u8| if a == 0 { 0 } else { ((c as u32 * 255 + a / 2) / a).min(255) as u8 };
            [u(p[0]), u(p[1]), u(p[2]), p[3]]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: &[u8], size: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * size + x) * 4;
        [p[i], p[i + 1], p[i + 2], p[i + 3]]
    }

    #[test]
    fn renders_premultiplied_pixels() {
        let p = render(TrayState::Connected, 32);
        assert_eq!(p.len(), 32 * 32 * 4);
        assert_eq!(at(&p, 32, 0, 0)[3], 0, "transparent corner");
        let tile = at(&p, 32, 16, 3);
        assert_eq!(tile[3], 255);
        assert!(tile[0] < 0x30 && tile[1] < 0x30 && tile[2] < 0x30, "dark tile, got {tile:?}");
        let frame = at(&p, 32, 19, 12); // top edge of the front display
        assert!(frame[0] > 0xC0 && frame[1] > 0xA0 && frame[2] < 0x60, "cyan outline (BGRA), got {frame:?}");
        let dot = at(&p, 32, 25, 25);
        assert_eq!(dot, [0x99, 0xD3, 0x34, 255], "emerald status dot");
        for c in p.chunks(4) {
            assert!(c[0] <= c[3] && c[1] <= c[3] && c[2] <= c[3], "premultiplied");
        }
        assert_ne!(render(TrayState::Disconnected, 32), render(TrayState::Streaming, 32));
        assert_ne!(at(&render_app(32), 32, 25, 25), dot, "app icon has no status dot");
        for s in [16, 24, 256] {
            assert_eq!(render_app(s).len(), (s * s * 4) as usize);
        }
    }

    #[test]
    fn unpremultiplies() {
        assert_eq!(unpremultiply(&[0x40, 0x20, 0x00, 0x80, 1, 2, 3, 0]), vec![0x80, 0x40, 0x00, 0x80, 0, 0, 0, 0]);
    }
}
