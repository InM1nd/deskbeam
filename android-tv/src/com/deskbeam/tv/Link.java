package com.deskbeam.tv;

import android.content.Context;
import android.content.SharedPreferences;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.provider.Settings;
import android.util.Log;
import android.view.Surface;
import java.io.IOException;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.json.JSONArray;
import org.json.JSONObject;

/**
 * Finds the Mac, keeps the control connection (protocol §2) and runs the media sockets of a share (§3, §4). Lives
 * while the app is on screen: a TV showing something else is not a place to share to.
 */
final class Link {
    private static final String TAG = "DeskBeam", SERVICE = "_deskbeam._tcp";
    private static final int PING_MS = 5_000, SILENCE_MS = 16_000;

    enum State { SEARCHING, UNPAIRED, PAIRING, PAIR_FAILED, PAIR_INACTIVE, FORGOTTEN, OLD_MAC, CONNECTING, READY }

    /** Called on the link's threads. */
    interface Listener {
        void state(State state, String mac);

        void picture(int width, int height);

        void streamEnded();
    }

    private static final class Mac {
        String id, host;
        int port;
        NsdServiceInfo info;
    }

    private final Context context;
    private final SharedPreferences prefs;
    private final Listener listener;
    private final String clientId;
    private final Map<String, Mac> found = new LinkedHashMap<>();
    private String code;
    private volatile boolean closed;
    private Conn control;
    private Share share;
    private Surface surface;
    private NsdManager nsd;
    private NsdManager.DiscoveryListener discovery;

    Link(Context context, Listener listener) {
        this.context = context;
        this.listener = listener;
        prefs = context.getSharedPreferences("link", Context.MODE_PRIVATE);
        String id = prefs.getString("clientId", null);
        if (id == null) prefs.edit().putString("clientId", id = UUID.randomUUID().toString()).apply();
        clientId = id;
    }

    void start() {
        discover();
        new Thread(this::run, "control").start();
    }

    void close() {
        closed = true;
        try {
            nsd.stopServiceDiscovery(discovery);
        } catch (IllegalArgumentException ignored) { // never started
        }
        // Off the main thread: a goodbye is network traffic.
        new Thread(() -> {
            stopShare(true);
            synchronized (this) {
                if (control != null) control.close();
                notifyAll();
            }
        }, "goodbye").start();
    }

    synchronized void pair(String code) {
        this.code = code;
        if (control != null) control.close();
        notifyAll();
    }

    /** Null while there is nothing to draw on. */
    synchronized void setSurface(Surface surface) {
        this.surface = surface;
    }

    /** The user pressed Back: the Mac stops sharing. */
    void endShare() {
        new Thread(() -> stopShare(true), "viewer-closed").start();
    }

    // Finding the Mac

    private void discover() {
        nsd = context.getSystemService(NsdManager.class);
        discovery = new NsdManager.DiscoveryListener() {
            @Override
            public void onServiceFound(NsdServiceInfo info) {
                resolve(info, 0);
            }

            @Override
            public void onServiceLost(NsdServiceInfo info) {
                // Kept: a Mac that left the air is found by a failed connection, one that moved is announced again.
            }

            @Override
            public void onStartDiscoveryFailed(String type, int error) {
                Log.w(TAG, "discovery failed: " + error);
            }

            @Override
            public void onStopDiscoveryFailed(String type, int error) {}

            @Override
            public void onDiscoveryStarted(String type) {}

            @Override
            public void onDiscoveryStopped(String type) {}
        };
        nsd.discoverServices(SERVICE, NsdManager.PROTOCOL_DNS_SD, discovery);
    }

    @SuppressWarnings("deprecation") // the replacement needs Android 14
    private void resolve(NsdServiceInfo info, int attempt) {
        if (closed) return;
        nsd.resolveService(info, new NsdManager.ResolveListener() {
            @Override
            public void onResolveFailed(NsdServiceInfo failed, int error) {
                Log.w(TAG, "resolve failed: " + error);
                if (attempt < 5) new android.os.Handler(context.getMainLooper()).postDelayed(() -> resolve(info, attempt + 1), 1000);
            }

            @Override
            public void onServiceResolved(NsdServiceInfo r) {
                byte[] id = r.getAttributes().get("id");
                InetAddress address = r.getHost();
                if (android.os.Build.VERSION.SDK_INT >= 34) {
                    for (InetAddress a : r.getHostAddresses()) if (a instanceof Inet4Address) address = a;
                }
                if (id == null || address == null) return;
                Mac mac = new Mac();
                mac.id = new String(id, java.nio.charset.StandardCharsets.UTF_8);
                mac.host = address.getHostAddress();
                mac.port = r.getPort();
                mac.info = info;
                Log.i(TAG, "found a Mac on port " + mac.port);
                synchronized (Link.this) {
                    found.put(mac.id, mac);
                    Link.this.notifyAll();
                }
            }
        });
    }

    // Control connection

