# DeskBeam Wire Protocol v1

DeskBeam connects a macOS sender (e.g., integrated inside Cyclop) to a lightweight Windows tray receiver over LAN (or Tailscale) for 1-click low-latency screen sharing.

## 1. Discovery & Transport

- **Bonjour / mDNS service type:** `_deskbeam._tcp` (domain `local.`)
- **TXT record keys:**
  - `v=1`
  - `name=<Mac display name>`
  - `id=<12-char lowercase hex Mac device ID>`
- **Default port:** `57820` (falls back to OS-assigned port if busy; actual port is published via Bonjour SRV and shown in Mac UI for manual fallback).
- **Single WebSocket server:** `ws://<mac-host>:<port>/`
  - All connections are initiated **from Windows → Mac** (avoids Windows Firewall inbound prompts).
  - First JSON text frame determines the connection role: `"control"` or `"video"`.

## 2. Control Channel (`role: "control"`)

1. Windows connects to `ws://<mac-host>:<port>/` and sends:
   ```json
   {
     "type": "hello",
     "role": "control",
     "clientId": "<persistent-uuid>",
     "clientName": "<DESKTOP-NAME>",
     "version": "0.1.0",
     "screenWidth": 2560,
     "screenHeight": 1440,
     "devicePixelRatio": 1.0
   }
   ```
2. Mac replies with a challenge:
   ```json
   {
     "type": "challenge",
     "nonce": "<64-char-hex-32-random-bytes>",
     "deviceId": "<12-char-hex>",
     "deviceName": "<MacBook Name>",
     "pairingActive": true
   }
   ```
3. **Authentication (already paired):**
   - Windows computes `hmac = HMAC-SHA256(key = UTF8(sharedSecret), message = UTF8(nonce))` as lowercase hex.
   - Windows sends:
     ```json
     {
       "type": "auth",
       "hmac": "<64-char-lowercase-hex>",
       "clientId": "<persistent-uuid>",
       "clientName": "<DESKTOP-NAME>"
     }
     ```
   - Mac verifies `hmac` against the stored `sharedSecret` for `clientId`:
     - On success → `{"type":"auth_ok","deviceId":"...","deviceName":"..."}`
     - On failure → `{"type":"auth_required","pairingActive":true|false}`
4. **First-time Pairing (6-digit code):**
   - Mac generates a 6-digit numeric code (valid 5 minutes) and displays it in UI.
   - Windows sends:
     ```json
     {
       "type": "pair",
       "code": "482913",
       "clientId": "<persistent-uuid>",
       "clientName": "<DESKTOP-NAME>"
     }
     ```
   - On success, Mac generates a random 32-byte `sharedSecret` (64 lowercase hex chars), persists `(clientId, clientName, sharedSecret)`, clears the one-time code, and replies:
     ```json
     {
       "type": "pair_ok",
       "sharedSecret": "<64-char-lowercase-hex>",
       "deviceId": "<12-char-hex>",
       "deviceName": "<MacBook Name>"
     }
     ```
   - Connection is now authenticated (no separate `auth` needed for this session).
   - On invalid/expired code → `{"type":"pair_error","reason":"Invalid or expired pairing code"}`
5. **Keepalive:**
   - Windows sends `{"type":"ping","ts":1700000000000}` every 5s.
   - Mac replies `{"type":"pong","ts":1700000000000}`.
   - If no `pong` within 15s, Windows closes and reconnects with backoff (1s → 2s → 5s).
6. **Display Info Update (Windows → Mac):**
   ```json
   {
     "type": "display_info",
     "width": 2560,
     "height": 1440,
     "devicePixelRatio": 1.0
   }
   ```
7. **Stream Control:**
   - **Mac → Windows (Start):**
     ```json
     {
       "type": "stream_start",
       "sessionToken": "<32-char-hex>",
       "wsPort": 57820,
       "mode": "mirror",
       "codec": "h264",
       "fps": 60,
       "width": 1920,
       "height": 1080
     }
     ```
   - **Mac → Windows (Stop):**
     ```json
     { "type": "stream_stop" }
     ```
   - **Windows → Mac (User closed viewer window / pressed Esc):**
     ```json
     { "type": "viewer_closed" }
     ```

## 3. Video Channel (`role: "video"`)

1. Windows WebView2 viewer connects to `ws://<mac-host>:<wsPort>/` and sends:
   ```json
   {
     "type": "hello",
     "role": "video",
     "sessionToken": "<sessionToken>",
     "width": 2560,
     "height": 1440
   }
   ```
2. Mac validates `sessionToken`. If invalid, closes the socket. If valid, binds this socket as the active video viewer, forces an immediate IDR keyframe, and sends a text frame:
   ```json
   {
     "type": "video_config",
     "codec": "avc1.640032",
     "width": 1920,
     "height": 1080,
     "fps": 60
   }
   ```
   - `codec` is derived from the actual H.264 SPS NAL unit bytes `sps[1..3]` formatted as `avc1.%02x%02x%02x`.
3. **Binary Video Frames (Mac → Windows):**
   Each WebSocket binary message contains ONE complete H.264 access unit in **Annex B** format prefixed by a **13-byte big-endian header**:

   | Offset | Size | Type | Meaning |
   |---|---|---|---|
   | 0 | 1 | `uint8` | Flags: bit 0 (`0x01`) = keyframe (IDR) |
   | 1 | 8 | `uint64 BE` | Monotonic timestamp in microseconds |
   | 9 | 4 | `uint32 BE` | Monotonic frame sequence number |
   | 13 | N | `bytes` | H.264 Annex B NAL units (`00 00 00 01 ...`). Keyframes MUST prepend `00 00 00 01 <SPS> 00 00 00 01 <PPS>` before `00 00 00 01 <IDR>`. |

4. **Keyframe Request (Windows → Mac):**
   ```json
   { "type": "request_keyframe" }
   ```
   Mac immediately forces an IDR frame on the encoder.
