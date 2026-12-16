# DeskBeam Wire Protocol v2 (Backwards-Compatible with v1)

DeskBeam connects a macOS sender (e.g., integrated inside Cyclop) to a lightweight Windows tray receiver over LAN (or Tailscale) for 1-click low-latency screen sharing, extended virtual display, system audio, and remote mouse/keyboard control.

## 1. Discovery & Transport

- **Bonjour / mDNS service type:** `_deskbeam._tcp` (domain `local.`)
- **TXT record keys:**
  - `v=1` (kept `v=1` for discovery compatibility across v1/v2)
  - `name=<Mac display name>`
  - `id=<12-char lowercase hex Mac device ID>`
- **Default port:** `57820` (falls back to OS-assigned port if busy).
- **Single WebSocket server:** `ws://<mac-host>:<port>/` with `TCP_NODELAY` enabled (`serviceClass = .interactiveVideo` on macOS).
  - All connections are initiated **from Windows → Mac** (no Windows Firewall inbound rules).
  - First JSON text frame determines the connection role: `"control"`, `"video"`, or `"audio"`.

## 2. Control Channel (`role: "control"`)

1. Windows connects to `ws://<mac-host>:<port>/` and sends:
   ```json
   {
     "type": "hello",
     "role": "control",
     "clientId": "<persistent-uuid>",
     "clientName": "<DESKTOP-NAME>",
     "version": "1.0.0",
     "screenWidth": 2560,
     "screenHeight": 1440,
     "devicePixelRatio": 1.0,
     "codecs": ["hevc", "h264"]
   }
   ```
   - `screenWidth` and `screenHeight` MUST be the target monitor's **true physical pixels** (e.g. `2560x1440`, `1920x1080`, `3840x2160`), NOT DPI-scaled logical units.
   - `codecs` (optional): supported decoders in preference order (`"hevc10"`, `"hevc"`, `"h264"`). If omitted, Mac defaults to `"h264"`. `"hevc10"` means HEVC Main 10-bit (4:2:0 P010 output).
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
   - `hmac = HMAC-SHA256(key = UTF8(sharedSecret), message = UTF8(nonce))` (lowercase hex).
   - Windows sends `{"type":"auth","hmac":"...","clientId":"...","clientName":"..."}`.
   - Mac replies `{"type":"auth_ok","deviceId":"...","deviceName":"..."}` or `{"type":"auth_required","pairingActive":true|false}`.
4. **First-time Pairing (6-digit code):**
   - Windows sends `{"type":"pair","code":"482913","clientId":"...","clientName":"..."}`.
   - Mac replies `{"type":"pair_ok","sharedSecret":"<64-hex>","deviceId":"...","deviceName":"..."}` or `{"type":"pair_error","reason":"..."}`.
