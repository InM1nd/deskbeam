//! Audio jitter buffer between the network (push) and the WASAPI render thread (pull).
//! Primes to `target` frames before playing. On underrun the tail of the last real audio fades out (no click)
//! and playback resumes with a fade-in as soon as a small `resume` cushion arrives, instead of a full re-prime.
//! When more than `max` piles up it trims back to `trim_to` with a short crossfade over the cut, so audio
//! never drifts behind the picture and the jump is inaudible.

use std::collections::VecDeque;

pub struct JitterBuffer {
    samples: VecDeque<i16>,
    channels: usize,
    target_frames: usize,
    resume_frames: usize,
    trim_frames: usize,
    max_frames: usize,
    fade_frames: usize,
    primed: bool,
    /// Played at least once since `new` / `clear`: later starts only wait for `resume_frames`.
    started: bool,
    /// Frames of the current fade-in already played (`>= fade_frames` = full volume).
    fade_in_pos: usize,
    underruns: u64,
}

impl JitterBuffer {
    pub fn new(channels: usize, target_frames: usize, resume_frames: usize, trim_frames: usize, max_frames: usize, fade_frames: usize) -> JitterBuffer {
        assert!(channels > 0 && target_frames > 0 && resume_frames > 0 && resume_frames <= target_frames);
        assert!(trim_frames >= target_frames && max_frames >= trim_frames && trim_frames > fade_frames);
        JitterBuffer {
            samples: VecDeque::with_capacity(max_frames * channels * 2),
            channels,
            target_frames,
            resume_frames,
            trim_frames,
            max_frames,
            fade_frames,
            primed: false,
            started: false,
            fade_in_pos: 0,
            underruns: 0,
        }
    }

    /// 48 kHz stereo: 55 ms start cushion, resume after underrun at 12 ms, trim above 180 ms down to 80 ms,
    /// 2.5 ms fades.
    pub fn for_48k_stereo() -> JitterBuffer {
        JitterBuffer::new(2, 2640, 576, 3840, 8640, 120)
    }

    pub fn buffered_frames(&self) -> usize {
        self.samples.len() / self.channels
    }

    /// Times playback ran dry (playing → silence transitions).
    pub fn underruns(&self) -> u64 {
        self.underruns
    }

    pub fn push(&mut self, samples: impl IntoIterator<Item = i16>) {
        self.samples.extend(samples);
        let extra = self.samples.len() % self.channels; // keep frames whole
        if extra != 0 {
            self.samples.truncate(self.samples.len() - extra);
        }
        if self.buffered_frames() > self.max_frames {
            self.trim();
        }
    }

    /// Drops the oldest unplayed audio down to `trim_frames`. Everything buffered is unplayed, so the frames right
    /// after the cut are crossfaded with the frames that would have played next: the output stays continuous on
    /// both sides of the cut.
    fn trim(&mut self) {
        let ch = self.channels;
        let drop = (self.buffered_frames() - self.trim_frames) * ch;
        let fade = self.fade_frames;
        for f in 0..fade {
            let a = (f + 1) as f32 / (fade + 1) as f32;
            for c in 0..ch {
                let (old, new) = (self.samples[f * ch + c] as f32, self.samples[drop + f * ch + c] as f32);
                self.samples[drop + f * ch + c] = (old * (1.0 - a) + new * a).round() as i16;
            }
        }
        self.samples.drain(..drop);
    }

    /// Fills all of `out` (interleaved); returns the number of real (non-silence) frames written.
    pub fn pull(&mut self, out: &mut [i16]) -> usize {
        let ch = self.channels;
        let need = if self.started { self.resume_frames } else { self.target_frames };
        if !self.primed && self.buffered_frames() >= need {
            self.primed = true;
            self.started = true;
            self.fade_in_pos = 0;
        }
        let mut n = 0;
        if self.primed {
            n = out.len().min(self.samples.len());
            n -= n % ch;
            for (dst, src) in out[..n].iter_mut().zip(self.samples.drain(..n)) {
                *dst = src;
            }
            let frames = n / ch;
            // Fade in after (re)starting.
            for f in 0..frames {
                if self.fade_in_pos >= self.fade_frames {
                    break;
                }
                let gain = (self.fade_in_pos + 1) as f32 / (self.fade_frames + 1) as f32;
                for s in &mut out[f * ch..(f + 1) * ch] {
                    *s = (*s as f32 * gain).round() as i16;
                }
                self.fade_in_pos += 1;
            }
            // Ran dry: fade the tail of what we had to zero and wait for a small cushion.
            if n < out.len() {
                self.primed = false;
                self.underruns += 1;
                let m = frames.min(self.fade_frames);
                for i in 0..m {
                    let gain = (m - i) as f32 / (m + 1) as f32;
                    let f = frames - m + i;
                    for s in &mut out[f * ch..(f + 1) * ch] {
                        *s = (*s as f32 * gain).round() as i16;
                    }
                }
            }
        }
        out[n..].fill(0);
        n / ch
    }