    private void run() {
        int failures = 0;
        while (!closed) {
            String pairWith;
            synchronized (this) {
                pairWith = code;
                code = null;
            }
            if (pairWith != null) {
                if (!tryPairing(pairWith)) sleep(60_000, true);
                failures = 0;
                continue;
            }
            // ponytail: one Mac per TV; pairing another replaces it. A list, if a second Mac ever shows up.
            String id = prefs.getString("macId", null), name = prefs.getString("macName", "Mac"), secret = prefs.getString("secret", null);
            if (id == null || secret == null) {
                boolean any;
                synchronized (this) {
                    any = !found.isEmpty();
                }
                listener.state(any ? State.UNPAIRED : State.SEARCHING, null);
                sleep(60_000, false);
                continue;
            }
            listener.state(failures < 2 ? State.CONNECTING : State.SEARCHING, name);
            try {
                Mac mac;
                synchronized (this) {
                    mac = found.get(id);
                }
                // Where it was last time, until discovery answers.
                String host = mac != null ? mac.host : prefs.getString("host", null);
                int port = mac != null ? mac.port : prefs.getInt("port", 0);
                if (host == null) throw new IOException("no address yet");
                Conn conn = Conn.open(host, port, clientId, id, Noise.hex(secret), null);
                failures = 0;
                serve(conn, null);
            } catch (Conn.Rejected e) {
                Log.w(TAG, e.getMessage());
                listener.state(State.FORGOTTEN, name);
                sleep(15_000, true);
                continue;
            } catch (Conn.OldMac e) {
                listener.state(State.OLD_MAC, name);
                sleep(10_000, true);
                continue;
            } catch (IOException e) {
                Log.i(TAG, "control: " + e);
            }
            failures++;
            // Discovery does not tell when a Mac comes back at another address: ask.
            synchronized (this) {
                if (found.get(id) != null) resolve(found.get(id).info, 5);
            }
            sleep(Math.min(5_000, 500 << Math.min(failures, 4)), false);
        }
    }

    /** Until the time is up, a code is entered or — unless {@code codeOnly} — a Mac is found. */
    private synchronized void sleep(long ms, boolean codeOnly) {
        long until = System.nanoTime() + ms * 1_000_000;
        try {
            for (long left; !closed && code == null && (left = (until - System.nanoTime()) / 1_000_000) > 0; ) {
                wait(left);
                if (!codeOnly) return;
            }
        } catch (InterruptedException ignored) {
        }
    }

    /** Every Mac in sight is asked whether it is pairing; only one that is gets to see the handshake. */
    private boolean tryPairing(String pairWith) {
        listener.state(State.PAIRING, null);
        List<Mac> macs;
        synchronized (this) {
            macs = new ArrayList<>(found.values());
        }
        State result = State.PAIR_INACTIVE;
        for (Mac mac : macs) {
            try {
                serve(Conn.open(mac.host, mac.port, clientId, null, null, pairWith), pairWith);
                return true;
            } catch (Conn.OldMac e) {
                result = State.OLD_MAC;
            } catch (Conn.Rejected e) {
                if (!"pairing_inactive".equals(e.reason)) result = State.PAIR_FAILED;
            } catch (IOException e) {
                Log.w(TAG, "pairing: " + e);
            }
        }
        listener.state(result, null);
        return false;
    }

    /** One control connection, to its end. Throws only while pairing, before the Mac accepted. */
    private void serve(Conn conn, String pairing) throws IOException {
        synchronized (this) {
            control = conn;
        }
        boolean accepted = false;
        Thread pinger = null;
        try {
            String name = Settings.Global.getString(context.getContentResolver(), Settings.Global.DEVICE_NAME);
            android.graphics.Point size = size();
            conn.setReadTimeout(SILENCE_MS);
            conn.send(Json.of("type", "hello", "role", "control", "clientName", name == null || name.isEmpty() ? "TV" : name,
                "version", version(context), "screenWidth", size.x, "screenHeight", size.y, "devicePixelRatio", 1.0,
                "codecs", new JSONArray().put("hevc").put("h264"), "host", Json.of("available", false, "secureDesktop", false),
                "deviceType", "tv", "maxFps", 60));
            pinger = new Thread(() -> {
                try {
                    while (true) {
                        Thread.sleep(PING_MS);
                        conn.send(Json.of("type", "ping", "ts", System.currentTimeMillis()));
                    }
                } catch (IOException | InterruptedException e) {
                    conn.close();
                }
            }, "ping");
            pinger.start();
            while (!closed) {
                conn.read();
                if (conn.kind != Conn.JSON) throw new IOException("media on the control socket");
                JSONObject message = conn.json();
                switch (message.optString("type")) {
                    case "pair_ok":
                        if (pairing == null || Noise.hex(message.optString("sharedSecret")).length != 32) throw new IOException("unexpected pair_ok");
                        prefs.edit().putString("secret", message.optString("sharedSecret")).commit();
                        // fall through
                    case "auth_ok":
                        accepted = true;
                        prefs.edit().putString("macId", conn.welcome.deviceId).putString("macName", conn.welcome.deviceName)
                            .putString("host", conn.host()).putInt("port", conn.port()).apply();
                        listener.state(State.READY, conn.welcome.deviceName);
                        break;
                    case "stream_start":
                        startShare(conn, message);
                        break;
                    case "stream_stop":
                        stopShare(false);
                        break;
                    default: // pong, stream_options, clipboard: nothing for a TV to do
                }
            }
        } catch (IOException e) {
            if (pairing != null && !accepted) throw e;
            Log.i(TAG, "control ended: " + e);
        } finally {
            if (pinger != null) pinger.interrupt();
            conn.close();
            stopShare(false);
            synchronized (this) {
                control = null;
            }
        }
    }

