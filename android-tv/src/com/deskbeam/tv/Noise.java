package com.deskbeam.tv;

import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.GeneralSecurityException;
import java.security.KeyFactory;
import java.security.KeyPair;
import java.security.KeyPairGenerator;
import java.security.MessageDigest;
import java.security.PrivateKey;
import java.security.spec.PKCS8EncodedKeySpec;
import java.security.spec.X509EncodedKeySpec;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.KeyAgreement;
import javax.crypto.Mac;
import javax.crypto.spec.IvParameterSpec;
import javax.crypto.spec.SecretKeySpec;

/**
 * Protocol v3 §1.2–1.3: {@code Noise_NNpsk0_25519_ChaChaPoly_SHA256} on the platform's own primitives: initiator
 * towards the Mac, responder towards a PC (§7). {@link #main} checks it against the vectors in PROTOCOL.md; build.sh runs that on every build.
 */
final class Noise {
    static final int TAG = 16;
    static final int MAX_CHUNK = 65535;
    static final int MAX_PLAIN_CHUNK = MAX_CHUNK - TAG;
    static final int HEADER = 5;
    static final int MAX_MESSAGE = 16 << 20;
    static final int MAX_WIRE = MAX_MESSAGE + (MAX_MESSAGE / MAX_PLAIN_CHUNK + 1) * TAG;

    /** One direction. The counter is implicit on the wire: what is sealed must be sent, in that order. */
    static final class Direction {
        private final SecretKeySpec key;
        private final Cipher cipher;
        private long counter;

        Direction(byte[] key) throws GeneralSecurityException {
            this.key = new SecretKeySpec(key, "ChaCha20");
            cipher = Cipher.getInstance("ChaCha20-Poly1305");
        }

        private void next(int mode, byte[] ad) throws GeneralSecurityException {
            byte[] nonce = new byte[12];
            for (int i = 0; i < 8; i++) nonce[4 + i] = (byte) (counter >>> (8 * i));
            counter++;
            cipher.init(mode, key, new IvParameterSpec(nonce));
            if (ad != null) cipher.updateAAD(ad);
        }

        int encrypt(byte[] in, int off, int len, byte[] out, int outOff, byte[] ad) throws GeneralSecurityException {
            next(Cipher.ENCRYPT_MODE, ad);
            return cipher.doFinal(in, off, len, out, outOff);
        }

        int decrypt(byte[] in, int off, int len, byte[] out, int outOff, byte[] ad) throws GeneralSecurityException {
            if (len < TAG) throw new GeneralSecurityException("short message");
            next(Cipher.DECRYPT_MODE, ad);
            return cipher.doFinal(in, off, len, out, outOff);
        }
    }

    /** §1.3: kind, length and payload, cut into Noise transport messages. */
    static byte[] seal(Direction d, int kind, byte[] payload) throws GeneralSecurityException {
        byte[] plain = ByteBuffer.allocate(HEADER + payload.length).put((byte) kind).putInt(payload.length).put(payload).array();
        int chunks = (plain.length + MAX_PLAIN_CHUNK - 1) / MAX_PLAIN_CHUNK;
        byte[] out = new byte[plain.length + chunks * TAG];
        int o = 0;
        for (int i = 0; i < plain.length; i += MAX_PLAIN_CHUNK) {
            o += d.encrypt(plain, i, Math.min(MAX_PLAIN_CHUNK, plain.length - i), out, o, null);
        }
        return out;
    }

    /** Decrypts {@code wire[0..len)} into {@code out}; returns the plaintext length, header included and checked. */
    static int open(Direction d, byte[] wire, int len, byte[] out) throws GeneralSecurityException {
        int o = 0;
        for (int i = 0; i < len; i += MAX_CHUNK) o += d.decrypt(wire, i, Math.min(MAX_CHUNK, len - i), out, o, null);
        // The length is inside the encryption: a frame cut at a chunk boundary decrypts fine and is refused here.
        if (o < HEADER || (out[0] != 0 && out[0] != 1) || ByteBuffer.wrap(out, 1, 4).getInt() != o - HEADER) {
            throw new GeneralSecurityException("malformed message");
        }
        return o;
    }

    // Handshake

    private static final byte[] X509 = hex("302a300506032b656e032100");
    private static final byte[] PKCS8 = hex("302e020100300506032b656e04220420");

    private byte[] ck, h;
    private Direction cipher;
    private final PrivateKey ephemeral;
    private final byte[] ephemeralPublic;
    Direction sending, receiving;

    Noise(byte[] prologue, byte[] psk) throws GeneralSecurityException {
        this(prologue, psk, KeyPairGenerator.getInstance("XDH").generateKeyPair());
    }

    private Noise(byte[] prologue, byte[] psk, KeyPair pair) throws GeneralSecurityException {
        this(prologue, psk, pair.getPrivate(), raw(pair));
    }

