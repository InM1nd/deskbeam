# DeskBeam Wire Protocol v3

Two directions over one trust relationship between a Mac (Cyclop) and a Windows PC (DeskBeam):

- **Share Mac** (sections 3–5, same messages as v2.3): the Mac's screen and sound on the PC, the PC's input on the Mac.
- **Open PC** (section 6, new): the PC's screen and sound on the Mac, the Mac's input on the PC.

Every TCP connection is opened **from Windows to the Mac**, in both directions. v3 is **not** wire compatible with
v1/v2, on purpose: v2 never authenticated the Mac to the PC and sent everything, the pairing secret included, in clear
text. There is no fallback to v2, so an attacker cannot force one. v2 pairings are discarded; pair again.

## 1. Discovery & Secure Transport

Bonjour `_deskbeam._tcp`, TXT `v=3`, `name`, `id` (12 lowercase hex). Default port `57820`. WebSocket, `TCP_NODELAY`.

### 1.1 Opening (every socket, any role) — WebSocket **text** frames, in clear

1. Windows → Mac `{"type":"hello","v":3}`
2. Mac → Windows `{"type":"welcome","v":3,"deviceId":"<12 hex>","deviceName":"...","pairingActive":false}`
3. Windows → Mac `{"type":"noise","clientId":"<uuid>","pairing":false,"msg":"<base64 noise message 1>"}`
4. Mac → Windows `{"type":"noise","msg":"<base64 noise message 2>"}`
   or `{"type":"noise_error","reason":"unknown_client"|"pairing_inactive"|"bad_key"}` and close.

