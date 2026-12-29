package com.deskbeam.tv;

import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaFormat;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.view.Surface;
import java.nio.ByteBuffer;
import java.util.ArrayDeque;
import java.util.Arrays;
import java.util.concurrent.LinkedBlockingQueue;
import java.util.concurrent.TimeUnit;
import org.json.JSONObject;

/**
 * The {@code video} socket's pictures, decoded by the TV's hardware straight onto the surface. Compressed frames are
 * never dropped here: when the decoder is behind, the socket fills up and the Mac skips frames instead, which it can
 * do without breaking the reference chain.
 */
final class Video {
    private static final String TAG = "DeskBeam";
    private static final long ACK_NS = 150_000_000L, KEYFRAME_RETRY_NS = 500_000_000L, STATS_NS = 5_000_000_000L;

    interface Sender {
        void send(JSONObject message);
    }

    /** The last second, for whoever wants to show it. */
    interface Numbers {
        void second(int fps, int height, double mbps, double decodeMs, double queueMs);
    }

    /** A frame inside the decoder. */
    private static final class Frame {
        long pts, received; // µs, ns
        int seq;
    }

    private final Surface surface;
    private final Sender sender;
    private final Numbers numbers;
    /** A Mac wants to know what it can refer back to, a PC how much is on the way. */
    private final int ackFrames;
    private final HandlerThread thread = new HandlerThread("decoder", android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
    private final Handler handler;
    private final LinkedBlockingQueue<Integer> inputs = new LinkedBlockingQueue<>();
    private final ArrayDeque<Frame> decoding = new ArrayDeque<>();
    private volatile MediaCodec codec;
    private volatile boolean broken;
    private boolean waitingForKeyframe = true;
    private long lastKeyframeRequest;
    private String mime;
    private int width, height;

    // On the decoder thread.
    private int unacked;
    private long lastAck;

    // Statistics, under `decoding`.
    private final long[] decodeNs = new long[4096], transitNs = new long[4096];
    private int count, late;
    private long bestTransit = Long.MAX_VALUE, statsSince = System.nanoTime(), bytes;
    private int secondFrames;
    private long secondSince = System.nanoTime(), secondBytes, secondDecode, secondTransit, lastTransit;

    Video(Surface surface, int ackFrames, Sender sender, Numbers numbers) {
        this.numbers = numbers;
        this.ackFrames = ackFrames;
        this.surface = surface;
        this.sender = sender;
        thread.start();
        handler = new Handler(thread.getLooper());
    }

    /** {@code video_config}: a new decoder if the format changed. */
    void configure(JSONObject config) {
        String mime = "h264".equals(config.optString("codecType")) ? MediaFormat.MIMETYPE_VIDEO_AVC : MediaFormat.MIMETYPE_VIDEO_HEVC;
        int width = config.optInt("width"), height = config.optInt("height");
        if (codec != null && mime.equals(this.mime) && width == this.width && height == this.height) return;
        this.mime = mime;
        this.width = width;
        this.height = height;
        restart();
    }

    /** At 60 frames a second, in hardware. */
    static boolean decodes4k() {
        for (MediaCodecInfo info : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
            if (info.isEncoder() || !info.isHardwareAccelerated()) continue;
            for (String type : info.getSupportedTypes()) {
                if (type.equalsIgnoreCase(MediaFormat.MIMETYPE_VIDEO_HEVC)
                    && info.getCapabilitiesForType(type).getVideoCapabilities().areSizeAndRateSupported(3840, 2160, 60)) return true;
            }
        }
        return false;
    }

    private void restart() {
        stopCodec();
        broken = false;
        waitingForKeyframe = true;
        try {
            MediaFormat format = MediaFormat.createVideoFormat(mime, width, height);
            format.setInteger(MediaFormat.KEY_LOW_LATENCY, 1);
            format.setInteger("vdec-lowlatency", 1); // MediaTek's own name for it
            format.setInteger(MediaFormat.KEY_PRIORITY, 0);
            // A keyframe can be a couple of megabytes; the default is sized for films.
            format.setInteger(MediaFormat.KEY_MAX_INPUT_SIZE, 6 << 20);
            format.setInteger(MediaFormat.KEY_COLOR_STANDARD, MediaFormat.COLOR_STANDARD_BT709);
            format.setInteger(MediaFormat.KEY_COLOR_RANGE, MediaFormat.COLOR_RANGE_LIMITED);
            format.setInteger(MediaFormat.KEY_COLOR_TRANSFER, MediaFormat.COLOR_TRANSFER_SDR_VIDEO);
            MediaCodec made = MediaCodec.createDecoderByType(mime);
            codec = made;
            made.setCallback(new Callback(), handler);
            made.configure(format, surface, null, 0);
            made.start();
            Log.i(TAG, "decoder " + made.getName() + " " + width + "x" + height);
        } catch (Exception e) {
            Log.e(TAG, "decoder did not start", e);
            broken = true;
        }
    }

    /** One media message: the 13-byte header of protocol §3 and an Annex B access unit. */
    void frame(byte[] data, int offset, int length) throws InterruptedException {
        long now = System.nanoTime();
        if (length <= 13 || (data[offset] & 0x80) != 0 || mime == null) return;
        ByteBuffer header = ByteBuffer.wrap(data, offset, 13);
        boolean key = (header.get() & 1) != 0;
        long pts = header.getLong();
        int seq = header.getInt();
        if (broken) restart();
        if (waitingForKeyframe && !key) {
            requestKeyframe(now);
            return;
        }
        // Waits when the decoder has no room: back-pressure all the way to the Mac.
        Integer index;
        while ((index = inputs.poll(100, TimeUnit.MILLISECONDS)) == null) {
            if (broken || System.nanoTime() - now > 2_000_000_000L) {
                Log.w(TAG, "decoder takes no input");
                broken = true;
                return;
            }
        }
        try {
            ByteBuffer input = codec.getInputBuffer(index);
            int size = length - 13;
            if (input == null || input.capacity() < size) throw new IllegalStateException("no room for " + size + " bytes");
            input.clear();
            input.put(data, offset + 13, size);
            Frame frame = new Frame();
            frame.pts = pts;
            frame.seq = seq;
            frame.received = now;
            synchronized (decoding) {
                decoding.add(frame);
                bytes += size;
                secondBytes += size;
                long transit = now - pts * 1000;
                bestTransit = Math.min(bestTransit, transit);
                lastTransit = transit;
                if (count < transitNs.length) transitNs[count] = transit;
            }
            codec.queueInputBuffer(index, 0, size, pts, key ? MediaCodec.BUFFER_FLAG_KEY_FRAME : 0);
            waitingForKeyframe = false;
        } catch (IllegalStateException e) {
            Log.w(TAG, "decoder failed", e);
            broken = true;
            requestKeyframe(now);
        }
    }

    private void requestKeyframe(long now) {
        if (now - lastKeyframeRequest < KEYFRAME_RETRY_NS) return;
        lastKeyframeRequest = now;
        sender.send(Json.of("type", "request_keyframe"));
    }

    private void stopCodec() {
        if (codec != null) {
            codec.release();
            codec = null;
        }
        inputs.clear();
        synchronized (decoding) {
            decoding.clear();
        }
    }

    void release() {
        stopCodec();
        thread.quitSafely();
    }

    private final class Callback extends MediaCodec.Callback {
        @Override
        public void onInputBufferAvailable(MediaCodec c, int index) {
            if (c == codec) inputs.add(index);
        }

        @Override
        public void onOutputBufferAvailable(MediaCodec c, int index, MediaCodec.BufferInfo info) {
            long now = System.nanoTime();
            try {
                // Shown at once. Two within one refresh: SurfaceFlinger keeps the newer.
                c.releaseOutputBuffer(index, now);
            } catch (IllegalStateException e) {
                return; // released meanwhile
            }
            Frame done = null;
            synchronized (decoding) {
                // No B-frames: they come out in the order they went in.
                for (Frame f; (f = decoding.peek()) != null && f.pts <= info.presentationTimeUs; ) done = decoding.poll();
                if (done == null) return;
                if (count < decodeNs.length) decodeNs[count++] = now - done.received;
                if (now - done.received > 33_000_000) late++;
                secondFrames++;
                secondDecode += now - done.received;
                secondTransit += lastTransit;
                if (now - secondSince > 1_000_000_000L) second(now);
                if (now - statsSince > STATS_NS) stats(now);
            }
            if (++unacked >= ackFrames || now - lastAck > ACK_NS) {
                unacked = 0;
                lastAck = now;
                sender.send(Json.of("type", "frame_ack", "seq", done.seq & 0xFFFFFFFFL));
            }
        }

        @Override
        public void onError(MediaCodec c, MediaCodec.CodecException e) {
            Log.w(TAG, "decoder error " + e.getDiagnosticInfo());
            if (c == codec) broken = true;
        }

        @Override
        public void onOutputFormatChanged(MediaCodec c, MediaFormat format) {
            Log.i(TAG, "output " + format);
        }
    }

    private void second(long now) {
        double seconds = (now - secondSince) / 1e9, frames = secondFrames;
        numbers.second((int) Math.round(frames / seconds), height, secondBytes * 8 / seconds / 1e6, secondDecode / frames / 1e6,
            (secondTransit / frames - bestTransit) / 1e6);
        secondFrames = 0;
        secondBytes = secondDecode = secondTransit = 0;
        secondSince = now;
    }

    /** Transit is against the best seen: the two clocks have nothing in common but their speed. */
    private void stats(long now) {
        long[] decode = Arrays.copyOf(decodeNs, count), transit = Arrays.copyOf(transitNs, count);
        Arrays.sort(decode);
        Arrays.sort(transit);
        double seconds = (now - statsSince) / 1e9;
        Log.i(TAG, String.format(java.util.Locale.ROOT,
            "%.1f fps, %.1f Mbit/s, decode p50 %.1f p95 %.1f max %.1f ms (%d late), network queue p50 %.1f p95 %.1f max %.1f ms",
            count / seconds, bytes * 8 / seconds / 1e6, at(decode, .5, 0), at(decode, .95, 0), at(decode, 1, 0), late,
            at(transit, .5, bestTransit), at(transit, .95, bestTransit), at(transit, 1, bestTransit)));
        count = late = 0;
        bytes = 0;
        statsSince = now;
    }

    private static double at(long[] sorted, double q, long base) {
        return (sorted[(int) (q * (sorted.length - 1))] - base) / 1e6;
    }
}
