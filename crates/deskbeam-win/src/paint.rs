//! Tiny software canvas for the Fluent-style UI: a 32-bit premultiplied BGRA DIB section with anti-aliased
//! rounded shapes (signed-distance coverage, so corners are smooth at any DPI) plus GDI text. Used
//! double-buffered for the dark dialogs and as the per-pixel-alpha surface of the viewer HUD.

use deskbeam_core::icon::rounded_rect;
use windows::core::HSTRING;
use windows::Win32::Foundation::{COLORREF, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, DrawTextW, GetTextExtentPoint32W, SelectObject, SetBkMode, SetTextColor,
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, DRAW_TEXT_FORMAT, HBITMAP, HDC, HFONT, HGDIOBJ, SRCCOPY, TRANSPARENT,
};

/// sRGB colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const fn hex(v: u32) -> Rgb {
        Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
    }

    pub fn colorref(self) -> COLORREF {
        COLORREF(self.0 as u32 | (self.1 as u32) << 8 | (self.2 as u32) << 16)
    }

    pub fn mix(self, o: Rgb, t: f32) -> Rgb {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        Rgb(m(self.0, o.0), m(self.1, o.1), m(self.2, o.2))
    }
}

/// The DeskBeam dark palette (Windows 11 Fluent, dark).
pub mod palette {
    use super::Rgb;
    pub const BG: Rgb = Rgb::hex(0x111318);
    pub const CARD: Rgb = Rgb::hex(0x181C24);
    pub const BORDER: Rgb = Rgb::hex(0x262B36);
    pub const FIELD: Rgb = Rgb::hex(0x12151B);
    pub const ROW_HOVER: Rgb = Rgb::hex(0x1E232D);
    pub const SURFACE: Rgb = Rgb::hex(0x232833);
    pub const SURFACE_HOVER: Rgb = Rgb::hex(0x2C3240);
    pub const SURFACE_BORDER: Rgb = Rgb::hex(0x323949);
    pub const TEXT: Rgb = Rgb::hex(0xF0F2F6);
    pub const MUTED: Rgb = Rgb::hex(0x8E96A4);
    pub const DISABLED: Rgb = Rgb::hex(0x5A6170);
    pub const ACCENT: Rgb = Rgb::hex(0x22D3EE);
    pub const ACCENT_HOVER: Rgb = Rgb::hex(0x38E0F8);
    pub const ACCENT_PRESSED: Rgb = Rgb::hex(0x16B4CC);
    pub const ON_ACCENT: Rgb = Rgb::hex(0x06121A);
    pub const GREEN: Rgb = Rgb::hex(0x34D399);
    pub const DANGER: Rgb = Rgb::hex(0xF87171);
    pub const TOGGLE_OFF: Rgb = Rgb::hex(0x2A303C);
}

pub struct Canvas {
    pub dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
}

