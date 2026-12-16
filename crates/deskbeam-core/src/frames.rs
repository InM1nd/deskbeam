//! Protocol §3.3: binary messages on the video channel, 13-byte big-endian header.
//! Byte 0 bit 7 clear = video (bit 0 = keyframe); byte 0 == 0x80 = audio.

pub const HEADER_LEN: usize = 13;
pub const KEYFRAME_FLAG: u8 = 0x01;
pub const AUDIO_MARKER: u8 = 0x80;
/// Audio format 1: signed 16-bit little-endian interleaved PCM.
pub const FORMAT_I16LE: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFrame<'a> {
    pub flags: u8,
    pub timestamp_us: u64,
    pub seq: u32,
    /// Annex B access unit (H.264: SPS+PPS before IDR; HEVC: VPS+SPS+PPS before IDR).
    pub payload: &'a [u8],
}

impl VideoFrame<'_> {
    pub fn is_keyframe(&self) -> bool {
        self.flags & KEYFRAME_FLAG != 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioFrame<'a> {
    pub timestamp_us: u64,
    pub sample_rate: u16,
    pub channels: u8,
    pub format: u8,
    pub payload: &'a [u8],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    Video(VideoFrame<'a>),
    Audio(AudioFrame<'a>),
}

fn be_u64(b: &[u8]) -> u64 {
    u64::from_be_bytes(b[..8].try_into().unwrap())
}

/// None for short messages and unknown packet kinds (byte 0 with bit 7 set but != 0x80).
pub fn parse(msg: &[u8]) -> Option<Frame<'_>> {
    if msg.len() < HEADER_LEN {
        return None;
    }
    let flags = msg[0];
    if flags & AUDIO_MARKER == 0 {
        return Some(Frame::Video(VideoFrame {
            flags,
            timestamp_us: be_u64(&msg[1..9]),
            seq: u32::from_be_bytes(msg[9..13].try_into().unwrap()),
            payload: &msg[HEADER_LEN..],
        }));
    }
    if flags != AUDIO_MARKER {
        return None;
    }
    Some(Frame::Audio(AudioFrame {
        timestamp_us: be_u64(&msg[1..9]),
        sample_rate: u16::from_be_bytes([msg[9], msg[10]]),
        channels: msg[11],
        format: msg[12],
        payload: &msg[HEADER_LEN..],
    }))
}

pub fn build_video(keyframe: bool, timestamp_us: u64, seq: u32, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN + payload.len());
    v.push(if keyframe { KEYFRAME_FLAG } else { 0 });
    v.extend_from_slice(&timestamp_us.to_be_bytes());
    v.extend_from_slice(&seq.to_be_bytes());
    v.extend_from_slice(payload);
    v
}

pub fn build_audio(timestamp_us: u64, sample_rate: u16, channels: u8, format: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN + payload.len());
    v.push(AUDIO_MARKER);
    v.extend_from_slice(&timestamp_us.to_be_bytes());
    v.extend_from_slice(&sample_rate.to_be_bytes());
    v.push(channels);
    v.push(format);
    v.extend_from_slice(payload);
    v
}

/// Interleaved Int16LE bytes → samples (a trailing odd byte is ignored).
pub fn pcm_i16le(payload: &[u8]) -> impl Iterator<Item = i16> + '_ {
    payload.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]))
}

/// One-way queueing delay of video frames: `(local arrival − Mac timestamp)` above its minimum over the last
/// `window_us`. The two clocks are unrelated, so only the excess over the recent best case is meaningful
/// (it is how long a frame sat in Wi-Fi / TCP queues longer than the fastest recent frame).
pub struct QueueDelay {
    window_us: u64,
    /// Monotonic deque of (arrival, offset): offsets strictly increase front to back, front = window minimum.
    mins: std::collections::VecDeque<(u64, i64)>,
}

impl QueueDelay {
    pub fn new(window_us: u64) -> QueueDelay {
        QueueDelay { window_us, mins: std::collections::VecDeque::new() }
    }

    /// Records a frame and returns its queueing delay in microseconds (0 for the fastest frame in the window).
    pub fn push(&mut self, arrival_us: u64, ts_us: u64) -> u64 {
        let offset = arrival_us as i64 - ts_us as i64;
        while self.mins.back().is_some_and(|&(_, o)| o >= offset) {
            self.mins.pop_back();
        }
        self.mins.push_back((arrival_us, offset));
        while self.mins.front().is_some_and(|&(t, _)| t + self.window_us < arrival_us) {
            self.mins.pop_front();
        }
        (offset - self.mins.front().map_or(offset, |&(_, o)| o)) as u64
    }

    /// The sender's clock may have restarted (new stream / video_config).
    pub fn reset(&mut self) {
        self.mins.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_delay_tracks_sliding_minimum() {
        let mut q = QueueDelay::new(10_000_000);
        // Mac clock 5 s "ahead": raw offsets are negative, only the excess counts.
        assert_eq!(q.push(1_000_000, 6_000_000), 0);
        assert_eq!(q.push(1_016_000, 6_016_000), 0);
        assert_eq!(q.push(1_084_000, 6_032_000), 52_000); // stuck in a Wi-Fi queue for 52 ms
        assert_eq!(q.push(1_085_000, 6_048_000), 37_000); // burst drains
        assert_eq!(q.push(1_086_000, 6_064_000), 22_000);
        // 10 s later the old minimum has aged out: a constantly slower path becomes the new baseline.
        assert_eq!(q.push(12_000_000, 16_990_000), 0);
        assert_eq!(q.push(12_016_000, 17_006_000), 0);
        q.reset();
        assert_eq!(q.push(20_000_000, 1), 0);
    }

    #[test]
    fn video_round_trip() {
        let msg = build_video(true, 0x0102_0304_0506_0708, 0xA0B0_C0D0, &[0, 0, 0, 1, 0x65]);
        assert_eq!(&msg[..13], &[1, 1, 2, 3, 4, 5, 6, 7, 8, 0xA0, 0xB0, 0xC0, 0xD0]);
        let Some(Frame::Video(f)) = parse(&msg) else { panic!() };
        assert!(f.is_keyframe());
        assert_eq!(f.timestamp_us, 0x0102_0304_0506_0708);
        assert_eq!(f.seq, 0xA0B0_C0D0);
        assert_eq!(f.payload, &[0, 0, 0, 1, 0x65]);
        let delta = build_video(false, 1, 2, &[]);
        let Some(Frame::Video(d)) = parse(&delta) else { panic!() };
        assert!(!d.is_keyframe());
        assert!(d.payload.is_empty());
    }

    #[test]
    fn audio_round_trip() {
        let pcm = [0x01, 0x00, 0xFF, 0xFF, 0x00, 0x80, 0xFF, 0x7F];
        let msg = build_audio(42, 48000, 2, FORMAT_I16LE, &pcm);
        assert_eq!(&msg[..13], &[0x80, 0, 0, 0, 0, 0, 0, 0, 42, 0xBB, 0x80, 2, 1]);
        let Some(Frame::Audio(a)) = parse(&msg) else { panic!() };
        assert_eq!((a.timestamp_us, a.sample_rate, a.channels, a.format), (42, 48000, 2, 1));
        assert_eq!(pcm_i16le(a.payload).collect::<Vec<_>>(), vec![1, -1, i16::MIN, i16::MAX]);
    }

    #[test]
    fn rejects_short_and_unknown() {
        assert_eq!(parse(&[0u8; 12]), None);
        let mut m = build_audio(0, 48000, 2, 1, &[]);
        m[0] = 0x81;
        assert_eq!(parse(&m), None);
    }
}