    static String version(Context context) {
        try {
            return context.getPackageManager().getPackageInfo(context.getPackageName(), 0).versionName;
        } catch (android.content.pm.PackageManager.NameNotFoundException e) {
            return "";
        }
    }

    /**
     * What the Mac should send. 1440p: sharper than 1080p on a 4K panel, and still 7 ms in the decoder and a steady
     * 60 fps over Wi-Fi (TCL G08). {@code am start … --ei height 2160} tries another size.
     */
    private android.graphics.Point size() {
        int height = prefs.getInt("height", 1440);
        return new android.graphics.Point(height * 16 / 9, height);
    }

    void setHeight(int height) {
        prefs.edit().putInt("height", height).commit();
    }

    // Share

    /** The media sockets of one share, a thread each. */
    private final class Share {
        final Conn control;
        final String token, host;
        final int port;
        final Surface surface;
        volatile boolean over;
        Conn video, audio;

        Share(Conn control, JSONObject start, Surface surface) {
            this.control = control;
            token = start.optString("sessionToken");
            host = control.host();
            port = start.optInt("wsPort", control.port());
            this.surface = surface;
        }

        void start() {
            new Thread(this::video, "video").start();
            new Thread(this::audio, "audio").start();
        }

        private Conn open(String role) throws IOException {
            Conn conn = Conn.open(host, port, clientId, control.welcome.deviceId, Noise.hex(prefs.getString("secret", "")), null);
            conn.send(Json.of("type", "hello", "role", role, "sessionToken", token));
            synchronized (this) {
                if (role.equals("video")) video = conn;
                else audio = conn;
                if (over) conn.close();
            }
            return conn;
        }

        private void video() {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_DISPLAY);
            Video decoder = null;
            try {
                Conn conn = open("video");
                // Acks and requests leave the decoder's thread through a queue: a full socket must not stall the picture.
                java.util.concurrent.ExecutorService sender = java.util.concurrent.Executors.newSingleThreadExecutor();
                try {
                    decoder = new Video(surface, message -> sender.execute(() -> {
                        try {
                            conn.send(message);
                        } catch (IOException e) {
                            conn.close();
                        }
                    }));
                    while (!over) {
                        conn.read();
                        if (conn.kind == Conn.MEDIA) {
                            decoder.frame(conn.data, conn.offset, conn.length);
                            continue;
                        }
                        JSONObject message = conn.json();
                        if (!"video_config".equals(message.optString("type"))) continue;
                        int width = message.optInt("width"), height = message.optInt("height");
                        if (width < 16 || height < 16 || width > 8192 || height > 8192) throw new IOException("bad size");
                        decoder.configure(message);
                        listener.picture(width, height);
                    }
                } finally {
                    if (decoder != null) decoder.release();
                    sender.shutdown();
                }
            } catch (IOException | InterruptedException e) {
                if (!over) Log.w(TAG, "video ended: " + e);
            }
            // The picture is the share: without it the Mac has nobody watching.
            if (!over) stopShare(true);
        }

        private void audio() {
            android.os.Process.setThreadPriority(android.os.Process.THREAD_PRIORITY_URGENT_AUDIO);
            Sound sound = new Sound();
            try {
                Conn conn = open("audio");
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

        synchronized void stop() {
            over = true;
            if (video != null) video.close();
            if (audio != null) audio.close();
        }
    }

    private void startShare(Conn conn, JSONObject message) {
        stopShare(false);
        Share started;
        synchronized (this) {
            if (surface == null || closed) {
                started = null;
            } else {
                started = share = new Share(conn, message, surface);
            }
        }
        if (started != null) started.start();
        else sendViewerClosed(conn);
    }

    private void stopShare(boolean tellMac) {
        Share ended;
        synchronized (this) {
            ended = share;
            share = null;
        }
        if (ended == null) return;
        if (tellMac) sendViewerClosed(ended.control);
        ended.stop();
        listener.streamEnded();
    }

    private static void sendViewerClosed(Conn conn) {
        try {
            conn.send(Json.of("type", "viewer_closed"));
        } catch (IOException ignored) { // gone: the Mac noticed by itself
        }
    }
}
