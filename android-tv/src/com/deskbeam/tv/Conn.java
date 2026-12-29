package com.deskbeam.tv;

import android.util.Base64;
import java.io.BufferedInputStream;
import java.io.Closeable;
import java.io.DataInputStream;
import java.io.EOFException;
import java.io.IOException;
import java.io.OutputStream;
import java.net.InetSocketAddress;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.util.concurrent.ThreadLocalRandom;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * One secure socket (protocol §1), opened to the Mac or accepted from a PC (§7): WebSocket, the clear-text opening,
 * then sealed messages only. One thread reads; any thread sends.
 */
final class Conn implements Closeable {
    static final int JSON = 0, MEDIA = 1;
    private static final int CONNECT_TIMEOUT_MS = 5_000, OPENING_TIMEOUT_MS = 10_000, MAX_OPENING = 4096;
    private static final int TEXT = 1, BINARY = 2, CLOSE = 8, PING = 9;

    /** What the Mac says about itself before the handshake: a claim, until the handshake succeeds. */
    static final class Welcome {
        String deviceId, deviceName;
    }

    /** The Mac's {@code noise_error}: never a reason to delete a secret. */
    static final class Rejected extends IOException {
        final String reason;

        Rejected(String reason) {
            super("refused: " + reason);
            this.reason = reason;
        }
    }

    static final class OldMac extends IOException {}

    /** The Mac at that address is not the one we are paired with. */
    static final class WrongMac extends IOException {}

    /** What an accepted socket's opening needs to know. */
    interface Gate {
        /** This TV, as it introduces itself. */
        JSONObject welcome() throws JSONException;

        /** The key to try with this PC; {@link Rejected} when there is none. */
        byte[] key(String clientId, boolean pairing) throws IOException, GeneralSecurityException;

        /** That key was not the PC's. */
        void wrongKey(boolean pairing);
    }

    private final Socket socket;
    /** We accepted it: the peer's frames are masked, ours are not. */
    private final boolean accepted;
    /** Of an accepted socket: who claims to be there (true once a message has been read), and by which key. */
    String clientId, deviceId;
    boolean pairing;
    private DataInputStream in;
    private OutputStream out;
    private Noise.Direction sending, receiving;
    final Welcome welcome = new Welcome();

    /** The last message read: {@link #kind} and {@code data[offset .. offset + length)}, valid until the next read. */
    int kind, length;
    final int offset = Noise.HEADER;
    byte[] data = new byte[64 * 1024];
    private byte[] wire = new byte[64 * 1024];

    private Conn(Socket socket, boolean accepted) {
        this.socket = socket;
        this.accepted = accepted;
    }

    /** Paired: {@code deviceId} and {@code psk}. Pairing: {@code code} alone. */
    static Conn open(String host, int port, String clientId, String deviceId, byte[] psk, String code) throws IOException {
        Conn conn = new Conn(new Socket(), false);
        try {
            conn.opening(host, port, clientId, deviceId, psk, code);
            return conn;
        } catch (GeneralSecurityException | JSONException | IllegalArgumentException e) {
            conn.close();
            throw new IOException(e);
        } catch (IOException e) {
            conn.close();
            throw e;
        }
    }

    /** The other side of {@link #open}, on a socket a PC opened. Closes it when anything is wrong. */
    static Conn accept(Socket socket, Gate gate) throws IOException {
        Conn conn = new Conn(socket, true);
        try {
            conn.answer(gate);
            return conn;
        } catch (GeneralSecurityException | JSONException | IllegalArgumentException e) {
            conn.close();
            throw new IOException(e);
        } catch (IOException e) {
            conn.close();
            throw e;
        }
    }

