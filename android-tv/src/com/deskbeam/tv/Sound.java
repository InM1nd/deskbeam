package com.deskbeam.tv;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioTrack;
import android.util.Log;

/**
 * The {@code audio} socket's PCM, played as it comes. The track's own buffer is the jitter buffer: it starts with a
 * cushion of silence, and what a stall left piled up is cut once it proves unnecessary, so sound stays with the picture.
 *
 * ponytail: a cut is a jump without a crossfade; port audio_ring.rs if it is ever heard.
 */
final class Sound {
    private static final int CUSHION_MS = 40, SPARE_MS = 55, MAX_MS = 200;
    private static final long WINDOW_NS = 2_000_000_000L;
    private AudioTrack track;
    private int rate, frameBytes, underruns, cutFrames;
    /** Frames written, and the least that were waiting at any moment of the current window. */
    private long written, least, windowEnd, lastLog = System.nanoTime();
    private int skip;

    /** One media message: the 13-byte audio header of protocol §3 and Int16LE samples. */
    void packet(byte[] data, int offset, int length) {
        if (length <= 13 || (data[offset] & 0xFF) != 0x80 || data[offset + 12] != 1) return;
        int rate = (data[offset + 9] & 0xFF) << 8 | data[offset + 10] & 0xFF, channels = data[offset + 11];
        if (rate < 8000 || (channels != 1 && channels != 2)) return;
        if (track == null || rate != this.rate || channels * 2 != frameBytes) open(rate, channels);
        long now = System.nanoTime();
        int ran = track.getUnderrunCount();
        long waiting = written - (track.getPlaybackHeadPosition() & 0xFFFFFFFFL);
        if (ran != underruns || waiting <= 0) {
            underruns = ran;
            cushion();
            newWindow(now);
        } else {
            least = Math.min(least, waiting);
            if (now > windowEnd) {
                // Never needed in two seconds: only delay.
                if (least > ms(SPARE_MS)) skip = (int) (least - ms(CUSHION_MS));
                newWindow(now);
            }
        }
        int frames = (length - 13) / frameBytes, cut = Math.min(frames, skip);
        skip -= cut;
        int size = (frames - cut) * frameBytes, took = size == 0 ? 0 : track.write(data, offset + 13 + cut * frameBytes, size, AudioTrack.WRITE_NON_BLOCKING);
        if (took > 0) written += took / frameBytes;
        cutFrames += frames - Math.max(0, took) / frameBytes;
        if (now - lastLog > 5_000_000_000L) {
            lastLog = now;
            Log.i("DeskBeam", "sound: " + waiting * 1000 / rate + " ms waiting, " + underruns + " underruns, " + cutFrames * 1000L / rate
                + " ms cut, mode " + track.getPerformanceMode());
        }
    }

    private int ms(int ms) {
        return rate * ms / 1000;
    }

    private void newWindow(long now) {
        least = Long.MAX_VALUE;
        windowEnd = now + WINDOW_NS;
    }

    private void open(int rate, int channels) {
        release();
        this.rate = rate;
        frameBytes = channels * 2;
        int mask = channels == 2 ? AudioFormat.CHANNEL_OUT_STEREO : AudioFormat.CHANNEL_OUT_MONO;
        int min = AudioTrack.getMinBufferSize(rate, mask, AudioFormat.ENCODING_PCM_16BIT);
        track = new AudioTrack.Builder()
            .setAudioAttributes(new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_GAME) // the usage the low-latency path is meant for
                .setContentType(AudioAttributes.CONTENT_TYPE_MOVIE).build())
            .setAudioFormat(new AudioFormat.Builder().setSampleRate(rate).setChannelMask(mask).setEncoding(AudioFormat.ENCODING_PCM_16BIT).build())
            .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
            .setBufferSizeInBytes(Math.max(min, ms(MAX_MS) * frameBytes))
            .build();
        track.setBufferSizeInFrames(ms(MAX_MS));
        written = 0;
        underruns = skip = 0;
        cushion();
        newWindow(System.nanoTime());
        track.play();
    }

    private void cushion() {
        int took = track.write(new byte[ms(CUSHION_MS) * frameBytes], 0, ms(CUSHION_MS) * frameBytes, AudioTrack.WRITE_NON_BLOCKING);
        if (took > 0) written += took / frameBytes;
    }

    void release() {
        if (track != null) track.release();
        track = null;
    }
}