Nothing in these frames is trusted. `noise_error` may prompt the user to pair; it must never delete a stored secret.
A peer that does not speak v3 (the Mac answers `challenge`, or Windows' `hello` has no `"v":3`) is not talked to; the
user is told which side to update. The opening has a 10 s deadline on both sides.

### 1.2 Noise

`Noise_NNpsk0_25519_ChaChaPoly_SHA256`, Windows is the initiator, both handshake payloads empty.

- Prologue: UTF-8 `DeskBeam/3|<deviceId>|<clientId>|<0 or 1>` (`1` when `pairing` is true).
- PSK, paired: the 32 bytes the hex `sharedSecret` decodes to.
- PSK, pairing: `HKDF-SHA256(ikm = UTF8(code), salt = UTF8("DeskBeam/3 pairing"), info = "", 32 bytes)`, `code` being
  the 12 characters without separators, upper case.
- NNpsk0's first message can be replayed. The Mac therefore treats the connection as authenticated — takes over the
  control slot, spends the pairing code, binds a media socket — only after the first **transport** message decrypts.

### 1.3 Transport — WebSocket **binary** frames only

One DeskBeam message is one WebSocket binary frame: Noise transport messages back to back, each 65535 bytes of
ciphertext (65519 of plaintext) except the last, which is shorter or equal. Counters are Noise's implicit ones, per
direction, never reset. The concatenated plaintext is:

| Offset | Size | Meaning |
|---|---|---|
| 0 | 1 | kind: `0` = UTF-8 JSON, `1` = media (section 3 header + payload) |
| 1 | 4 | `uint32 BE` payload length; must equal exactly what follows |
| 5 | N | payload |

Any decryption failure, bad length, unknown kind, or text frame after the opening closes the connection. A message is
at most 16 MiB of plaintext (Mac → Windows and Windows → Mac media); the receiver enforces it before decrypting.

### 1.4 Test vectors

psk `000102…1f`, prologue `DeskBeam/3|a1b2c3d4e5f6|11111111-2222-3333-4444-555555555555|0`, initiator ephemeral
private key 32 × `11`, responder 32 × `22`; transport plaintexts are the JSON message `{"type":"ping"}`:

```
msg1 7b4e909bbe7ffe44c465a220037d608ee35897d31ef972f07f74892cb0f73f13dbc910b9662e97085a33828df602684a
msg2 0faa684ed28867b97f4a6a2dee5df8ce974e76b7018e3f22a1c4cf2678570f207a69bb22fb0fa939ed1d5a88251d1dff
hash 535530bb03736507e468831115d58afcbab94f9f43ebcbc6b242beb016cf14ca
initiator→responder #0 082d88d4422c972b41e7ffa77a56d77d7f890c1ebfc234771b03855f71206e60ee72113b
initiator→responder #1 43193a2b0ae5e77819c74a5b69d8d2e2d5c432084069c68a59bb3728b693d0872b44095f
responder→initiator #0 d94a3bf4886ea966885372e550e4ba45157b6c3f4fe148f10c641a521a9c152ed4cdd441
responder→initiator #1 471127a18eead68652092e30c276cd164106af634f8e9c41e2cd748b3f48a02d0973ab82
pairing psk for code K7QM2XWPD4NR 54b8858a6d5781aa99adaf4b156d3bc5e6ced76ba960074591231a0515181179
```

## 2. Control Channel (`role: "control"`)

The first transport message on any socket is its `hello`:

```json
{"type":"hello","role":"control","clientName":"DESKTOP","version":"2.0.0","screenWidth":2560,"screenHeight":1440,
 "devicePixelRatio":1.0,"codecs":["hevc10","hevc","h264"],"host":{"available":true,"secureDesktop":false}}
```

- `codecs`: what the PC decodes (Share Mac), best first.
- Optional, sent by DeskBeam on a TV: `"deviceType":"tv"` — a screen and speakers only. The Mac shares to it with
  `control` off (its pointer is in the picture) and never sends it the clipboard. `"maxFps":60` — the most the device can
  show; the Mac shares at no more than that.
- The Mac keeps one control connection per `clientId`, the newest, and several devices side by side. A share or Open PC
  runs with one of them from start to end; the others hear nothing of it.
- `host.available`: the PC allows Open PC. `host.secureDesktop`: the DeskBeam service is installed, so UAC prompts, the
  lock screen and elevated windows are shown and controllable. Changes are sent as `{"type":"host_info","available":…,"secureDesktop":…}`.
- Mac replies `{"type":"auth_ok","deviceId":…,"deviceName":…}`; on a **pairing** connection instead
  `{"type":"pair_ok","sharedSecret":"<64 hex, fresh random>","deviceId":…,"deviceName":…}`, once. Windows stores the
  secret and keeps using the connection. Pairing is only accepted on the control role.

**Pairing code:** 12 characters from `23456789ABCDEFGHJKMNPQRSTVWXYZ` (no 0 O 1 I L U), about 59 bits, shown as
`K7QM-2XWP-D4NR`. Valid five minutes, one success or five failures. It must be this long: an attacker who sees message 1
can test guesses offline. Input ignores case, spaces and dashes.

Other control messages:

- Windows → Mac `{"type":"ping","ts":1700000000000}` every 5 s; Mac echoes `{"type":"pong","ts":1700000000000}`.
- Windows → Mac `{"type":"display_info","width":2560,"height":1440,"devicePixelRatio":1.0}` when its monitor changes
  (physical pixels, never DPI-scaled units).
- Mac → Windows, Share Mac starts:
  `{"type":"stream_start","sessionToken":"<32 hex>","wsPort":57820,"mode":"mirror"|"extend","codec":"hevc10"|"hevc"|"h264","fps":60,"width":2560,"height":1440,"audio":true,"control":true}`
- Mac → Windows, switched live: `{"type":"stream_options","audio":true,"control":false}` (also sent on `video`).
- Mac → Windows, ends: `{"type":"stream_stop"}`. Windows → Mac, the user closed the viewer: `{"type":"viewer_closed"}`.
- Either way `{"type":"clipboard","text":"…"}` when copied text changes and sync is on: plain text, at most 256 KiB of
  UTF-8 (longer is skipped, not cut). A receiver remembers the last text sent or received and never echoes it.

## 3. Share Mac: Video + Input Channel (`role: "video"`)

1. Windows opens another secure socket (section 1) to the host of its control connection, port `wsPort`, and sends
   `{"type":"hello","role":"video","sessionToken":"…","width":2560,"height":1440}`.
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
   - `codecType`: `"hevc10"`, `"hevc"` or `"h264"`; with `"hevc10"` also `"bitDepth": 10`.
   - `{"type":"stream_options","audio":true,"control":true}` arrives here too when toggled live.
3. **Media (Mac → Windows), payload of a kind `1` message — 13-byte Big-Endian Header:**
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

5. **Remote Input Events (Windows → Mac on the video socket):**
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

## 4. Share Mac: Audio Channel (`role: "audio"`)

A third secure socket, so sound never queues behind a large keyframe. Windows opens it alongside `video` and sends
`{"type":"hello","role":"audio","sessionToken":"…"}`; the Mac sends every audio packet here, never on `video`.

## 5. Cursor Shape Sync & LTR Frame Acks (on `video`)

1. **Cursor Shape (Mac → Windows, JSON on `role: "video"` when `control` is ON):**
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
2. **LTR Frame Acknowledgment (Windows → Mac, JSON on `role: "video"`):**
   - Windows periodically acknowledges the highest `seq` successfully decoded (e.g. every ~150 ms or ~10 decoded frames):
     ```json
     { "type": "frame_ack", "seq": 12345 }
     ```
   - Mac uses acknowledged `seq` numbers to drive VideoToolbox Long-Term Reference (LTR) refreshes instead of 2 MB IDR keyframes when recovering from drops.

Media sockets (`video`, `audio`, `pc_video`, `pc_audio`) are accepted only when their Noise `clientId` is the control
connection's and `sessionToken` matches the live session. Binary frames of section 3 travel as kind `1`.

## 6. Open PC

At most one session in either direction at a time: starting one while the other runs is refused by the Mac.

### 6.1 Start and stop (control channel)

- Mac → Windows
  `{"type":"pc_start","sessionToken":"<32 hex>","wsPort":57820,"codecs":["hevc","h264"],"fps":60,"audio":true,"monitor":null}`
  - `codecs`: what the Mac decodes, best first. `fps`: upper limit, 60 or 120. `monitor`: an id from `pc_config`, or
    `null` for the PC's preferred/primary one.
- Windows opens `pc_video` and, always, `pc_audio`; or refuses with
  `{"type":"pc_error","sessionToken":"…","reason":"disabled"|"no_encoder"|"capture_failed"|"locked"|"internal","message":"<English detail>"}`.
  `pc_error` may also arrive mid-session and ends it.
- Either side ends with `{"type":"pc_stop"}`. Closing `pc_video`, or losing control, ends it too. Windows then releases
  every key and button it holds down.

### 6.2 `role: "pc_video"`

1. Windows → Mac `{"type":"hello","role":"pc_video","sessionToken":"…"}`, then, first and again whenever any of it changes:
   ```json
   {"type":"pc_config","codecType":"hevc","width":2560,"height":1440,"fps":60,"monitor":"\\\\.\\DISPLAY1",
    "monitors":[{"id":"\\\\.\\DISPLAY1","name":"1. DISPLAY1","width":2560,"height":1440,"primary":true}],"secureDesktop":false}
   ```
   The next media frame after a `pc_config` is a keyframe. `codecType`: `"hevc"` or `"h264"`.
2. Windows → Mac media, kind `1`: the 13-byte video header of section 3 + Annex B. Keyframes carry their parameter sets.
   One access unit per message, no B-frames, limited-range BT.709 4:2:0 8-bit. Windows drops frames **before** encoding
   when the socket is behind, never after, so the reference chain never breaks.
   **Static screen:** Windows keeps the last captured texture. After changes stop it encodes that texture again a few
   more times (about 10, at the frame rate) — this flushes a frame the encoder may be holding and sharpens the picture
   left by motion — then goes quiet. `request_keyframe` on a quiet screen encodes it once more, as a keyframe.
3. Windows → Mac `cursor`, exactly as section 5.1 (`visible:false` when hidden). The pointer is never in the picture.
4. Mac → Windows `input`, in the format of section 3, item 5, coordinates relative to the
   current monitor. `code` is the PC key to press, by position (scan code): the Mac has already turned Command into
   `ControlLeft`/`ControlRight`, Control into `MetaLeft`, Option into `AltLeft`/`AltRight`. Windows uses `code` alone
   and ignores the modifier booleans. Wheel: `120` is one notch, fractions are normal; negative
   `dy` scrolls **up** and negative `dx` left, so `MOUSEEVENTF_WHEEL` gets `-dy` and `MOUSEEVENTF_HWHEEL` gets `dx`.
   `key_down` with `repeat:true` is another key-down.
5. Mac → Windows `{"type":"request_keyframe"}`,
   `{"type":"pc_options","monitor":"\\\\.\\DISPLAY2","audio":true}` (either field optional), and
   `{"type":"release_all"}` when the Mac window loses focus: release all keys and buttons.

### 6.3 `role: "pc_audio"`

`{"type":"hello","role":"pc_audio","sessionToken":"…"}`, then kind `1` audio packets with section 3's audio header:
48 kHz stereo Int16LE, 10 ms or so each. Silence need not be sent. Nothing is sent while `audio` is off.

## 7. PC on a TV

The PC's screen on a DeskBeam TV app, without a Mac. The **TV** listens and the PC dials, so Windows needs no inbound
firewall rule. The TV listens only while its app is on screen.

### 7.1 Discovery, pairing, control channel

- The TV announces `_deskbeam-tv._tcp` on port `57821` with TXT `v=3`, `name=<TV's name>`, `id=<deviceId>`.
- Every socket opens as in section 1: the PC is the client and the Noise initiator, the TV answers `welcome`. Pairing
  uses the same 12-character code, shown on the TV for 5 minutes and void after one use or 5 tries.
- PC → TV `{"type":"hello","role":"control","clientName":"…","version":"2.2.0"}`; the TV answers `pair_ok` (with
  `sharedSecret`, as a Mac does) or `auth_ok`.
- The PC sends `ping` every 2 s, the TV answers `pong`. 7 s of silence ends the connection for either side.

### 7.2 A share

1. PC → TV `{"type":"share_start","audio":true,"stats":false}`. `stats`: the TV shows frame rate, data rate and decoding
   time over the picture. During the share `{"type":"share_options","stats":true}` changes it. Both are optional: a TV
   that does not know them ignores them.
2. TV → PC `pc_start` of section 6.1 with `maxWidth` and `maxHeight` added: the PC scales the picture down to fit, keeping
   its shape. Or `pc_error`.
3. The PC opens `pc_video` and `pc_audio` to the TV and they run as in section 6, with these differences:
   - The PC decides what it shows: its primary monitor, or the one its user picked. `monitor` is ignored, and so is any
     `input`. The size and the bitrate may change during a share, with a new `pc_config` where the size does.
   - The pointer is drawn into the picture and no `cursor` is sent.
   - The TV acknowledges **every** frame it shows with `frame_ack` (section 5.2). The PC keeps at
     most 3 frames unacknowledged and skips captures beyond that, so a bad moment of Wi-Fi costs frames, not delay. It
     goes on by itself when no `frame_ack` comes for 500 ms.
4. Either side ends the share with `pc_stop`; closing the control connection ends it too. The newest share wins the TV's
   screen, whether it comes from a Mac or a PC.
