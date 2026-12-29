package com.deskbeam.tv;

import android.content.Context;
import android.content.SharedPreferences;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.util.Log;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.security.GeneralSecurityException;
import java.security.SecureRandom;
import java.util.concurrent.Semaphore;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * PCs that show their screen here (protocol §7). The TV listens, on screen only, and the PC dials: Windows then needs
 * no firewall rule. Works without any Mac.
 */
final class Pcs implements Conn.Gate {
    private static final String TAG = "DeskBeam", SERVICE = "_deskbeam-tv._tcp", ALPHABET = "23456789ABCDEFGHJKMNPQRSTVWXYZ";
    private static final int PORT = 57821, SILENCE_MS = 7_000, CODE_MS = 300_000, CODE_TRIES = 5;

    /** Called on the connections' threads. */
    interface Listener {
        /** A PC used the code: it is spent. */
        void paired(String pc);
    }

    private final Context context;
    private final SharedPreferences prefs;
    private final Screen screen;
    private final Listener listener;
    private final String id;
    private final SecureRandom random = new SecureRandom();
    /** Connections that have not proven anything yet. */
    private final Semaphore strangers = new Semaphore(8);
    private NsdManager nsd;
    private NsdManager.RegistrationListener registration;
    private ServerSocket server;
    private volatile boolean closed;

    // Under this.
    private String code;
    private long codeUntil;
    private int codeTries;
    /** The current share, who may send to it, and with which token. */
    private Share share;
    private String shareClient, shareToken;

    Pcs(Context context, Screen screen, Listener listener) {
        this.context = context;
        this.screen = screen;
        this.listener = listener;
        prefs = context.getSharedPreferences("pcs", Context.MODE_PRIVATE);
        String id = prefs.getString("id", null);
        if (id == null) prefs.edit().putString("id", id = hex(6)).apply();
        this.id = id;
    }

    void start() {
        new Thread(this::listen, "pcs").start();
    }

    void close() {
        closed = true;
        synchronized (this) {
            try {
                if (server != null) server.close();
            } catch (IOException ignored) {
            }
            if (registration != null) nsd.unregisterService(registration);
            registration = null;
        }
    }

    /** The name of a PC that may share here, or null. */
    String known() {
        String name = null;
        for (String key : prefs.getAll().keySet()) {
            if (key.startsWith("pc:")) name = pc(key.substring(3)).optString("name");
        }
        return name;
    }

    /** A new code to type on the PC; the one before it is void. */
    synchronized String newCode() {
        StringBuilder s = new StringBuilder();
        for (int i = 0; i < 12; i++) s.append(ALPHABET.charAt(random.nextInt(ALPHABET.length())));
        codeUntil = System.nanoTime() + CODE_MS * 1_000_000L;
        codeTries = CODE_TRIES;
        return code = s.toString();
    }

    synchronized void dropCode() {
        code = null;
    }

    private synchronized boolean pairing() {
        if (code != null && (codeTries <= 0 || System.nanoTime() - codeUntil > 0)) code = null;
        return code != null;
    }

    private JSONObject pc(String clientId) {
        try {
            return new JSONObject(prefs.getString("pc:" + clientId, "{}"));
        } catch (JSONException e) {
            return new JSONObject();
        }
    }

    // Conn.Gate

    @Override
    public JSONObject welcome() {
        return Json.of("type", "welcome", "v", 3, "deviceId", id, "deviceName", Link.deviceName(context), "pairingActive", pairing());
    }

    @Override
    public byte[] key(String clientId, boolean pairing) throws IOException, GeneralSecurityException {
        if (pairing) {
            synchronized (this) {
                if (!pairing()) throw new Conn.Rejected("pairing_inactive");
                // Counted before the answer: tries in parallel are tries too.
                codeTries--;
                return Noise.pairingPsk(code);
            }
        }
        String secret = pc(clientId).optString("secret");
        if (secret.length() != 64) throw new Conn.Rejected("unknown_client");
        return Noise.hex(secret);
    }

    @Override
    public void wrongKey(boolean pairing) {
        Log.w(TAG, "a PC came with a wrong " + (pairing ? "code" : "key"));
    }

    // Connections

    private void listen() {
        try {
            ServerSocket made = new ServerSocket();
            made.setReuseAddress(true);
            synchronized (this) {
                server = made;
                if (closed) return;
            }
            made.bind(new InetSocketAddress(PORT));
            register();
            while (!closed) {
                Socket socket = made.accept();
                if (!strangers.tryAcquire()) {
                    socket.close();
                    continue;
                }
                new Thread(() -> serve(socket), "pc").start();
            }
        } catch (IOException e) {
            if (!closed) Log.w(TAG, "listening for PCs: " + e);
        }
    }