    /// Audio switched off on the Mac: drop everything and prime the full cushion again on restart.
    pub fn clear(&mut self) {
        self.samples.clear();
        self.primed = false;
        self.started = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No fades: exact sample checks of the buffering logic.
    fn plain(target: usize, resume: usize, trim: usize, max: usize) -> JitterBuffer {
        JitterBuffer::new(2, target, resume, trim, max, 0)
    }

    #[test]
    fn primes_before_playing() {
        let mut j = plain(4, 1, 10, 10);
        j.push([1, 1, 2, 2, 3, 3]);
        let mut out = [9i16; 4];
        assert_eq!(j.pull(&mut out), 0);
        assert_eq!(out, [0; 4]);
        j.push([4, 4]);
        assert_eq!(j.pull(&mut out), 2);
        assert_eq!(out, [1, 1, 2, 2]);
        assert_eq!(j.underruns(), 0);
    }

    #[test]
    fn underrun_resumes_at_small_cushion_not_full_target() {
        let mut j = plain(3, 2, 10, 10);
        j.push([1, 1, 2, 2, 3, 3]);
        let mut out = [9i16; 8];
        assert_eq!(j.pull(&mut out), 3);
        assert_eq!(out, [1, 1, 2, 2, 3, 3, 0, 0]);
        assert_eq!(j.underruns(), 1);
        j.push([4, 4]); // 1 frame < resume 2: still silent, and not counted again
        assert_eq!(j.pull(&mut out), 0);
        assert_eq!(j.underruns(), 1);
        j.push([5, 5]); // 2 frames = resume cushion (below the 3-frame start target): plays
        let mut out = [9i16; 4];
        assert_eq!(j.pull(&mut out), 2);
        assert_eq!(out, [4, 4, 5, 5]);
    }

    #[test]
    fn clear_requires_full_prime_again() {
        let mut j = plain(3, 1, 10, 10);
        j.push([1, 1, 2, 2, 3, 3]);
        let mut out = [0i16; 6];
        assert_eq!(j.pull(&mut out), 3);
        j.clear();
        j.push([4, 4]);
        assert_eq!(j.pull(&mut out), 0);
        assert_eq!(j.buffered_frames(), 1);
    }

    #[test]
    fn trims_backlog_to_trim_level() {
        let mut j = plain(2, 1, 3, 5);
        j.push((0..12).map(|i| i as i16)); // 6 frames > max 5 → keep newest 3 (trim level, not the 2-frame target)
        assert_eq!(j.buffered_frames(), 3);
        let mut out = [0i16; 6];
        assert_eq!(j.pull(&mut out), 3);
        assert_eq!(out, [6, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn trim_crossfades_over_the_cut() {
        let mut j = JitterBuffer::new(1, 2, 1, 4, 6, 3);
        j.push([100, 100, 100, 100, 0, 0, 0]); // 7 > 6 → drop 3; the 3 frames after the cut blend from the would-be-next 100s into the new audio
        assert_eq!(j.buffered_frames(), 4);
        let mut out = [0i16; 4];
        j.fade_in_pos = 3; // skip the start fade-in to see the raw buffer
        j.primed = true;
        j.started = true;
        assert_eq!(j.pull(&mut out), 4);
        assert_eq!(out, [100, 50, 25, 0]); // old 100 → new 0 blended, no step
    }

    #[test]
    fn fades_in_on_start_and_out_on_underrun() {
        let mut j = JitterBuffer::new(1, 4, 2, 10, 10, 3);
        j.push([100; 4]);
        let mut out = [9i16; 2];
        assert_eq!(j.pull(&mut out), 2);
        assert_eq!(out, [25, 50]); // fade-in continues across pulls
        j.push([100; 4]);
        let mut out = [9i16; 8];
        assert_eq!(j.pull(&mut out), 6);
        // frame 2 finishes the fade-in, then the last 3 real frames ramp down, then silence
        assert_eq!(out, [75, 100, 100, 75, 50, 25, 0, 0]);
        assert_eq!(j.underruns(), 1);
        j.push([100; 2]);
        let mut out = [9i16; 2];
        assert_eq!(j.pull(&mut out), 2);
        assert_eq!(out, [25, 50]); // resumes with a fresh fade-in
    }

    #[test]
    fn keeps_frames_whole() {
        let mut j = plain(1, 1, 10, 10);
        j.push([1, 2, 3]);
        assert_eq!(j.buffered_frames(), 1);
        j.clear();
        assert_eq!(j.buffered_frames(), 0);
    }

    #[test]
    fn default_sizes() {
        let j = JitterBuffer::for_48k_stereo();
        assert_eq!((j.target_frames, j.resume_frames, j.trim_frames, j.max_frames, j.fade_frames), (2640, 576, 3840, 8640, 120));
    }
}
