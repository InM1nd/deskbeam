package com.deskbeam.tv;

import android.view.Surface;

/** The one picture this TV can show, whoever sends it. A new share takes the place of the one before. */
final class Screen {
    /** Called on the shares' threads. */
    interface Listener {
        void picture(int width, int height);

        void streamEnded();
    }

    private final Listener listener;
    private Surface surface;
    private Share share;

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

    void picture(int width, int height) {
        listener.picture(width, height);
    }
}
