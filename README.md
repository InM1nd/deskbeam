# DeskBeam

**DeskBeam** — лёгкий приёмник для Windows, который в один клик показывает экран Mac на ПК по локальной сети (или через Tailscale) с минимальной задержкой. Отправитель на Mac — Cyclop (или любой отправитель, реализующий [DeskBeam Wire Protocol](PROTOCOL.md) (v2.1), совместимый с v1).

- Один `.exe` на несколько мегабайт, ничего устанавливать не нужно: ни .NET, ни WebView2. Чистый Rust + Win32 + Direct3D 11 + Media Foundation + WASAPI.
- Аппаратное декодирование **HEVC (H.265)** и **H.264** на видеокарте, преобразование NV12 → экран и масштабирование тоже на GPU, кадр выводится сразу после декодирования.
- Настоящий полноэкранный режим от края до края на любом мониторе и при любом масштабе (100–200 %), 2K / 4K / ultrawide.
- Режимы **Зеркало** и **Второй экран**, звук Mac (~30 мс буфер), управление Mac мышью и клавиатурой с ПК.
- Живёт в трее, сам находит Mac через Bonjour и сам обновляется с GitHub.

---

## Установка

1. Скачайте `DeskBeam-win-x64.exe` со страницы [Releases](https://github.com/InM1nd/deskbeam/releases/latest).
2. Положите файл в удобную папку (например `%LOCALAPPDATA%\Programs\DeskBeam\`) и запустите.
3. При первом запуске Windows SmartScreen может предупредить о неизвестном издателе: **Подробнее → Выполнить в любом случае**.
4. Значок DeskBeam появится в трее (возле часов). Серый значок значит «нет подключения», зелёный — «подключено», голубой — «идёт трансляция».

Требования: Windows 10 (1903+) или Windows 11 x64. Для HEVC нужно расширение **HEVC Video Extensions** из Microsoft Store (на многих ПК оно уже стоит). Если его нет, DeskBeam сам сообщает Mac, что умеет только H.264, и всё работает через H.264.

Обновление с DeskBeam 0.2.x происходит автоматически: сопряжения и настройки (`%LOCALAPPDATA%\DeskBeam\config.json`) сохраняются.

## Сопряжение с Cyclop (Mac)

1. На Mac откройте в Cyclop раздел DeskBeam и начните сопряжение. Появится 6-значный код (действует 5 минут).
2. На Windows окно **Pair with Mac** откроется само при первом запуске. Позже его можно открыть из меню трея: **Pair with Mac…**
3. Выберите найденный Mac в списке **или** введите адрес вручную: `192.168.1.42:57820` либо имя в Tailscale (`my-mac.tailnet-xxxx.ts.net`).
4. Введите код и нажмите **Pair**. Готово: при следующих запусках DeskBeam подключается сам.

Секрет сопряжения хранится в `%LOCALAPPDATA%\DeskBeam\config.json`, зашифрованный через Windows DPAPI (расшифровать его может только ваша учётная запись на этом ПК). В настройках можно удалить сопряжение (**Unpair**).

## Использование

1. На Mac нажмите **кнопку монитора в шапке чёлки** Cyclop и откройте вкладку **«Экран»**.
2. Выберите режим:
   - **Зеркало** — ПК показывает экран Mac как есть.
   - **Второй экран** — Mac получает дополнительный виртуальный дисплей с разрешением монитора ПК (например 2560×1440): картинка 1:1, от края до края, без полос.
3. При желании включите **звук** (системный звук Mac играет на ПК) и **управление** (мышь и клавиатура ПК управляют Mac).
4. Запустите трансляцию: окно просмотра на Windows откроется само, на весь экран выбранного монитора.

| Клавиша / действие | Что делает |
|---|---|
| `F11` | Полноэкранный режим ↔ обычное окно (двойной клик — то же, когда управление выключено) |
| `Ctrl+Alt+C` | Включить / выключить управление Mac (если оно разрешено в Cyclop) |
| `Ctrl+Alt+F` | **Fit** (весь экран Mac, возможны чёрные полосы) ↔ **Fill** (без полос, края обрезаются) |
| `Ctrl+Alt+M` | Выключить / включить звук Mac на ПК |
| `Ctrl+Alt+Q` | Закрыть просмотр (работает всегда, в том числе при включённом управлении) |
| `Esc` | Управление выключено: закрыть просмотр. Управление включено: `Esc` уходит на Mac |
| `Alt+F4` / ✕ окна | Закрыть просмотр (Mac получает уведомление и останавливает трансляцию) |

В оконном режиме заголовок окна показывает имя Mac, разрешение, FPS, кодек (и декодирует ли GPU), режим, Fit/Fill, звук и состояние управления. В полноэкранном режиме переключения горячими клавишами подтверждаются коротким уведомлением из трея.

Управление: при включённом управлении все клавиши (`Esc`, `Tab`, `Backspace`, стрелки, буквы, модификаторы) и мышь (клики, правая и средняя кнопки, колесо, горизонтальная прокрутка) уходят на Mac. Клавиши передаются по физическому положению (как `KeyboardEvent.code`), поэтому раскладка определяется на Mac. Локально остаются только `F11`, `Ctrl+Alt+C/F/M/Q` и `Alt+F4`. `AltGr` никогда не срабатывает как `Ctrl+Alt`. Клавиша `Win` открывает меню «Пуск» Windows, это перехватить нельзя. В **Settings…** есть флажок **Swap Ctrl ↔ Cmd**: с ним `Ctrl+C` / `Ctrl+V` на ПК работают как `Cmd+C` / `Cmd+V` на Mac.

Пока окно просмотра открыто, ПК не уходит в сон и не гасит экран.

**Settings…** (в меню трея):
- **Viewer monitor**: монитор, на котором открывается просмотр. Его реальное разрешение в физических пикселях (например 2560×1440 даже при масштабе 150 %) передаётся на Mac сразу после сохранения; по нему Cyclop создаёт **Второй экран**.
- **Start the viewer in fullscreen**, **Fill the screen by default**, **Swap Ctrl ↔ Cmd**.
- **Start DeskBeam with Windows**: автозапуск (`HKCU\…\Run`).
- **Check for updates automatically**.
- **Manual Mac address**: адрес Mac вручную, если Bonjour не работает.
- **Paired Macs**: список сопряжённых Mac, кнопка **Unpair**.
- Версия DeskBeam и кнопка **Check for Updates…**

## Совет: сеть «Частная» и брандмауэр

Все соединения идут **от Windows к Mac**. Поиск Mac через Bonjour (mDNS) в сети с профилем **«Общедоступная»** часто заблокирован; при первом запуске Windows может спросить, разрешить ли DeskBeam доступ к сети (разрешите для частных сетей). Если Mac не находится:

1. **Параметры → Сеть и Интернет → Wi-Fi (или Ethernet) → ваша сеть → Тип профиля сети → Частная сеть.**
2. Либо просто введите адрес Mac вручную (IP и порт показаны в Cyclop). Так же это работает в публичном Wi-Fi и через **Tailscale**: укажите Tailscale-IP `100.x.y.z:57820` или MagicDNS-имя Mac.

На Mac проверьте, что брандмауэр macOS разрешает входящие подключения для Cyclop.

## Автообновление

DeskBeam сам проверяет [GitHub Releases](https://github.com/InM1nd/deskbeam/releases) через 15 секунд после запуска и показывает уведомление, когда выходит новая версия. Обновить можно и вручную: **Check for Updates…** в меню трея.

Как устроено обновление: новый `DeskBeam-win-x64.exe` скачивается во `%TEMP%`, его SHA-256 сверяется с `SHA256SUMS.txt` из того же релиза (при несовпадении обновление отменяется). Затем DeskBeam закрывается, файл заменяется (при ошибке возвращается старая версия) и программа перезапускается.

Диагностика: `%LOCALAPPDATA%\DeskBeam\deskbeam.log` (выбранный декодер, ошибки видео/звука).

---

## English overview

DeskBeam is a tiny native Windows tray receiver for one-click, low-latency Mac → PC screen sharing over LAN or Tailscale: mirror or extended (virtual second) display, Mac system audio, and remote mouse & keyboard control. It is a single self-contained `DeskBeam-win-x64.exe` written in Rust (no .NET, no WebView2), and it needs no installation.

- **Discovery**: mDNS `_deskbeam._tcp.local.` (`mdns-sd`, pure Rust; TXT `v=1`, IPv4 preferred), plus a manual `host:port` and the last known address, so it also works where mDNS is blocked.
- **Control channel**: outgoing WebSocket (`tokio-tungstenite`, `TCP_NODELAY`) to the Mac, HMAC-SHA256 challenge auth after one-time 6-digit pairing, secret protected with DPAPI (same format as 0.x). Ping every 5 s, 15 s pong timeout, reconnect backoff 1 s → 2 s → 5 s.
- **Display & codecs**: `hello` / `display_info` report the viewer monitor's true physical resolution (`EnumDisplaySettingsW`, PerMonitorV2 DPI awareness). `codecs` is `["hevc","h264"]` only when an HEVC decoder MFT is installed and accepts a stream at startup, otherwise `["h264"]`.
- **Video**: Media Foundation decoder MFT (synchronous Microsoft H.264 / HEVC decoders, DXVA on the GPU through `IMFDXGIDeviceManager`, `CODECAPI_AVLowLatencyMode`), software-MFT fallback with a CPU upload path for GPU-less machines / VMs. `ID3D11VideoProcessor` converts NV12 → BGRA with hardware scaling straight into a flip-model swap chain (`FLIP_DISCARD`, 2 buffers, tearing allowed when supported, frame latency 1). Fit / Fill via source/destination rectangles. A backlog of more than 8 frames skips to the newest keyframe (or requests one), so latency never accumulates.
- **Audio**: event-driven shared-mode WASAPI (48 kHz stereo Int16, auto-convert to the mix format) fed from a jitter buffer: 30 ms cushion, trimmed past 100 ms, silence on underrun. Instant mute.
- **Remote control**: native `WM_MOUSE*` / `WM_KEY*` handling. Scan code + extended flag → W3C `KeyboardEvent.code`, coordinates normalized to the displayed picture (Fit bars / Fill crop aware), held keys/buttons released when control turns off, focus is lost or the viewer closes. Optional Ctrl ↔ Cmd swap.
- **Updates**: GitHub Releases `latest` (`reqwest` + rustls, no OpenSSL), SHA-256 checked against `SHA256SUMS.txt`, swap script with rollback, relaunch.

Protocol: see [PROTOCOL.md](PROTOCOL.md).

### Layout

```
crates/deskbeam-core   cross-platform: protocol, frames, auth, version, SHA256SUMS, keymap, layout,
                       config, audio jitter buffer, tray icon artwork (unit-tested on any OS)
crates/deskbeam-win    DeskBeam.exe: app/tray, dialogs, network, video (D3D11 + MF), audio (WASAPI),
                       viewer, storage (config/DPAPI/autostart), updater
```

### Build

```powershell
cargo test --workspace
cargo build --release --bin DeskBeam      # → target/release/DeskBeam.exe
```

`deskbeam-core` tests run on any OS (`cargo test -p deskbeam-core`). The Windows binary builds on `x86_64-pc-windows-msvc`; on other platforms `deskbeam-win` compiles to a stub.

### Releasing

Bump `version` in `[workspace.package]` of `Cargo.toml`, then push a tag `vX.Y.Z` with the same version (or run the **Release** workflow manually). The workflow refuses a tag that differs from `Cargo.toml`, tests, builds `DeskBeam-win-x64.exe`, writes `SHA256SUMS.txt` and creates the GitHub Release.