    private Noise(byte[] prologue, byte[] psk, PrivateKey ephemeral, byte[] ephemeralPublic) throws GeneralSecurityException {
        this.ephemeral = ephemeral;
        this.ephemeralPublic = ephemeralPublic;
        h = sha("Noise_NNpsk0_25519_ChaChaPoly_SHA256".getBytes(StandardCharsets.UTF_8));
        ck = h;
        mixHash(prologue);
        byte[][] keys = hkdf(ck, psk, 3);
        ck = keys[0];
        mixHash(keys[1]);
        cipher = new Direction(keys[2]);
    }

    private static byte[] raw(KeyPair pair) throws GeneralSecurityException {
        byte[] encoded = pair.getPublic().getEncoded();
        if (encoded == null || encoded.length != X509.length + 32) throw new GeneralSecurityException("unexpected X25519 key");
        return Arrays.copyOfRange(encoded, X509.length, encoded.length);
    }

    static byte[] prologue(String deviceId, String clientId, boolean pairing) {
        return ("DeskBeam/3|" + deviceId + "|" + clientId + "|" + (pairing ? 1 : 0)).getBytes(StandardCharsets.UTF_8);
    }

    static byte[] pairingPsk(String code) throws GeneralSecurityException {
        return hkdf("DeskBeam/3 pairing".getBytes(StandardCharsets.UTF_8), code.getBytes(StandardCharsets.UTF_8), 1)[0];
    }

    byte[] first() throws GeneralSecurityException {
        mixEphemeral(ephemeralPublic);
        byte[] tag = new byte[TAG];
        cipher.encrypt(new byte[0], 0, 0, tag, 0, h);
        mixHash(tag);
        return concat(ephemeralPublic, tag);
    }

    /** Message 2 in; {@link #sending} and {@link #receiving} are ready afterwards. */
    void finish(byte[] reply) throws GeneralSecurityException {
        byte[] peer = readEphemeral(reply);
        mixSecret(peer);
        readTag(reply);
        byte[][] keys = hkdf(ck, new byte[0], 2);
        sending = new Direction(keys[0]);
        receiving = new Direction(keys[1]);
    }

    /** The other side: message 1 in, message 2 out. Throws when the peer has another key. */
    byte[] respond(byte[] message) throws GeneralSecurityException {
        byte[] peer = readEphemeral(message);
        readTag(message);
        mixEphemeral(ephemeralPublic);
        mixSecret(peer);
        byte[] tag = new byte[TAG];
        cipher.encrypt(new byte[0], 0, 0, tag, 0, h);
        mixHash(tag);
        byte[][] keys = hkdf(ck, new byte[0], 2);
        receiving = new Direction(keys[0]);
        sending = new Direction(keys[1]);
        return concat(ephemeralPublic, tag);
    }

    private byte[] readEphemeral(byte[] message) throws GeneralSecurityException {
        if (message.length != 32 + TAG) throw new GeneralSecurityException("malformed handshake");
        byte[] peer = Arrays.copyOf(message, 32);
        mixEphemeral(peer);
        return peer;
    }

    private void readTag(byte[] message) throws GeneralSecurityException {
        byte[] tag = Arrays.copyOfRange(message, 32, message.length);
        cipher.decrypt(tag, 0, TAG, new byte[TAG], 0, h);
        mixHash(tag);
    }

    private void mixSecret(byte[] peer) throws GeneralSecurityException {
        KeyAgreement agreement = KeyAgreement.getInstance("XDH");
        agreement.init(ephemeral);
        agreement.doPhase(KeyFactory.getInstance("XDH").generatePublic(new X509EncodedKeySpec(concat(X509, peer))), true);
        byte[] secret = agreement.generateSecret();
        int any = 0;
        for (byte b : secret) any |= b;
        if (any == 0) throw new GeneralSecurityException("low-order key");
        mixKey(secret);
    }

    private void mixHash(byte[] data) throws GeneralSecurityException {
        h = sha(concat(h, data));
    }

    private void mixKey(byte[] input) throws GeneralSecurityException {
        byte[][] keys = hkdf(ck, input, 2);
        ck = keys[0];
        cipher = new Direction(keys[1]);
    }

    private void mixEphemeral(byte[] key) throws GeneralSecurityException {
        mixHash(key);
        mixKey(key); // what the psk modes add to token e
    }

    private static byte[] sha(byte[] data) throws GeneralSecurityException {
        return MessageDigest.getInstance("SHA-256").digest(data);
    }

