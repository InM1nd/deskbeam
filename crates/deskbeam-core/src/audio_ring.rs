//! Audio jitter buffer between the network (push) and the WASAPI render thread (pull).
//! Primes to `target` frames before playing, trims back to `target` when more than `max` piles up
//! (so audio never drifts behind the picture), and plays silence on underrun until primed again.

use std::collections::VecDeque;

pub struct JitterBuffer {
    samples: VecDeque<i16>,
    channels: usize,
    target_frames: usize,
    max_frames: usize,
    primed: bool,
}

impl JitterBuffer {
    pub fn new(channels: usize, target_frames: usize, max_frames: usize) -> JitterBuffer {
        assert!(channels > 0 && target_frames > 0 && max_frames >= target_frames);
        JitterBuffer { samples: VecDeque::with_capacity(max_frames * channels * 2), channels, target_frames, max_frames, primed: false }
    }

    /// 48 kHz stereo: 30 ms target, 100 ms ceiling.
    pub fn for_48k_stereo() -> JitterBuffer {
        JitterBuffer::new(2, 1440, 4800)
    }

    pub fn buffered_frames(&self) -> usize {
        self.samples.len() / self.channels
    }

    pub fn push(&mut self, samples: impl IntoIterator<Item = i16>) {
        self.samples.extend(samples);
        let extra = self.samples.len() % self.channels; // keep frames whole
        if extra != 0 {
            self.samples.truncate(self.samples.len() - extra);
        }
        if self.buffered_frames() > self.max_frames {
            let drop = (self.buffered_frames() - self.target_frames) * self.channels;
            self.samples.drain(..drop);
        }
    }

    /// Fills all of `out` (interleaved); returns the number of real (non-silence) frames written.
    pub fn pull(&mut self, out: &mut [i16]) -> usize {
        if !self.primed && self.buffered_frames() >= self.target_frames {
            self.primed = true;
        }
        let mut n = 0;
        if self.primed {
            n = out.len().min(self.samples.len());
            n -= n % self.channels;
            for (dst, src) in out[..n].iter_mut().zip(self.samples.drain(..n)) {
                *dst = src;
            }
            if n < out.len() {
                self.primed = false; // underrun: wait for a fresh cushion
            }
        }
        out[n..].fill(0);
        n / self.channels
    }

    pub fn clear(&mut self) {
        self.samples.clear();
        self.primed = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primes_before_playing() {
        let mut j = JitterBuffer::new(2, 4, 10);
        j.push([1, 1, 2, 2, 3, 3]);
        let mut out = [9i16; 4];
        assert_eq!(j.pull(&mut out), 0);
        assert_eq!(out, [0; 4]);
        j.push([4, 4]);
        assert_eq!(j.pull(&mut out), 2);
        assert_eq!(out, [1, 1, 2, 2]);
    }

    #[test]
    fn underrun_pads_silence_and_reprimes() {
        let mut j = JitterBuffer::new(2, 2, 10);
        j.push([1, 1, 2, 2, 3, 3]);
        let mut out = [9i16; 8];
        assert_eq!(j.pull(&mut out), 3);
        assert_eq!(out, [1, 1, 2, 2, 3, 3, 0, 0]);
        j.push([4, 4]); // below target again
        assert_eq!(j.pull(&mut out), 0);
    }

    #[test]
    fn trims_backlog_to_target() {
        let mut j = JitterBuffer::new(2, 3, 5);
        j.push((0..12).map(|i| i as i16)); // 6 frames > max 5 → keep newest 3
        assert_eq!(j.buffered_frames(), 3);
        let mut out = [0i16; 6];
        assert_eq!(j.pull(&mut out), 3);
        assert_eq!(out, [6, 7, 8, 9, 10, 11]);
    }

    #[test]
    fn keeps_frames_whole() {
        let mut j = JitterBuffer::new(2, 1, 10);
        j.push([1, 2, 3]);
        assert_eq!(j.buffered_frames(), 1);
        j.clear();
        assert_eq!(j.buffered_frames(), 0);
    }
}
