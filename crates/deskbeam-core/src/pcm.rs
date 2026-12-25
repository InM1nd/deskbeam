//! Open PC audio (Protocol §6.3): whatever the PC's mix format is (usually 32-bit float, any rate, 2–8 channels)
//! → 48 kHz stereo Int16LE. Front left / right are kept (mono is duplicated); other rates are resampled
//! linearly, with state carried across packets so there are no clicks at packet edges.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    F32,
    I16,
    /// 32-bit integer container (also 24-bit-in-32).
    I32,
}

impl SampleFormat {
    fn bytes(self) -> usize {
        match self {
            SampleFormat::I16 => 2,
            _ => 4,
        }
    }
}

pub struct ToStereo48k {
    channels: usize,
    format: SampleFormat,
    /// Source frames per output frame.
    step: f64,
    /// Read position in source frames, relative to `prev` (index 0 = `prev`, 1 = first new frame).
    t: f64,
    prev: [f32; 2],
}

impl ToStereo48k {
    pub fn new(rate: u32, channels: u16, format: SampleFormat) -> Option<ToStereo48k> {
        if !(8000..=768_000).contains(&rate) || !(1..=32).contains(&channels) {
            return None;
        }
        Some(ToStereo48k { channels: channels as usize, format, step: rate as f64 / 48_000.0, t: 0.0, prev: [0.0; 2] })
    }

    fn sample(&self, b: &[u8]) -> f32 {
        match self.format {
            SampleFormat::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            SampleFormat::I16 => i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0,
            SampleFormat::I32 => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        }
    }

    fn frame(&self, f: &[u8]) -> [f32; 2] {
        let n = self.format.bytes();
        let l = self.sample(&f[..n]);
        let r = if self.channels > 1 { self.sample(&f[n..2 * n]) } else { l };
        [l, r]
    }

    /// Appends interleaved L/R samples for `data` (whole source frames; a partial trailing frame is ignored).
    pub fn push(&mut self, data: &[u8], out: &mut Vec<i16>) {
        let frame_bytes = self.channels * self.format.bytes();
        let frames: Vec<[f32; 2]> = data.chunks_exact(frame_bytes).map(|f| self.frame(f)).collect();
        let n = frames.len() as f64;
        if frames.is_empty() {
            return;
        }
        let to_i16 = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
        while self.t < n {
            let i = self.t.floor() as usize;
            let f = (self.t - i as f64) as f32;
            let a = if i == 0 { self.prev } else { frames[i - 1] };
            let b = frames[i];
            out.push(to_i16(a[0] + (b[0] - a[0]) * f));
            out.push(to_i16(a[1] + (b[1] - a[1]) * f));
            self.t += self.step;
        }
        self.t -= n;
        self.prev = frames[frames.len() - 1];
    }

    /// Silence or a device change: forget the carried-over frame.
    pub fn reset(&mut self) {
        self.t = 0.0;
        self.prev = [0.0; 2];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_bytes(samples: &[f32]) -> Vec<u8> {
        samples.iter().flat_map(|s| s.to_le_bytes()).collect()
    }

    #[test]
    fn passthrough_at_48k_is_one_frame_late() {
        let mut c = ToStereo48k::new(48_000, 2, SampleFormat::F32).unwrap();
        let mut out = Vec::new();
        c.push(&f32_bytes(&[0.5, -0.5, 1.0, -1.0, 2.0, -2.0]), &mut out);
        assert_eq!(out, vec![0, 0, 16384, -16384, 32767, -32767]);
        out.clear();
        c.push(&f32_bytes(&[0.0, 0.0]), &mut out);
        assert_eq!(out, vec![32767, -32767]); // the clipped last frame of the previous packet
    }

    #[test]
    fn downmixes_and_converts_formats() {
        let mut mono = ToStereo48k::new(48_000, 1, SampleFormat::I16).unwrap();
        let mut out = Vec::new();
        mono.push(&[0x00, 0x40, 0x00, 0xC0], &mut out); // 0.5, -0.5
        assert_eq!(out, vec![0, 0, 16384, 16384]);
        let mut six = ToStereo48k::new(48_000, 6, SampleFormat::F32).unwrap();
        out.clear();
        six.push(&f32_bytes(&[0.1, 0.2, 0.9, 0.9, 0.9, 0.9, 0.25, -0.25, 0.9, 0.9, 0.9, 0.9]), &mut out);
        assert_eq!(&out[2..], &[3277, 6553]); // second output = first input frame's L/R only
        let mut i32s = ToStereo48k::new(48_000, 2, SampleFormat::I32).unwrap();
        out.clear();
        i32s.push(&[[0u8, 0, 0, 0x40], [0, 0, 0, 0xC0], [0, 0, 0, 0], [0, 0, 0, 0]].concat(), &mut out);
        assert_eq!(&out[2..], &[16384, -16384]);
        assert!(ToStereo48k::new(0, 2, SampleFormat::F32).is_none());
        assert!(ToStereo48k::new(48_000, 0, SampleFormat::F32).is_none());
    }

    #[test]
    fn resamples_44k1_continuously() {
        let mut c = ToStereo48k::new(44_100, 2, SampleFormat::F32).unwrap();
        let mut out = Vec::new();
        let mut phase = 0f64;
        // One second in 441-frame (10 ms) packets of a 1 kHz sine.
        for _ in 0..100 {
            let mut packet = Vec::new();
            for _ in 0..441 {
                let v = (phase * std::f64::consts::TAU).sin() as f32 * 0.5;
                phase = (phase + 1000.0 / 44_100.0).fract();
                packet.extend_from_slice(&[v, v]);
            }
            c.push(&f32_bytes(&packet), &mut out);
        }
        let frames = out.len() / 2;
        assert!((47_990..=48_010).contains(&frames), "{frames}");
        // Smooth across packet edges: consecutive samples of a 1 kHz sine at 48 kHz differ by at most ~2πA/48.
        let max_step = out.as_chunks::<2>().0.windows(2).map(|w| (w[1][0] as i32 - w[0][0] as i32).abs()).max().unwrap();
        assert!(max_step < 2200, "{max_step}");
    }
}