impl Canvas {
    /// Transparent `w`×`h` canvas (top-down rows).
    pub fn new(w: i32, h: i32) -> Option<Canvas> {
        let (w, h) = (w.max(1), h.max(1));
        unsafe {
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(HDC::default(), &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            if bits.is_null() {
                let _ = DeleteObject(bitmap);
                return None;
            }
            let dc = CreateCompatibleDC(HDC::default());
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT);
            Some(Canvas { dc, bitmap, old, bits: bits as *mut u32, w, h })
        }
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    /// Opaque fill of the whole canvas.
    pub fn clear(&mut self, c: Rgb) {
        let v = 0xFF00_0000 | (c.0 as u32) << 16 | (c.1 as u32) << 8 | c.2 as u32;
        self.pixels().fill(v);
    }

    /// Blends `c` at `alpha` × coverage over pixel `i` (premultiplied source-over).
    #[inline]
    fn blend(px: &mut u32, c: Rgb, a: f32) {
        if a <= 0.0 {
            return;
        }
        let a = a.min(1.0);
        let d = *px;
        let inv = 1.0 - a;
        let ch = |shift: u32, s: u8| (((d >> shift) & 0xFF) as f32 * inv + s as f32 * a).round().min(255.0) as u32;
        let da = ((d >> 24) & 0xFF) as f32 * inv + 255.0 * a;
        *px = (da.round().min(255.0) as u32) << 24 | ch(16, c.0) << 16 | ch(8, c.1) << 8 | ch(0, c.2);
    }

    /// Anti-aliased rounded rectangle (pixel units, fractional allowed) filled with `c` at `alpha`.
    pub fn round_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgb, alpha: f32) {
        let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
        let (x0, y0) = ((x.floor() as i32).max(0), (y.floor() as i32).max(0));
        let (x1, y1) = (((x + w).ceil() as i32).min(self.w), ((y + h).ceil() as i32).min(self.h));
        let width = self.w;
        let px = self.pixels();
        for py in y0..y1 {
            for pxl in x0..x1 {
                let d = rounded_rect(pxl as f32 + 0.5, py as f32 + 0.5, x, y, x + w, y + h, r);
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    Self::blend(&mut px[(py * width + pxl) as usize], c, cov * alpha);
                }
            }
        }
    }

    /// Rounded card: 1 px `border` around a `fill` body.
    pub fn card(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, fill: Rgb, border: Rgb, border_w: f32) {
        self.round_rect(x, y, w, h, r, border, 1.0);
        self.round_rect(x + border_w, y + border_w, w - 2.0 * border_w, h - 2.0 * border_w, (r - border_w).max(0.0), fill, 1.0);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, c: Rgb, alpha: f32) {
        self.round_rect(cx - radius, cy - radius, radius * 2.0, radius * 2.0, radius, c, alpha);
    }

    /// Anti-aliased line segment with round caps, `width` pixels thick.
    pub fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, c: Rgb, alpha: f32) {
        let r = width / 2.0;
        let (bx0, by0) = (((x0.min(x1) - r - 1.0).floor() as i32).max(0), ((y0.min(y1) - r - 1.0).floor() as i32).max(0));
        let (bx1, by1) = (((x0.max(x1) + r + 1.0).ceil() as i32).min(self.w), ((y0.max(y1) + r + 1.0).ceil() as i32).min(self.h));
        let (dx, dy) = (x1 - x0, y1 - y0);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        let width_px = self.w;
        let px = self.pixels();
        for py in by0..by1 {
            for pxl in bx0..bx1 {
                let (x, y) = (pxl as f32 + 0.5, py as f32 + 0.5);
                let t = (((x - x0) * dx + (y - y0) * dy) / len2).clamp(0.0, 1.0);
                let d = ((x - x0 - t * dx).powi(2) + (y - y0 - t * dy).powi(2)).sqrt() - r;
                let cov = (0.5 - d).clamp(0.0, 1.0);
                if cov > 0.0 {
                    Self::blend(&mut px[(py * width_px + pxl) as usize], c, cov * alpha);
                }
            }
        }
    }

    /// Soft drop shadow / glow around a rounded rect: `spread` pixels of quadratic falloff.
    pub fn glow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, spread: f32, c: Rgb, alpha: f32) {
        let (x0, y0) = (((x - spread).floor() as i32).max(0), ((y - spread).floor() as i32).max(0));
        let (x1, y1) = (((x + w + spread).ceil() as i32).min(self.w), ((y + h + spread).ceil() as i32).min(self.h));
        let width = self.w;
        let px = self.pixels();
        for py in y0..y1 {
            for pxl in x0..x1 {
                let d = rounded_rect(pxl as f32 + 0.5, py as f32 + 0.5, x, y, x + w, y + h, r);
                if d > 0.0 && d < spread {
                    let t = 1.0 - d / spread;
                    Self::blend(&mut px[(py * width + pxl) as usize], c, alpha * t * t);
                }
            }
        }
    }

    /// GDI text straight onto the canvas. Only for opaque canvases (GDI leaves alpha undefined); ClearType ok.
    pub fn text(&mut self, text: &str, rc: RECT, font: HFONT, c: Rgb, flags: DRAW_TEXT_FORMAT) {
        unsafe {
            let old = SelectObject(self.dc, font);
            SetTextColor(self.dc, c.colorref());
            let mut w: Vec<u16> = text.encode_utf16().collect();
            let mut rc = rc;
            DrawTextW(self.dc, &mut w, &mut rc, flags);
            SelectObject(self.dc, old);
        }
    }

    /// Text on a translucent canvas: GDI draws white-on-black into a scratch DIB, whose grey levels become the
    /// coverage for compositing `c` (use an ANTIALIASED_QUALITY font; ClearType has no single coverage).
    pub fn text_alpha(&mut self, text: &str, rc: RECT, font: HFONT, c: Rgb, alpha: f32, flags: DRAW_TEXT_FORMAT) {
        let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
        if w <= 0 || h <= 0 {
            return;
        }
        let Some(mut mask) = Canvas::new(w, h) else { return };
        mask.clear(Rgb(0, 0, 0));
        mask.text(text, RECT { left: 0, top: 0, right: w, bottom: h }, font, Rgb(255, 255, 255), flags);
        let (width, height) = (self.w, self.h);
        let src = mask.pixels().to_vec();
        let dst = self.pixels();
        for my in 0..h {
            let py = rc.top + my;
            if py < 0 || py >= height {
                continue;
            }
            for mx in 0..w {
                let pxl = rc.left + mx;
                if pxl < 0 || pxl >= width {
                    continue;
                }
                let cov = (src[(my * w + mx) as usize] >> 8 & 0xFF) as f32 / 255.0;
                if cov > 0.0 {
                    Self::blend(&mut dst[(py * width + pxl) as usize], c, cov * alpha);
                }
            }
        }
    }

    /// Width and height of `text` in `font`, in pixels.
    pub fn measure(&self, text: &str, font: HFONT) -> (i32, i32) {
        unsafe {
            let old = SelectObject(self.dc, font);
            let w: Vec<u16> = HSTRING::from(text).as_wide().to_vec();
            let mut size = SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &w, &mut size);
            SelectObject(self.dc, old);
            (size.cx, size.cy)
        }
    }

    pub fn blit_to(&self, dc: HDC, x: i32, y: i32) {
        unsafe {
            let _ = BitBlt(dc, x, y, self.w, self.h, self.dc, 0, 0, SRCCOPY);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}