    private synchronized void register() {
        if (closed) return;
        NsdServiceInfo info = new NsdServiceInfo();
        // Not the TV's name: Android 14 refuses it when any other app announces anything under that name.
        info.setServiceName("DeskBeam " + id);
        info.setServiceType(SERVICE);
        info.setPort(PORT);
        info.setAttribute("v", "3");
        info.setAttribute("name", Link.deviceName(context));
        info.setAttribute("id", id);
        registration = new NsdManager.RegistrationListener() {
            @Override
            public void onRegistrationFailed(NsdServiceInfo info, int error) {
                Log.w(TAG, "announcing failed: " + error);
                synchronized (Pcs.this) {
                    if (registration == this) registration = null; // unregistering it would throw
                }
            }

            @Override
            public void onUnregistrationFailed(NsdServiceInfo info, int error) {}

            @Override
            public void onServiceRegistered(NsdServiceInfo info) {
                Log.i(TAG, "PCs can find this TV");
            }

            @Override
            public void onServiceUnregistered(NsdServiceInfo info) {}
        };
        nsd = context.getSystemService(NsdManager.class);
        nsd.registerService(info, NsdManager.PROTOCOL_DNS_SD, registration);
    }

    private void serve(Socket socket) {
        boolean stranger = true;
        try (Conn conn = Conn.accept(socket, this)) {
            conn.read(); // decrypts: only now is it the PC, not a recording of it
            strangers.release();
            stranger = false;
            JSONObject hello = conn.kind == Conn.JSON ? conn.json() : new JSONObject();
            if (!"hello".equals(hello.optString("type"))) throw new IOException("no hello");
            String role = hello.optString("role");
            if (role.equals("control")) {
                control(conn, hello.optString("clientName", "PC"));
                return;
            }
            Share target;
            synchronized (this) {
                boolean fits = share != null && !conn.pairing && conn.clientId.equals(shareClient) && shareToken.equals(hello.optString("sessionToken"));
                target = fits ? share : null;
            }
            if (target == null) throw new IOException("no such session");
            conn.setReadTimeout(0); // a still picture sends nothing; the control connection tells whether the PC lives
            if (role.equals("pc_video")) target.video(conn);
            else if (role.equals("pc_audio")) target.audio(conn);
        } catch (IOException e) {
            Log.i(TAG, "PC connection: " + e);
        } finally {
            if (stranger) strangers.release();
        }
    }

    private void control(Conn conn, String name) throws IOException {
        if (conn.pairing) {
            synchronized (this) {
                if (code == null) throw new IOException("the code is spent");
                code = null;
            }
            String secret = hex(32);
            prefs.edit().putString("pc:" + conn.clientId, Json.of("name", name, "secret", secret).toString()).commit();
            conn.send(Json.of("type", "pair_ok", "sharedSecret", secret, "deviceId", id, "deviceName", Link.deviceName(context)));
            listener.paired(name);
        } else {
            conn.send(Json.of("type", "auth_ok", "deviceId", id, "deviceName", Link.deviceName(context)));
        }
        conn.setReadTimeout(SILENCE_MS);
        Share mine = null;
        try {
            while (!closed) {
                conn.read();
                if (conn.kind != Conn.JSON) throw new IOException("media on the control socket");
                JSONObject message = conn.json();
                switch (message.optString("type")) {
                    case "ping":
                        conn.send(Json.of("type", "pong", "ts", message.optLong("ts")));
                        break;
                    case "share_start":
                        mine = begin(conn, message.optBoolean("audio", true));
                        screen.setStats(message.optBoolean("stats"));
                        break;
                    case "share_options":
                        if (mine != null && !mine.over) screen.setStats(message.optBoolean("stats"));
                        break;
                    case "pc_stop":
                    case "pc_error":
                        screen.end(mine, false);
                        return;
                    default:
                }
            }
        } finally {
            if (mine != null) screen.end(mine, false);
        }
    }

    private Share begin(Conn conn, boolean audio) throws IOException {
        Share made = screen.begin(1, () -> new Thread(() -> {
            try {
                conn.send(Json.of("type", "pc_stop"));
            } catch (IOException ignored) { // gone: the PC noticed by itself
            }
        }, "pc-stop").start());
        if (made == null) {
            conn.send(Json.of("type", "pc_error", "reason", "internal", "message", "The TV is not ready yet."));
            return null;
        }
        String token = hex(16);
        synchronized (this) {
            share = made;
            shareClient = conn.clientId;
            shareToken = token;
        }
        // The PC decides below this: its user picks the resolution there.
        int height = Video.decodes4k() ? 2160 : 1440;
        conn.send(Json.of("type", "pc_start", "sessionToken", token, "wsPort", PORT, "codecs", new JSONArray().put("hevc").put("h264"),
            "fps", 60, "audio", audio, "maxWidth", height * 16 / 9, "maxHeight", height));
        return made;
    }

    private String hex(int bytes) {
        byte[] raw = new byte[bytes];
        random.nextBytes(raw);
        StringBuilder s = new StringBuilder();
        for (byte b : raw) s.append(String.format("%02x", b));
        return s.toString();
    }
}
