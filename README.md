# DeskBeam

**DeskBeam** — лёгкий приёмник для Windows, который в один клик показывает экран Mac на ПК по локальной сети (или через Tailscale) с минимальной задержкой. Отправитель на Mac — Cyclop (или любой отправитель, реализующий [DeskBeam Wire Protocol v2](PROTOCOL.md), совместимый с v1).

- Один `.exe`, ничего устанавливать не нужно (используется WebView2, он уже есть в Windows 10/11).
- Аппаратное декодирование H.264 через WebCodecs, плавные 60 FPS без накопления задержки.
- Настоящий полноэкранный режим от края до края на любом мониторе и при любом масштабе (100–200 %).
- Режимы **Зеркало** и **Второй экран**, звук Mac, управление Mac мышью и клавиатурой с ПК.
- Живёт в трее, сам находит Mac через Bonjour и сам обновляется с GitHub.

---

## Установка

1. Скачайте `DeskBeam-win-x64.exe` со страницы [Releases](https://github.com/InM1nd/deskbeam/releases/latest).
2. Положите файл в удобную папку (например `%LOCALAPPDATA%\Programs\DeskBeam\`) и запустите.
3. При первом запуске Windows SmartScreen может предупредить о неизвестном издателе: **Подробнее → Выполнить в любом случае**.
4. Значок DeskBeam появится в трее (возле часов). Серый значок значит «нет подключения», зелёная точка — «подключено», голубой экран — «идёт трансляция».

Требования: Windows 10 (1903+) или Windows 11 x64 и Microsoft Edge WebView2 Runtime (на Windows 11 он есть всегда, на Windows 10 обычно ставится вместе с Edge).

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
| `Ctrl+Alt+Q` | Закрыть просмотр (работает всегда, в том числе при включённом управлении) |
| `Esc` | Управление выключено: закрыть просмотр. Управление включено: `Esc` уходит на Mac |
| Кнопка ✕ / `Alt+F4` | Закрыть просмотр (Mac получает уведомление и останавливает трансляцию) |
| Мышь к верхнему краю | Панель: имя Mac, разрешение, FPS, кодек и кнопки. При включённом управлении задержите курсор у самого верхнего края на полсекунды (верх картинки — строка меню Mac) |

Кнопки на панели:
- **Fit / Fill**: *Fit* показывает весь экран Mac (в режиме Зеркало возможны чёрные полосы по бокам, если пропорции экранов разные), *Fill* заполняет монитор без полос, обрезая края. В режиме Второй экран пропорции совпадают, и *Fit* уже заполняет экран целиком.
- **Mute / Unmute**: выключить звук Mac на ПК. Надпись «No sound» значит, что звук выключен в Cyclop.
- **Control**: управление мышью и клавиатурой (то же, что `Ctrl+Alt+C`). Кнопка неактивна, если управление выключено в Cyclop.
- **Fullscreen / Window** и **✕**.

Управление: при включённом управлении все клавиши (`Esc`, `Tab`, `Backspace`, стрелки, буквы, модификаторы) и мышь (клики, правая кнопка, колесо) уходят на Mac. Локально остаются только `F11`, `Ctrl+Alt+C` и `Ctrl+Alt+Q`. Клавиша `Win` открывает меню «Пуск» Windows, это перехватить нельзя. В **Settings…** есть флажок **swap Ctrl ↔ Cmd**: с ним `Ctrl+C` / `Ctrl+V` на ПК работают как `Cmd+C` / `Cmd+V` на Mac.

Звук: играет с буфером ~50 мс и никогда не отстаёт от картинки больше чем на ~150 мс. Отдельно нажимать на окно для включения звука не нужно.

Пока окно просмотра открыто, ПК не уходит в сон и не гасит экран.

**Settings…** (в меню трея):
- **Viewer monitor**: монитор, на котором открывается просмотр. Его реальное разрешение в физических пикселях (например 2560×1440 даже при масштабе 150 %) передаётся на Mac сразу после сохранения; по нему Cyclop создаёт **Второй экран**.
- **Open viewer in fullscreen**: открывать просмотр на весь экран.
- **Start DeskBeam with Windows**: автозапуск (`HKCU\…\Run`).
- **Remote control: swap Ctrl ↔ Cmd**: при управлении Mac клавиша `Ctrl` работает как `Cmd` (и наоборот). По умолчанию выключено.
- **Mac address override**: адрес Mac вручную, если Bonjour не работает.
- **Paired Macs**: список сопряжённых Mac, кнопка **Unpair**.
- **Check for Updates**, а также флажок автоматической проверки.

## Совет: сеть «Частная» и брандмауэр

Все соединения идут **от Windows к Mac**, поэтому брандмауэр Windows не спрашивает разрешений. Но поиск Mac через Bonjour (mDNS) в сети с профилем **«Общедоступная»** часто заблокирован. Если Mac не находится:

1. **Параметры → Сеть и Интернет → Wi-Fi (или Ethernet) → ваша сеть → Тип профиля сети → Частная сеть.**
2. Либо просто введите адрес Mac вручную (IP и порт показаны в Cyclop). Так же это работает в публичном Wi-Fi и через **Tailscale**: укажите Tailscale-IP `100.x.y.z:57820` или MagicDNS-имя Mac.

На Mac проверьте, что брандмауэр macOS разрешает входящие подключения для Cyclop.

## Автообновление

DeskBeam сам проверяет [GitHub Releases](https://github.com/InM1nd/deskbeam/releases) при запуске и показывает уведомление, когда выходит новая версия. Обновить можно и вручную: **Check for Updates…** в меню трея.

Как устроено обновление: новый `DeskBeam-win-x64.exe` скачивается во `%TEMP%`, его SHA-256 сверяется с `SHA256SUMS.txt` из того же релиза (при несовпадении обновление отменяется). Затем DeskBeam закрывается, файл заменяется (при ошибке возвращается старая версия) и программа перезапускается.

---

## English overview

DeskBeam is a tiny Windows tray receiver for one-click, low-latency Mac → PC screen sharing over LAN or Tailscale: mirror or extended (virtual second) display, Mac system audio, and remote mouse & keyboard control. It is a single self-contained `DeskBeam-win-x64.exe` (.NET 8 WinForms + WebView2), and it needs no installation.

- **Discovery**: Bonjour `_deskbeam._tcp.local.` (Zeroconf), plus a manual `host:port` and the last known address. This means it also works where mDNS is blocked.
- **Control channel**: outgoing WebSocket to the Mac (`ws://mac:57820/`), with HMAC-SHA256 challenge auth after one-time 6-digit pairing. The secret is DPAPI-protected. The client sends a keepalive ping every 5 s and reconnects with 1 s, then 2 s, then 5 s backoff.
- **Display**: `hello` / `display_info` report the viewer monitor's true physical resolution (`EnumDisplaySettings`), sent again whenever the monitor is changed in Settings. Fullscreen is a borderless window placed with `SetWindowPos` over the exact monitor bounds (re-applied on load, on show and after `WM_DPICHANGED`), with WinForms auto-scaling off.
- **Video**: the WebView2 page is served from `http://127.0.0.1:<random>/`. That origin is a secure context, so WebCodecs works, and its `ws://` connection to the Mac is not blocked as mixed content. The page decodes H.264 Annex B access units (13-byte header) with `VideoDecoder`, using `optimizeForLatency` and preferring hardware. It only drops deltas when more than 5 frames are queued (hardware decoders normally hold 2–4), then requests a keyframe, so latency never accumulates. Fit / Fill toggle; 1:1 blit when sizes match.
- **Audio**: binary packets with `byte[0] == 0x80` carry Int16LE PCM. An inline `AudioWorklet` plays them from a ~50 ms ring buffer and drops the oldest samples past ~150 ms. WebView2 runs with `--autoplay-policy=no-user-gesture-required`, so sound starts without a click.
- **Remote control**: when the Mac allows it (`control` in `stream_start` / `video_config` / `stream_options`), pointer (coalesced per animation frame, ≤ ~120 Hz), buttons, wheel and keys go to the Mac as `{"type":"input",…}` on the video WebSocket, with coordinates normalized to the displayed picture. Held keys/buttons are released when control is turned off, focus is lost or the socket closes. Optional Ctrl ↔ Cmd swap.
- **Hotkeys**: `F11` toggles fullscreen, `Ctrl+Alt+C` toggles control, `Ctrl+Alt+Q` always closes. `Esc` closes while control is off (with control on it goes to the Mac). The ✕ button or `Alt+F4` closes too, and the viewer sends `viewer_closed` to the Mac.
- **Updates**: GitHub Releases `latest`, with the SHA-256 checked against `SHA256SUMS.txt`, a swap script that rolls back on failure, then a relaunch.

Protocol: see [PROTOCOL.md](PROTOCOL.md).

### Build

```powershell
dotnet test tests/DeskBeam.Tests/DeskBeam.Tests.csproj
dotnet publish src/DeskBeam/DeskBeam.csproj -c Release -o publish   # → publish/DeskBeam.exe
```

`DeskBeam.Core` (protocol models, HMAC, frame header parser, semver, SHA256SUMS parser, config model) targets plain `net8.0`, and its tests run on any OS.

### Releasing

Push a tag `vX.Y.Z`, or run the **Release** workflow manually with a version. CI tests, publishes `DeskBeam-win-x64.exe` with `-p:Version=X.Y.Z`, writes `SHA256SUMS.txt` and creates the GitHub Release.