    private static byte[][] hkdf(byte[] salt, byte[] ikm, int count) throws GeneralSecurityException {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(salt, "HmacSHA256"));
        byte[] prk = mac.doFinal(ikm);
        mac.init(new SecretKeySpec(prk, "HmacSHA256"));
        byte[][] out = new byte[count][];
        byte[] last = new byte[0];
        for (int i = 0; i < count; i++) {
            mac.update(last);
            last = out[i] = mac.doFinal(new byte[] {(byte) (i + 1)});
        }
        return out;
    }

    static byte[] concat(byte[] a, byte[] b) {
        byte[] out = Arrays.copyOf(a, a.length + b.length);
        System.arraycopy(b, 0, out, a.length, b.length);
        return out;
    }

    static byte[] hex(String s) {
        if (s.length() % 2 != 0) throw new IllegalArgumentException("odd hex");
        byte[] out = new byte[s.length() / 2];
        for (int i = 0; i < out.length; i++) out[i] = (byte) Integer.parseInt(s.substring(2 * i, 2 * i + 2), 16);
        return out;
    }

    private static void check(String what, byte[] got, String want) {
        if (!Arrays.equals(got, hex(want))) throw new AssertionError(what + " does not match PROTOCOL.md");
    }

    public static void main(String[] args) throws Exception {
        byte[] psk = new byte[32], secret = new byte[32], ping = "{\"type\":\"ping\"}".getBytes(StandardCharsets.UTF_8);
        for (int i = 0; i < 32; i++) psk[i] = (byte) i;
        Arrays.fill(secret, (byte) 0x11);
        PrivateKey key = KeyFactory.getInstance("XDH").generatePrivate(new PKCS8EncodedKeySpec(concat(PKCS8, secret)));
        String msg1 = "7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13dbc910b9662e97085a33828df602684a";
        byte[] prologue = prologue("a1b2c3d4e5f6", "11111111-2222-3333-4444-555555555555", false);
        Noise n = new Noise(prologue, psk, key, Arrays.copyOf(hex(msg1), 32));
        check("msg1", n.first(), msg1);
        n.finish(hex("0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207a69bb22fb0fa939ed1d5a88251d1dff"));
        check("hash", n.h, "535530bb03736507e468831115d58afcbab94f9f43ebcbc6b242beb016cf14ca");
        check("send 0", seal(n.sending, 0, ping), "082d88d4422c972b41e7ffa77a56d77d7f890c1ebfc234771b03855f71206e60ee72113b");
        check("send 1", seal(n.sending, 0, ping), "43193a2b0ae5e77819c74a5b69d8d2e2d5c432084069c68a59bb3728b693d0872b44095f");
        byte[] out = new byte[64];
        for (String wire : new String[] {
            "d94a3bf4886ea966885372e550e4ba45157b6c3f4fe148f10c641a521a9c152ed4cdd441",
            "471127a18eead68652092e30c276cd164106af634f8e9c41e2cd748b3f48a02d0973ab82"}) {
            int len = open(n.receiving, hex(wire), wire.length() / 2, out);
            if (!Arrays.equals(Arrays.copyOfRange(out, HEADER, len), ping)) throw new AssertionError("receive");
        }
        // The other side of the same conversation.
        Arrays.fill(secret, (byte) 0x22);
        PrivateKey theirs = KeyFactory.getInstance("XDH").generatePrivate(new PKCS8EncodedKeySpec(concat(PKCS8, secret)));
        String msg2 = "0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207a69bb22fb0fa939ed1d5a88251d1dff";
        Noise r = new Noise(prologue, psk, theirs, Arrays.copyOf(hex(msg2), 32));
        check("msg2", r.respond(hex(msg1)), msg2);
        check("responder hash", r.h, "535530bb03736507e468831115d58afcbab94f9f43ebcbc6b242beb016cf14ca");
        check("respond 0", seal(r.sending, 0, ping), "d94a3bf4886ea966885372e550e4ba45157b6c3f4fe148f10c641a521a9c152ed4cdd441");
        open(r.receiving, hex("082d88d4422c972b41e7ffa77a56d77d7f890c1ebfc234771b03855f71206e60ee72113b"), 36, out);
        try {
            new Noise(prologue, new byte[32], theirs, Arrays.copyOf(hex(msg2), 32)).respond(hex(msg1));
            throw new AssertionError("a wrong key was accepted");
        } catch (GeneralSecurityException expected) {
        }
        check("pairing psk", pairingPsk("K7QM2XWPD4NR"), "54b8858a6d5781aa99adaf4b156d3bc5e6ced76ba960074591231a0515181179");
        // A fresh key has to have the encoding raw() expects.
        new Noise(prologue, psk).first();

        // A message over several chunks, and one that was tampered with.
        byte[] big = new byte[200_000];
        big[199_999] = 7;
        byte[] k = new byte[32];
        byte[] sealed = seal(new Direction(k), 1, big), opened = new byte[sealed.length];
        int len = open(new Direction(k), sealed, sealed.length, opened);
        if (len != big.length + HEADER || opened[len - 1] != 7) throw new AssertionError("chunks");
        sealed[100_000] ^= 1;
        try {
            open(new Direction(k), sealed, sealed.length, opened);
            throw new AssertionError("tampering went unnoticed");
        } catch (GeneralSecurityException expected) {
        }

        // What one core opens: a 40 Mbit/s stream needs 5 MB/s.
        sealed = seal(new Direction(k), 1, new byte[1 << 20]);
        opened = new byte[sealed.length];
        Direction d = new Direction(k);
        long start = System.nanoTime();
        int rounds = 0;
        while (System.nanoTime() - start < 500_000_000L) {
            d.counter = 0;
            open(d, sealed, sealed.length, opened);
            d.counter = 0;
            rounds++;
        }
        System.out.println("noise ok, opens " + rounds * 1_000_000_000L / (System.nanoTime() - start) + " MiB/s");
    }
}