    private void answer(Gate gate) throws IOException, GeneralSecurityException, JSONException {
        socket.setTcpNoDelay(true);
        socket.setKeepAlive(true);
        socket.setSoTimeout(OPENING_TIMEOUT_MS);
        in = new DataInputStream(new BufferedInputStream(socket.getInputStream(), 256 * 1024));
        out = socket.getOutputStream();
        if (!line().startsWith("GET ")) throw new IOException("not a WebSocket");
        String key = null;
        String header;
        for (int i = 0; !(header = line()).isEmpty(); i++) {
            if (i > 64) throw new IOException("endless headers");
            int colon = header.indexOf(':');
            if (colon > 0 && header.substring(0, colon).trim().equalsIgnoreCase("Sec-WebSocket-Key")) key = header.substring(colon + 1).trim();
        }
        if (key == null) throw new IOException("not a WebSocket");
        byte[] proof = java.security.MessageDigest.getInstance("SHA-1").digest((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").getBytes(StandardCharsets.US_ASCII));
        out.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: "
            + Base64.encodeToString(proof, Base64.NO_WRAP) + "\r\n\r\n").getBytes(StandardCharsets.US_ASCII));

        if (openingText().optInt("v") != 3) throw new IOException("not protocol v3");
        JSONObject welcome = gate.welcome();
        deviceId = welcome.getString("deviceId");
        sendText(welcome);
        JSONObject first = openingText();
        clientId = first.getString("clientId");
        pairing = first.optBoolean("pairing");
        byte[] message = Base64.decode(first.getString("msg"), Base64.DEFAULT);
        try {
            Noise noise = new Noise(Noise.prologue(deviceId, clientId, pairing), gate.key(clientId, pairing));
            byte[] reply;
            try {
                reply = noise.respond(message);
            } catch (GeneralSecurityException e) {
                gate.wrongKey(pairing);
                throw new Rejected("bad_key");
            }
            sendText(new JSONObject().put("type", "noise").put("msg", Base64.encodeToString(reply, Base64.NO_WRAP)));
            sending = noise.sending;
            receiving = noise.receiving;
        } catch (Rejected e) {
            sendText(new JSONObject().put("type", "noise_error").put("reason", e.reason));
            throw e;
        }
    }

    private void opening(String host, int port, String clientId, String deviceId, byte[] psk, String code)
            throws IOException, GeneralSecurityException, JSONException {
        socket.setTcpNoDelay(true);
        socket.setKeepAlive(true);
        socket.setSoTimeout(OPENING_TIMEOUT_MS);
        socket.connect(new InetSocketAddress(host, port), CONNECT_TIMEOUT_MS);
        in = new DataInputStream(new BufferedInputStream(socket.getInputStream(), 256 * 1024));
        out = socket.getOutputStream();

        byte[] key = new byte[16];
        ThreadLocalRandom.current().nextBytes(key);
        String address = host.contains(":") ? "[" + host + "]" : host;
        out.write(("GET / HTTP/1.1\r\nHost: " + address + ":" + port + "\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: "
            + Base64.encodeToString(key, Base64.NO_WRAP) + "\r\nSec-WebSocket-Version: 13\r\n\r\n").getBytes(StandardCharsets.US_ASCII));
        // The accept key is not checked: it proves nothing, and the handshake below does.
        String status = line();
        if (!status.startsWith("HTTP/1.1 101")) throw new IOException("not a WebSocket: " + status);
        for (int i = 0; !line().isEmpty(); i++) if (i > 64) throw new IOException("endless headers");

        sendText(new JSONObject().put("type", "hello").put("v", 3));
        JSONObject hello = openingText();
        if (!"welcome".equals(hello.optString("type")) || hello.optInt("v") != 3) throw new OldMac();
        welcome.deviceId = hello.getString("deviceId");
        welcome.deviceName = hello.optString("deviceName", "Mac");
        boolean pairing = code != null;
        if (!pairing && !welcome.deviceId.equalsIgnoreCase(deviceId)) throw new WrongMac();
        // Known before a guess is spent, and before anyone who records the handshake could test codes against it.
        if (pairing && !hello.optBoolean("pairingActive")) throw new Rejected("pairing_inactive");

        Noise noise = new Noise(Noise.prologue(welcome.deviceId, clientId, pairing), pairing ? Noise.pairingPsk(code) : psk);
        sendText(new JSONObject().put("type", "noise").put("clientId", clientId).put("pairing", pairing)
            .put("msg", Base64.encodeToString(noise.first(), Base64.NO_WRAP)));
        JSONObject reply = openingText();
        if ("noise_error".equals(reply.optString("type"))) throw new Rejected(reply.optString("reason"));
        noise.finish(Base64.decode(reply.getString("msg"), Base64.DEFAULT));
        sending = noise.sending;
        receiving = noise.receiving;
        socket.setSoTimeout(0);
    }

    void setReadTimeout(int ms) throws IOException {
        socket.setSoTimeout(ms);
    }

    String host() {
        return socket.getInetAddress().getHostAddress();
    }

    int port() {
        return socket.getPort();
    }

