# DeskBeam

**DeskBeam** is an ultra-lightweight native Windows app for 1-click, low-latency screen sharing between a Mac and a PC over LAN or Tailscale, in both directions: **Share Mac** (the Mac's screen on Windows) and **Open PC** (this PC's screen, sound, mouse and keyboard on the Mac). Built to pair with [Cyclop](https://github.com/InM1nd/cyclop_enchanced) on macOS, or anything that implements [DeskBeam Wire Protocol](PROTOCOL.md) v3. Every connection is end-to-end encrypted and authenticated (Noise `NNpsk0`).

- **Single ~5 MB `.exe` in pure Rust** — zero .NET, zero WebView2, zero runtime installs. Native Win32 + Direct3D 11 + Media Foundation + WASAPI.
- **Hardware GPU decoding (HEVC 10-bit, HEVC / H.265 & H.264)** — HEVC Main 10 (`P010`) is advertised only when the GPU decodes and processes `P010`, otherwise 8-bit HEVC / H.264 as before. NV12 / P010 → BGRA conversion and BT.709 color-accurate scaling directly on the GPU via `ID3D11VideoProcessor` into a low-latency waitable flip-model swap chain (`MaximumFrameLatency(1)`).
- **Edge-to-edge fullscreen** on any monitor and DPI scale (100–200%), 2K / 4K / ultrawide.
- **Mirror (with 16:9 Match PC) & Extend (virtual second display)**, low-latency **Mac system audio** (WASAPI ~55 ms jitter buffer with click-free underrun recovery, MMCSS "Pro Audio" on a dedicated audio socket), **remote mouse & keyboard control**, and **bidirectional clipboard sync**.
- **Cursor Shape Sync** — while controlling the Mac, the zero-latency local Windows cursor takes the Mac's exact cursor shape (I-beam, hand, resize arrows…), cached by hash.
- **LTR recovery** — DeskBeam acknowledges decoded frames (~every 150 ms), so after a network drop the Mac can refresh from a Long-Term Reference frame instead of sending a full keyframe.
- **Floating translucent HUD** over the stream: live resolution, FPS, codec, decode ms, bitrate, plus 1-click Fit/Fill, Sound, Control, Window/Fullscreen, and Close.
- **One window for everything** — the TV, the Mac and the app itself on the left, everything about the chosen one on the right. Changes apply at once. English and Russian. Double-click the tray icon to open it.
- **Open PC** — the Mac can open this PC: hardware HEVC / H.264 encoding on the GPU that owns the monitor (Desktop Duplication → GPU colour conversion → Media Foundation hardware encoder, no pixel on the CPU), PC sound, and the Mac's mouse and keyboard by scan code. Only paired Macs, only while **Access to this computer** is on.
- **PC on a TV** — one button or hotkey (`Ctrl+Alt+T`) shows this PC's screen on a TV that runs the DeskBeam app, tuned for games, with presets for quality and weak Wi-Fi: no Mac needed.
- **Auto-discovery & GitHub auto-updates** — finds your Mac via Bonjour (`_deskbeam._tcp`) and updates itself from GitHub Releases with SHA-256 verification.

---

## Installation

1. Download `DeskBeam-win-x64.exe` from [Releases](https://github.com/InM1nd/deskbeam/releases/latest).
2. Place it anywhere you like (e.g., `%LOCALAPPDATA%\Programs\DeskBeam\`) and run it.
3. On first launch, if Windows SmartScreen warns about an unknown publisher, click **More info → Run anyway**.
4. The DeskBeam icon appears in your system tray. Its corner dot shows connection state: **gray** (disconnected), **green** (connected & ready), **cyan** (streaming).

**Requirements:** Windows 10 (1903+) or Windows 11 x64. For HEVC (H.265) decoding, Windows **HEVC Video Extensions** must be installed (already present on most PCs); if unavailable, DeskBeam automatically negotiates H.264.

Upgrading from older versions is automatic via **Check for updates…** in the tray — settings (`%LOCALAPPDATA%\DeskBeam\config.json`) are preserved. **DeskBeam 2.0 speaks protocol v3 only:** pair each Mac once more (old pairings are not used any more), and update Cyclop on the Mac — an older Cyclop shows as "Update Cyclop on your Mac".

---

## Pairing with Cyclop (Mac)

1. On your Mac, open Cyclop's **DeskBeam** tab and click **Pair** (**Pair PC** before Cyclop 0.21). A 12-character pairing code appears, like `K7QM-2XWP-D4NR` (valid for 5 minutes).
2. On Windows, open the window (it opens by itself on the first run) and choose **Mac → Connect**, or **+ Add a device** at any time.
3. Select the discovered Mac — or enter its address manually (`192.168.1.42:57820` or a Tailscale MagicDNS hostname).
4. Type or paste the code (case, spaces and dashes don't matter) and click **Connect**. DeskBeam will reconnect automatically from now on.

The code never crosses the network: it keys the encrypted handshake, and the Mac then hands over a fresh 256-bit secret. That secret is encrypted with Windows DPAPI (`CurrentUser`) in `%LOCALAPPDATA%\DeskBeam\config.json`. A wrong code or a Mac that forgot this PC never deletes it.

---

## Usage & Shortcuts

Start sharing with 1 click from the **display icon in Cyclop's notch header** or the **DeskBeam** tab. The viewer opens automatically on your selected Windows monitor.

| Shortcut / Action | Behavior |
|---|---|
| `F11` | Toggle borderless fullscreen ↔ resizable window (double-click does the same when Control is off) |
| `Ctrl+Alt+C` | Toggle remote mouse & keyboard Control (when enabled on Mac) |
| `Ctrl+Alt+F` | Toggle **Fit** (whole Mac screen) ↔ **Fill** (edge-to-edge crop) |
| `Ctrl+Alt+M` | Mute / unmute Mac audio on Windows |
| `Ctrl+Alt+T` | Start / stop showing this PC's screen on the paired TV (works anywhere; can be changed in the window) |
| `Ctrl+Alt+H` | Show / hide the floating HUD bar |
| `Ctrl+Alt+Q` | Close viewer (always works, even when Control is ON) |
| `Esc` | Control OFF: close viewer. Control ON: forwarded to Mac |
| `Alt+F4` / `✕` | Close viewer and stop sharing on Mac |

### Floating HUD
Move the cursor to the top edge of the viewer (or press `Ctrl+Alt+H`) to show the compact dark HUD pill:
`2560×1440 · 60 fps · HEVC10 · 4.2 ms · 38 Mb/s` plus **Fit/Fill**, **Sound**, **Control**, **Window/Full**, and **✕**.
While controlling the Mac, the HUD waits ~350 ms at the very top edge so it never gets in the way of the Mac menu bar, and hides automatically after 2.5 s.

### Remote Control & Clipboard
- **Remote Control:** forwards mouse movement (coalesced to ~120 Hz), clicks, drags, vertical/horizontal scroll, and physical key codes (`KeyboardEvent.code`) to the Mac. Turn on **Ctrl works as Cmd** to use `Ctrl+C` / `Ctrl+V` as `Cmd+C` / `Cmd+V`.
- **Shared Clipboard:** copies plain text (up to 256 KiB, LF ⇄ CRLF normalized, echo-guarded) automatically between Mac and Windows while connected. **Shared clipboard** turns it off.

---

## Open PC (control this PC from your Mac)

Start it from Cyclop on the Mac. While a session runs, the tray tooltip says **"&lt;Mac&gt; is controlling this PC"**, and the tray menu has **Stop remote session**; quitting DeskBeam stops it too. Turn **Access to this computer** off (window → Mac) to refuse every request (it is on by default).

- **Picture:** the selected monitor (switchable from the Mac) at its own resolution (scaled down only above 4K), up to the Mac's frame rate and the monitor's refresh rate. The GPU's own HEVC or H.264 encoder is used (low latency, constant bitrate, no B-frames); Microsoft's software H.264 encoder is the fallback. A still screen costs nothing: after a few refinement frames nothing is sent until something changes.
- **Sound:** whatever the PC plays (default output device, followed when it changes), 48 kHz stereo.
- **Input:** mouse and keys arrive by physical position (scan code), so the PC's keyboard layout applies. Every held key and button is released when the Mac window loses focus, when the session ends, and when DeskBeam quits. The PC and its display stay awake during a session.
- **Clipboard sync** keeps working.

**Limits.** DeskBeam runs as your user, so Windows keeps a few screens from it: **UAC prompts, the lock / sign-in screen and windows of elevated (administrator) apps** can't be shown or controlled — the picture pauses on the secure desktop, and a session that stays on the lock screen for a minute ends with "locked". DeskBeam 2.0 has no system service to get around this. After a reboot nobody is signed in, so sign in on the PC once before opening it from the Mac.

Check what Open PC would use on this PC, without connecting or saving anything:

```powershell
DeskBeam.exe --selftest-host
```

It lists adapters and monitors, captures each monitor (in GPU memory only), encodes 120 frames with each encoder (latency p50 / p95, sizes) and opens the sound loopback device.

---

## DeskBeam on a TV (Android TV / Google TV)

`DeskBeam-tv.apk` turns a TV with Android 13 or newer into a screen for the Mac (for a PC see the next section): Mirror, or Extend with the TV as a second monitor, with the Mac's sound. It speaks the same encrypted protocol straight to the TV's hardware decoder — no Cast, no buffer. Needs a Cyclop that knows about TVs (0.21 or newer).

1. On the TV, turn on developer options and network (USB) debugging, then from a computer: `adb connect <tv-ip>:5555` and `adb install -r DeskBeam-tv.apk`. Turn debugging off again afterwards.
2. Open **DeskBeam** on the TV and allow it to find nearby devices.
3. In Cyclop's DeskBeam tab click **Pair** and enter the code with the remote. Once.
4. From then on: open DeskBeam on the TV, press **Share** in Cyclop. **Back** ends the share.

The TV is connected only while DeskBeam is open on it. It asks for 1440p60; HEVC, or H.264.

Updates: when a newer release is out, the app shows **Update to …**. The first time Android asks you to allow DeskBeam to install apps. It installs only what is signed with the same key, and closes; open it again.

**Why "nearby devices".** A TV that can receive Miracast listens for Wi-Fi Direct all day, and its Wi-Fi leaves the Mac's channel for that about once a second: 80 ms without a packet, measured on a TCL Google TV. DeskBeam pauses that listening during a share and starts it again afterwards; Android wants this permission for the second half. Without it sharing works, with a hitch every second.

**Latency tips.** Turn on the TV's **Game** picture mode: picture processing adds delay no app can remove. A Bluetooth speaker on the TV plays noticeably later than the picture; the TV's own speakers or a cable do not.

`adb logcat -s DeskBeam` prints frame rate, bitrate, decode time and network queueing every five seconds.

---

## PC on a TV (games)

Shows this PC's screen on a TV with the DeskBeam app, picture and sound. It works without a Mac.

1. Once: on the TV open DeskBeam and choose **Connect a PC**. On the PC double-click the tray icon, press **Connect** and enter the code from the TV. The picture appears right away.
2. From then on: open DeskBeam on the TV and press **Start** or **`Ctrl+Alt+T`** on the PC, the keys also from inside a game. The same keys, the tray menu or **Back** on the TV stop it. If the TV app is not open yet, the PC waits for it for two minutes.

Everything below can be changed during a share:

| Setting | |
|---|---|
| **Game / Quality / Weak Wi-Fi** | 1440p at 30 Mbit/s with the encoder's quick mode; the screen's own size (up to 4K) at 90 Mbit/s with its finest mode; 1080p at 15 Mbit/s |
| **Screen** | The main monitor unless you pick another one. DeskBeam never follows the window in front, so a second monitor with your messages does not end up on the TV by itself |
| **Resolution** | 1080p, 1440p or 4K, never more than the screen has |
| **Sound plays** | On the TV (the PC is muted meanwhile), on the PC, or on both |
| **Numbers over the picture** | Frame rate, data rate, decoding time and Wi-Fi queue on the TV |

- **60 frames a second.** Mouse, wheel and gamepad stay on the PC; nothing is controlled from the TV.
- A share and Open PC exclude each other.

**For the lowest delay:** turn on the TV's **Game** picture mode (DeskBeam cannot do it for you), connect the PC by cable and the TV over 5 GHz Wi-Fi or by cable, and let the game run in borderless or full-screen mode on the main monitor. With a Bluetooth speaker on the TV, leave the sound on the PC.

---

## Network & Firewall Note

All connections are initiated **from Windows**, to the Mac or to the TV, Open PC included (no inbound Windows Firewall rules required).
If automatic Bonjour discovery is blocked by Windows:
1. Open **Settings → Network & Internet → Wi-Fi / Ethernet → Network profile type → Private**.
2. Or enter your Mac's `IP:port` (shown in Cyclop) or Tailscale address in **Address** (window → Mac).

---

## Auto-Updates & Diagnostics

DeskBeam checks [GitHub Releases](https://github.com/InM1nd/deskbeam/releases) 15 seconds after startup (and manually via **Check**), verifies the downloaded `.exe` against `SHA256SUMS.txt`, swaps the binary with rollback protection, and relaunches.

Runtime logs (selected GPU/CPU decoder, video/audio diagnostics): `%LOCALAPPDATA%\DeskBeam\deskbeam.log`.

---

## Architecture & Building

```
crates/deskbeam-core   Cross-platform library: protocol v3 messages, Noise secure transport, binary frames,
                       Annex B helpers, Open PC input / pacing / cursor / PCM conversion, semver,
                       SHA256SUMS parser, scan-code keymap, Fit/Fill layout, config, clipboard,
                       audio jitter buffer, programmatic icon artwork (unit-tested on any OS)
android-tv             The TV app: plain Java on the platform's own crypto, decoder and sound, no dependencies
crates/deskbeam-win    Windows binary (DeskBeam.exe): Win32 tray, dark Fluent dialogs, layered HUD,
                       clipboard listener, mDNS + secure WebSocket network, D3D11 + Media Foundation
                       GPU decoder, WASAPI audio, viewer window, Open PC host (host/: Desktop
                       Duplication, hardware encoder, SendInput, WASAPI loopback), DPAPI storage,
                       GitHub updater
```

```powershell
cargo test --workspace
cargo build --release --bin DeskBeam      # → target/release/DeskBeam.exe
```

A fake PC for testing a Mac implementation without Windows (macOS / Linux; pairs, answers `pc_start` with an Annex B file, a cursor and a 440 Hz tone, and prints the input it gets):

```sh
cargo run -p deskbeam-core --example fake_pc -- <mac-host> <port> <PAIRING-CODE|saved> --video clip.h264
```

A fake TV for testing the PC's share without a TV (pairs with the code `TESTTESTTEST` and prints what arrives):

```sh
cargo run -p deskbeam-core --example fake_tv -- --save folder
```

To regenerate the embedded multi-resolution icon (`crates/deskbeam-win/assets/DeskBeam.ico`) after editing `deskbeam_core::icon`:

```sh
cargo run -p deskbeam-core --example gen_ico -- crates/deskbeam-win/assets/DeskBeam.ico
```

The TV app builds with the Android SDK's own tools in a few seconds (see the top of `android-tv/build.sh`), and checks its handshake against the vectors in PROTOCOL.md on the way:

```sh
android-tv/build.sh                       # → dist/DeskBeam-tv.apk
```

### Releasing
Bump `version` in `[workspace.package]` of `Cargo.toml` and push a matching `vX.Y.Z` tag (or run the **Release** workflow manually). GitHub Actions tests, builds `DeskBeam-win-x64.exe` and `DeskBeam-tv.apk` (signed with the repository secrets `TV_KEYSTORE_BASE64` and `TV_KEYSTORE_PASS`), generates `SHA256SUMS.txt`, and publishes the GitHub Release.
