# DeskBeam

**DeskBeam** is an ultra-lightweight native Windows receiver for 1-click, low-latency Mac → Windows screen sharing over LAN or Tailscale. Built to pair seamlessly with [Cyclop](https://github.com/InM1nd/cyclop_enchanced) on macOS (or any sender implementing [DeskBeam Wire Protocol](PROTOCOL.md) v2.1+; v2.3 adds cursor shapes, frame acks and HEVC 10-bit).

- **Single ~5 MB `.exe` in pure Rust** — zero .NET, zero WebView2, zero runtime installs. Native Win32 + Direct3D 11 + Media Foundation + WASAPI.
- **Hardware GPU decoding (HEVC 10-bit, HEVC / H.265 & H.264)** — HEVC Main 10 (`P010`) is advertised only when the GPU decodes and processes `P010`, otherwise 8-bit HEVC / H.264 as before. NV12 / P010 → BGRA conversion and BT.709 color-accurate scaling directly on the GPU via `ID3D11VideoProcessor` into a low-latency waitable flip-model swap chain (`MaximumFrameLatency(1)`).
- **Edge-to-edge fullscreen** on any monitor and DPI scale (100–200%), 2K / 4K / ultrawide.
- **Mirror (with 16:9 Match PC) & Extend (virtual second display)**, low-latency **Mac system audio** (WASAPI ~55 ms jitter buffer with click-free underrun recovery, MMCSS "Pro Audio" on a dedicated audio socket), **remote mouse & keyboard control**, and **bidirectional clipboard sync**.
- **Cursor Shape Sync** — while controlling the Mac, the zero-latency local Windows cursor takes the Mac's exact cursor shape (I-beam, hand, resize arrows…), cached by hash.
- **LTR recovery** — DeskBeam acknowledges decoded frames (~every 150 ms), so after a network drop the Mac can refresh from a Long-Term Reference frame instead of sending a full keyframe.
- **Floating translucent HUD** over the stream: live resolution, FPS, codec, decode ms, bitrate, plus 1-click Fit/Fill, Sound, Control, Window/Fullscreen, and Close.
- **Dark Windows 11 Fluent UI** — rounded dark cards, pill toggles, dark title bars, custom multi-resolution app icon, and a live status dot in the tray.
- **Auto-discovery & GitHub auto-updates** — finds your Mac via Bonjour (`_deskbeam._tcp`) and updates itself from GitHub Releases with SHA-256 verification.

---

## Installation

1. Download `DeskBeam-win-x64.exe` from [Releases](https://github.com/InM1nd/deskbeam/releases/latest).
2. Place it anywhere you like (e.g., `%LOCALAPPDATA%\Programs\DeskBeam\`) and run it.
3. On first launch, if Windows SmartScreen warns about an unknown publisher, click **More info → Run anyway**.
4. The DeskBeam icon appears in your system tray. Its corner dot shows connection state: **gray** (disconnected), **green** (connected & ready), **cyan** (streaming).

**Requirements:** Windows 10 (1903+) or Windows 11 x64. For HEVC (H.265) decoding, Windows **HEVC Video Extensions** must be installed (already present on most PCs); if unavailable, DeskBeam automatically negotiates H.264.

Upgrading from older versions is automatic via **Check for Updates…** in the tray — existing pairings and settings (`%LOCALAPPDATA%\DeskBeam\config.json`) are preserved.

---

## Pairing with Cyclop (Mac)

1. On your Mac, open Cyclop's **DeskBeam** tab and click **Pair PC**. A 6-digit pairing code appears (valid for 5 minutes).
2. On Windows, the **Pair with Mac** dialog opens automatically on first run (or via tray menu → **Pair with Mac…**).
3. Select the discovered Mac — or enter its address manually (`192.168.1.42:57820` or a Tailscale MagicDNS hostname).
4. Enter the 6-digit code and click **Pair**. DeskBeam will reconnect automatically from now on.

Pairing secrets are encrypted with Windows DPAPI (`CurrentUser`) in `%LOCALAPPDATA%\DeskBeam\config.json`.

---

## Usage & Shortcuts

Start sharing with 1 click from the **display icon in Cyclop's notch header** or the **DeskBeam** tab. The viewer opens automatically on your selected Windows monitor.

| Shortcut / Action | Behavior |
|---|---|
| `F11` | Toggle borderless fullscreen ↔ resizable window (double-click does the same when Control is off) |
| `Ctrl+Alt+C` | Toggle remote mouse & keyboard Control (when enabled on Mac) |
| `Ctrl+Alt+F` | Toggle **Fit** (whole Mac screen) ↔ **Fill** (edge-to-edge crop) |
| `Ctrl+Alt+M` | Mute / unmute Mac audio on Windows |
| `Ctrl+Alt+H` | Show / hide the floating HUD bar |
| `Ctrl+Alt+Q` | Close viewer (always works, even when Control is ON) |
| `Esc` | Control OFF: close viewer. Control ON: forwarded to Mac |
| `Alt+F4` / `✕` | Close viewer and stop sharing on Mac |

### Floating HUD
Move the cursor to the top edge of the viewer (or press `Ctrl+Alt+H`) to show the compact dark HUD pill:
`2560×1440 · 60 fps · HEVC10 · 4.2 ms · 38 Mb/s` plus **Fit/Fill**, **Sound**, **Control**, **Window/Full**, and **✕**.
While controlling the Mac, the HUD waits ~350 ms at the very top edge so it never gets in the way of the Mac menu bar, and hides automatically after 2.5 s.

### Remote Control & Clipboard
- **Remote Control:** forwards mouse movement (coalesced to ~120 Hz), clicks, drags, vertical/horizontal scroll, and physical key codes (`KeyboardEvent.code`) to the Mac. Enable **Swap Ctrl ↔ Cmd** in Settings to use `Ctrl+C` / `Ctrl+V` as `Cmd+C` / `Cmd+V`.
- **Shared Clipboard:** copies plain text (up to 256 KiB, LF ⇄ CRLF normalized, echo-guarded) automatically between Mac and Windows while connected. Toggleable via **Sync clipboard** in Settings.

---

## Network & Firewall Note

All connections are initiated **from Windows → Mac** (no inbound Windows Firewall rules required).
If automatic Bonjour discovery is blocked by Windows:
1. Open **Settings → Network & Internet → Wi-Fi / Ethernet → Network profile type → Private**.
2. Or enter your Mac's `IP:port` (shown in Cyclop) or Tailscale address in **Manual Mac address**.

---

## Auto-Updates & Diagnostics

DeskBeam checks [GitHub Releases](https://github.com/InM1nd/deskbeam/releases) 15 seconds after startup (and manually via **Check for Updates…**), verifies the downloaded `.exe` against `SHA256SUMS.txt`, swaps the binary with rollback protection, and relaunches.

Runtime logs (selected GPU/CPU decoder, video/audio diagnostics): `%LOCALAPPDATA%\DeskBeam\deskbeam.log`.

---

## Architecture & Building

```
crates/deskbeam-core   Cross-platform library: protocol v2.1+, binary frames, HMAC auth, semver,
                       SHA256SUMS parser, scan-code keymap, Fit/Fill layout, config, clipboard,
                       audio jitter buffer, programmatic icon artwork (unit-tested on any OS)
crates/deskbeam-win    Windows binary (DeskBeam.exe): Win32 tray, dark Fluent dialogs, layered HUD,
                       clipboard listener, mDNS/WebSocket network, D3D11 + Media Foundation GPU
                       decoder, WASAPI audio, viewer window, DPAPI storage, GitHub updater
```

```powershell
cargo test --workspace
cargo build --release --bin DeskBeam      # → target/release/DeskBeam.exe
```

To regenerate the embedded multi-resolution icon (`crates/deskbeam-win/assets/DeskBeam.ico`) after editing `deskbeam_core::icon`:

```sh
cargo run -p deskbeam-core --example gen_ico -- crates/deskbeam-win/assets/DeskBeam.ico
```

### Releasing
Bump `version` in `[workspace.package]` of `Cargo.toml` and push a matching `vX.Y.Z` tag (or run the **Release** workflow manually). GitHub Actions tests, builds `DeskBeam-win-x64.exe`, generates `SHA256SUMS.txt`, and publishes the GitHub Release.