    synchronized void send(JSONObject message) throws IOException {
        try {
            byte[] sealed = Noise.seal(sending, JSON, message.toString().getBytes(StandardCharsets.UTF_8));
            frame(BINARY, sealed, sealed.length);
        } catch (GeneralSecurityException e) {
            throw new IOException(e);
        }
    }

    /** The next sealed message. Anything wrong with it ends the connection: the counters cannot be brought back in step. */
    void read() throws IOException {
        int len = message(BINARY, Noise.MAX_WIRE);
        if (data.length < len) data = new byte[wire.length];
        try {
            length = Noise.open(receiving, wire, len, data) - Noise.HEADER;
        } catch (GeneralSecurityException e) {
            throw new IOException(e);
        }
        kind = data[0];
    }

    JSONObject json() throws IOException {
        try {
            return new JSONObject(new String(data, offset, length, StandardCharsets.UTF_8));
        } catch (JSONException e) {
            throw new IOException(e);
        }
    }

    @Override
    public void close() {
        try {
            socket.close();
        } catch (IOException ignored) {
        }
    }

    // WebSocket

    private String line() throws IOException {
        StringBuilder s = new StringBuilder();
        for (int b; (b = in.read()) != '\n'; ) {
            if (b < 0 || s.length() > 4096) throw new EOFException("connection closed in the headers");
            if (b != '\r') s.append((char) b);
        }
        return s.toString();
    }

    private void sendText(JSONObject message) throws IOException {
        byte[] text = message.toString().getBytes(StandardCharsets.UTF_8);
        frame(TEXT, text, text.length);
    }

    private JSONObject openingText() throws IOException, JSONException {
        int len = message(TEXT, MAX_OPENING);
        return new JSONObject(new String(wire, 0, len, StandardCharsets.UTF_8));
    }

    private synchronized void frame(int opcode, byte[] payload, int len) throws IOException {
        ByteBuffer b = ByteBuffer.allocate(14 + len);
        b.put((byte) (0x80 | opcode));
        int masked = accepted ? 0 : 0x80;
        if (len < 126) b.put((byte) (masked | len));
        else if (len < 65536) b.put((byte) (masked | 126)).putShort((short) len);
        else b.put((byte) (masked | 127)).putLong(len);
        if (accepted) {
            b.put(payload, 0, len);
        } else {
            int mask = ThreadLocalRandom.current().nextInt();
            b.putInt(mask);
            for (int i = 0; i < len; i++) b.put((byte) (payload[i] ^ (mask >>> (24 - 8 * (i & 3)))));
        }
        out.write(b.array(), 0, b.position());
    }

    /** One whole message of type {@code want} into {@link #wire}; answers pings on the way. */
    private int message(int want, int limit) throws IOException {
        int total = 0;
        boolean started = false;
        while (true) {
            int first = in.readUnsignedByte(), second = in.readUnsignedByte(), opcode = first & 15;
            long len = second & 127;
            if (len == 126) len = in.readUnsignedShort();
            else if (len == 127) len = in.readLong();
            if ((second & 128) != 0 != accepted || (first & 0x70) != 0) throw new IOException("bad WebSocket frame");
            int mask = accepted ? in.readInt() : 0;
            if (opcode >= 8) {
                if (len > 125) throw new IOException("bad control frame");
                byte[] control = new byte[(int) len];
                in.readFully(control);
                unmask(control, 0, control.length, mask);
                if (opcode == CLOSE) throw new EOFException("closed by the other side");
                if (opcode == PING) frame(10, control, control.length);
                continue;
            }
            if (opcode != (started ? 0 : want) || len < 0 || len > limit - total) throw new IOException("unexpected frame " + opcode + ", " + len);
            started = true;
            int need = total + (int) len;
            if (wire.length < need) {
                byte[] bigger = new byte[Math.max(need, Math.min(limit, wire.length * 2))];
                System.arraycopy(wire, 0, bigger, 0, total);
                wire = bigger;
            }
            in.readFully(wire, total, (int) len);
            unmask(wire, total, (int) len, mask);
            total = need;
            if ((first & 128) != 0) return total;
        }
    }

    private static void unmask(byte[] data, int from, int len, int mask) {
        if (mask == 0) return;
        for (int i = 0; i < len; i++) data[from + i] ^= (byte) (mask >>> (24 - 8 * (i & 3)));
    }
}
