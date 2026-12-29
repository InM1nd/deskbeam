package com.deskbeam.tv;

import android.view.Surface;

/** The one picture this TV can show, whoever sends it. A new share takes the place of the one before. */
final class Screen {
    /** Called on the shares' threads. */
    interface Listener {
        void picture(int width, int height);

        void streamEnded();

        void numbers(int fps, int height, double mbps, double decodeMs, double queueMs);
    }

    private final Listener listener;
    private Surface surface;
    private Share share;
    /** The sender wants its numbers over the picture. */
    private volatile boolean stats;

    Screen(Listener listener) {
        this.listener = listener;
    }

    /** Null while there is nothing to draw on. */
    synchronized void setSurface(Surface surface) {
        this.surface = surface;
    }

    /**
     * A share for a sender whose stream is about to come, or null when there is nothing to draw on. {@code goodbye}
     * tells the sender that nobody watches any more.
     */
    Share begin(int ackFrames, Runnable goodbye) {
        end(null, true);
        stats = false;
        synchronized (this) {
            return share = surface == null ? null : new Share(this, surface, ackFrames, goodbye);
        }
    }

    /** Ends {@code which} if it is still on, or whatever is on for null. */
    void end(Share which, boolean tellSender) {
        Share ended;
        synchronized (this) {
            if (share == null || (which != null && which != share)) return;
            ended = share;
            share = null;
        }
        if (tellSender) ended.goodbye.run();
        ended.stop();
        listener.streamEnded();
    }

    void setStats(boolean on) {
        stats = on;
    }

    void numbers(int fps, int height, double mbps, double decodeMs, double queueMs) {
        listener.numbers(stats ? fps : -1, height, mbps, decodeMs, queueMs);
    }

    void picture(int width, int height) {
        listener.picture(width, height);
    }
}
