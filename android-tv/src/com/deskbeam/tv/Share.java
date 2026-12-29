package com.deskbeam.tv;

import android.util.Log;
import android.view.Surface;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import org.json.JSONObject;

/** One share on the screen: plays its media sockets, each on the caller's thread. */
final class Share {
    private static final String TAG = "DeskBeam";
    private final Screen screen;
    private final Surface surface;
    private final int ackFrames;
    private final List<Conn> conns = new ArrayList<>();
    final Runnable goodbye;
    volatile boolean over;

    Share(Screen screen, Surface surface, int ackFrames, Runnable goodbye) {
        this.screen = screen;
        this.surface = surface;
        this.ackFrames = ackFrames;
        this.goodbye = goodbye;
    }

    private synchronized void add(Conn conn) {
        conns.add(conn);
        if (over) conn.close();
    }

    synchronized void stop() {
        over = true;
        for (Conn conn : conns) conn.close();
    }

    /** Until the socket closes; the share ends with it. */
    void video(Conn conn) {
        add(conn);
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
        // Acks and requests leave the decoder's thread through a queue: a full socket must not stall the picture.
        ExecutorService sender = Executors.newSingleThreadExecutor();
        Video decoder = new Video(surface, ackFrames, message -> sender.execute(() -> {
            try {
                conn.send(message);
            } catch (IOException e) {
                conn.close();
            }
        }), screen::numbers);
        try {
            while (!over) {
                conn.read();
                if (conn.kind == Conn.MEDIA) {
                    decoder.frame(conn.data, conn.offset, conn.length);
                    continue;
                }
                JSONObject message = conn.json();
                String type = message.optString("type");
                if (!type.equals("video_config") && !type.equals("pc_config")) continue;
                int width = message.optInt("width"), height = message.optInt("height");
                if (width < 16 || height < 16 || width > 8192 || height > 8192) throw new IOException("bad size");
                decoder.configure(message);
                screen.picture(width, height);
            }
        } catch (IOException | InterruptedException e) {
            if (!over) Log.w(TAG, "video ended: " + e);
        } finally {
            decoder.release();
            sender.shutdown();
        }
        // The picture is the share: without it the sender has nobody watching.
        screen.end(this, true);
    }

    void audio(Conn conn) {
        add(conn);
        android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO);
        Sound sound = new Sound();
        try {
            while (!over) {
                conn.read();
                if (conn.kind == Conn.MEDIA) sound.packet(conn.data, conn.offset, conn.length);
            }
        } catch (IOException e) {
            if (!over) Log.w(TAG, "audio ended: " + e);
        } finally {
            sound.release();
        }
    }
}
