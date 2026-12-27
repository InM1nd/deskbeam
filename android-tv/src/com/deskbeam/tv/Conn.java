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
 * One secure socket to the Mac (protocol §1): a WebSocket client, the clear-text opening, then sealed messages only.
 * One thread reads; any thread sends.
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

    private final Socket socket = new Socket();
    private DataInputStream in;
    private OutputStream out;
    private Noise.Direction sending, receiving;
    final Welcome welcome = new Welcome();

    /** The last message read: {@link #kind} and {@code data[offset .. offset + length)}, valid until the next read. */
    int kind, length;
    final int offset = Noise.HEADER;
    byte[] data = new byte[64 * 1024];
    private byte[] wire = new byte[64 * 1024];

    /** Paired: {@code deviceId} and {@code psk}. Pairing: {@code code} alone. */
    static Conn open(String host, int port, String clientId, String deviceId, byte[] psk, String code) throws IOException {
        Conn conn = new Conn();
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
        if (len < 126) b.put((byte) (0x80 | len));
        else if (len < 65536) b.put((byte) (0x80 | 126)).putShort((short) len);
        else b.put((byte) (0x80 | 127)).putLong(len);
        int mask = ThreadLocalRandom.current().nextInt();
        b.putInt(mask);
        for (int i = 0; i < len; i++) b.put((byte) (payload[i] ^ (mask >>> (24 - 8 * (i & 3)))));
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
            if ((second & 128) != 0 || (first & 0x70) != 0) throw new IOException("bad WebSocket frame");
            if (opcode >= 8) {
                if (len > 125) throw new IOException("bad control frame");
                byte[] control = new byte[(int) len];
                in.readFully(control);
                if (opcode == CLOSE) throw new EOFException("closed by the Mac");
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
            total = need;
            if ((first & 128) != 0) return total;
        }
    }
}