5. **Keepalive:**
   - Windows sends `{"type":"ping","ts":1700000000000}` every 5s; Mac replies `{"type":"pong","ts":1700000000000}`.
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
       "width": 2560,
       "height": 1440,
       "audio": true,
       "control": true
     }
     ```
     - `mode`: `"mirror"` or `"extend"` (virtual second display matching Windows monitor resolution).
     - `audio`: boolean (whether Mac is streaming system audio).
     - `control`: boolean (whether Mac accepts remote mouse/keyboard input).
   - **Mac → Windows (Live Options Update mid-stream):**
     ```json
     {
       "type": "stream_options",
       "audio": true,
       "control": false
     }
     ```
   - **Mac → Windows (Stop):**
     ```json
     { "type": "stream_stop" }
     ```
   - **Windows → Mac (User closed viewer):**
     ```json
     { "type": "viewer_closed" }
     ```
8. **Shared Clipboard Sync (Bidirectional on Control Channel, optional):**
   - Either peer may send plain UTF-8 text (up to 256 KiB) when its local clipboard text changes and clipboard sync is enabled:
     ```json
     { "type": "clipboard", "text": "hello from Mac" }
     ```
   - Receivers MUST compare against their last sent/received text to prevent feedback loops.

## 3. Video + Audio + Input Channel (`role: "video"`)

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
2. Mac validates `sessionToken` and sends `video_config` (and re-sends on resolution/codec change):
   ```json
   {
     "type": "video_config",
     "codec": "hvc1.1.6.L150.90",
     "codecType": "hevc",
     "width": 2560,
     "height": 1440,
     "fps": 60,
     "audio": true,
     "control": true
   }
   ```
   - `codecType`: `"hevc10"`, `"hevc"`, or `"h264"` (omitted in v1/v2.0 → infer `"h264"` when `codec` starts with `"avc1"` or `"hevc"` when `"hvc1"`/`"hev1"`). `"bitDepth": 10` may also be included for `"hevc10"`.
   - Mac may also send `{"type":"stream_options","audio":true,"control":true}` over the video socket when toggled live.
3. **Binary Frames (Mac → Windows) — 13-byte Big-Endian Header:**
   Byte `0` bit 7 (`0x80`) distinguishes Video (`0`) vs Audio (`1`).

   **Video Frame (`(byte[0] & 0x80) == 0`):**
   | Offset | Size | Type | Meaning |
   |---|---|---|---|
   | 0 | 1 | `uint8` | Flags: bit 0 (`0x01`) = keyframe (IDR) |
   | 1 | 8 | `uint64 BE` | Monotonic timestamp in microseconds |
   | 9 | 4 | `uint32 BE` | Monotonic frame sequence number |
   | 13 | N | `bytes` | Annex B NAL units (`00 00 00 01 ...`). H.264 keyframes prepend `SPS + PPS`; HEVC keyframes prepend `VPS + SPS + PPS` before IDR. |

   **Audio Frame (`byte[0] == 0x80`):**
   | Offset | Size | Type | Meaning |
   |---|---|---|---|
   | 0 | 1 | `uint8` | `0x80` (Audio packet marker) |
   | 1 | 8 | `uint64 BE` | Monotonic timestamp in microseconds |
   | 9 | 2 | `uint16 BE` | Sample rate in Hz (e.g., `48000`) |
   | 11 | 1 | `uint8` | Channel count (`2` = stereo) |
   | 12 | 1 | `uint8` | Format (`1` = signed 16-bit little-endian interleaved PCM) |
   | 13 | N | `bytes` | Interleaved `Int16LE` PCM frames (`L0 R0 L1 R1 ...`) |

4. **Keyframe Request (Windows → Mac):**
   ```json
   { "type": "request_keyframe" }
   ```

5. **Remote Input Events (Windows → Mac on video WebSocket):**
   Only honored by Mac when remote control is enabled (`control: true`). Coordinates `x`, `y` are normalized floats in `[0.0, 1.0]` relative to the streamed Mac display rect (ignoring letterbox bars).

   - **Mouse move:**
     `{"type":"input","kind":"mouse_move","x":0.5,"y":0.5}`
   - **Mouse button:**
     `{"type":"input","kind":"mouse_down","button":0,"x":0.5,"y":0.5}`
     `{"type":"input","kind":"mouse_up","button":0,"x":0.5,"y":0.5}`
     (`button`: `0` = left, `1` = middle, `2` = right)
   - **Mouse wheel:**
     `{"type":"input","kind":"wheel","dx":0.0,"dy":-120.0,"x":0.5,"y":0.5}`
     (`dx`, `dy`: DOM pixel deltas; negative `dy` = scroll up)
   - **Keyboard:**
     `{"type":"input","kind":"key_down","code":"KeyA","repeat":false,"shift":false,"ctrl":false,"alt":false,"meta":false}`
     `{"type":"input","kind":"key_up","code":"KeyA","repeat":false,"shift":false,"ctrl":false,"alt":false,"meta":false}`
     (`code`: W3C `KeyboardEvent.code`, e.g. `"KeyA"`, `"Digit1"`, `"Enter"`, `"Backspace"`, `"Space"`, `"ArrowLeft"`, `"MetaLeft"`, `"ControlLeft"`, `"AltLeft"`, `"ShiftLeft"`, `"F1"`..`"F12"`).

## 4. Dedicated Audio Channel (`role: "audio"`, optional v2.2+)

To eliminate TCP head-of-line blocking behind large video keyframes, v1.2+ receivers open a separate WebSocket connection to `ws://<mac-host>:<wsPort>/` alongside the video socket and send:
```json
{
  "type": "hello",
  "role": "audio",
  "sessionToken": "<sessionToken>"
}
```
- Mac validates `sessionToken` and binds this socket as the active audio stream.
- When an `"audio"` socket is connected, Mac sends all binary `0x80` audio frames exclusively on the `"audio"` socket.
- Backwards compatibility: if no `"audio"` socket is connected, Mac continues sending `0x80` audio frames on the `"video"` socket as in v2.0/v2.1.

## 5. Cursor Shape Sync & LTR Frame Acks (v2.3+, optional on Video Channel)

1. **Cursor Shape (Mac → Windows, JSON text frame on `role: "video"` when `control` is ON):**
   - First time a cursor image `hash` (16 lowercase hex chars) is sent during a video session:
     ```json
     {
       "type": "cursor",
       "visible": true,
       "hash": "a1b2c3d4e5f60708",
       "width": 32,
       "height": 32,
       "hotX": 4,
       "hotY": 4,
       "rgba": "<base64 straight RGBA32, width*height*4 bytes>"
     }
     ```
     (`width` and `height` capped at `64`; `hotX`, `hotY` in `[0, width-1]` / `[0, height-1]`).
   - Subsequent switches to an already-transmitted `hash` omit the bitmap payload:
     ```json
     { "type": "cursor", "visible": true, "hash": "a1b2c3d4e5f60708" }
     ```
   - Hidden cursor:
     ```json
     { "type": "cursor", "visible": false }
     ```
2. **LTR Frame Acknowledgment (Windows → Mac, JSON text frame on `role: "video"`):**
   - Windows periodically acknowledges the highest `seq` successfully decoded (e.g. every ~150 ms or ~10 decoded frames):
     ```json
     { "type": "frame_ack", "seq": 12345 }
     ```
   - Mac uses acknowledged `seq` numbers to drive VideoToolbox Long-Term Reference (LTR) refreshes instead of 2 MB IDR keyframes when recovering from drops.
