//! Fit / Fill placement of the Mac picture in the viewer client area (physical pixels), and the
//! inverse mapping of a client point to normalized Mac coordinates for remote input.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

/// `src`: region of the video frame shown (video pixels); `dst`: where it lands in the output (client pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub src: Rect,
    pub dst: Rect,
    pub video_w: u32,
    pub video_h: u32,
}

/// Fit: whole frame, aspect kept, centered (black bars). Fill: covers the output, centered crop.
pub fn compute(video_w: u32, video_h: u32, out_w: u32, out_h: u32, fill: bool) -> Option<Layout> {
    if video_w == 0 || video_h == 0 || out_w == 0 || out_h == 0 {
        return None;
    }
    let (vw, vh, ow, oh) = (video_w as f64, video_h as f64, out_w as f64, out_h as f64);
    let full_src = Rect { left: 0, top: 0, right: video_w as i32, bottom: video_h as i32 };
    let full_dst = Rect { left: 0, top: 0, right: out_w as i32, bottom: out_h as i32 };
    let (src, dst) = if fill {
        let scale = (ow / vw).max(oh / vh);
        let sw = ((ow / scale).round() as i32).clamp(1, video_w as i32);
        let sh = ((oh / scale).round() as i32).clamp(1, video_h as i32);
        let l = (video_w as i32 - sw) / 2;
        let t = (video_h as i32 - sh) / 2;
        (Rect { left: l, top: t, right: l + sw, bottom: t + sh }, full_dst)
    } else {
        let scale = (ow / vw).min(oh / vh);
        let dw = ((vw * scale).round() as i32).clamp(1, out_w as i32);
        let dh = ((vh * scale).round() as i32).clamp(1, out_h as i32);
        let l = (out_w as i32 - dw) / 2;
        let t = (out_h as i32 - dh) / 2;
        (full_src, Rect { left: l, top: t, right: l + dw, bottom: t + dh })
    };
    Some(Layout { src, dst, video_w, video_h })
}

impl Layout {
    /// Client pixel → normalized `[0, 1]` Mac coordinates (bars and cropped edges clamp).
    pub fn map_point(&self, x: i32, y: i32) -> (f64, f64) {
        let fx = (x - self.dst.left) as f64 / self.dst.width().max(1) as f64;
        let fy = (y - self.dst.top) as f64 / self.dst.height().max(1) as f64;
        let vx = self.src.left as f64 + fx * self.src.width() as f64;
        let vy = self.src.top as f64 + fy * self.src.height() as f64;
        ((vx / self.video_w as f64).clamp(0.0, 1.0), (vy / self.video_h as f64).clamp(0.0, 1.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
        Rect { left: l, top: t, right: rr, bottom: b }
    }

    #[test]
    fn fit_pillarbox_and_letterbox() {
        // 16:10 Mac on a 16:9 monitor → pillarbox.
        let l = compute(2560, 1600, 1920, 1080, false).unwrap();
        assert_eq!(l.src, r(0, 0, 2560, 1600));
        assert_eq!(l.dst, r(96, 0, 1824, 1080));
        // 16:9 Mac on a 16:10 monitor → letterbox.
        let l = compute(1920, 1080, 1920, 1200, false).unwrap();
        assert_eq!(l.dst, r(0, 60, 1920, 1140));
        // Same aspect → edge to edge.
        assert_eq!(compute(2560, 1440, 3840, 2160, false).unwrap().dst, r(0, 0, 3840, 2160));
    }

    #[test]
    fn fill_crops_centered() {
        let l = compute(2560, 1600, 1920, 1080, true).unwrap();
        assert_eq!(l.dst, r(0, 0, 1920, 1080));
        assert_eq!(l.src, r(0, 80, 2560, 1520));
        let l = compute(1920, 1080, 1920, 1200, true).unwrap();
        assert_eq!(l.src, r(96, 0, 1824, 1080));
    }

    #[test]
    fn maps_points() {
        let fit = compute(2560, 1600, 1920, 1080, false).unwrap();
        assert_eq!(fit.map_point(96, 0), (0.0, 0.0));
        assert_eq!(fit.map_point(1824, 1080), (1.0, 1.0));
        assert_eq!(fit.map_point(960, 540), (0.5, 0.5));
        assert_eq!(fit.map_point(0, 0), (0.0, 0.0)); // in the bar → clamps
        let fill = compute(2560, 1600, 1920, 1080, true).unwrap();
        assert_eq!(fill.map_point(960, 540), (0.5, 0.5));
        assert_eq!(fill.map_point(0, 0), (0.0, 0.05));
    }

    #[test]
    fn degenerate() {
        assert!(compute(0, 1080, 100, 100, false).is_none());
        assert!(compute(1920, 1080, 0, 100, true).is_none());
    }
}
