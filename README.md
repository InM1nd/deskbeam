# DeskBeam

**DeskBeam** — лёгкий приёмник для Windows, который в один клик показывает экран Mac на ПК по локальной сети (или через Tailscale) с минимальной задержкой. Отправитель на Mac — Cyclop (или любой отправитель, реализующий [DeskBeam Wire Protocol v1](PROTOCOL.md)).

- Один `.exe`, ничего устанавливать не нужно (используется WebView2, он уже есть в Windows 10/11).
- Аппаратное декодирование H.264 через WebCodecs, без накопления задержки.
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

Запустите трансляцию на ПК в Cyclop: окно просмотра на Windows откроется само, на весь экран выбранного монитора.

| Клавиша / действие | Что делает |
|---|---|
| `F11` или двойной клик | Полноэкранный режим ↔ обычное окно |
| `Esc` | Закрыть просмотр (Mac получает уведомление и останавливает трансляцию) |
| Кнопка ✕ / `Alt+F4` | То же, что `Esc` |
| Мышь к верхнему краю | Панель: имя Mac, разрешение, FPS, кодек, кнопки |

Пока окно просмотра открыто, ПК не уходит в сон и не гасит экран.

**Settings…** (в меню трея):
- **Viewer monitor**: монитор, на котором открывается просмотр (его разрешение передаётся на Mac).
- **Open viewer in fullscreen**: открывать просмотр на весь экран.
- **Start DeskBeam with Windows**: автозапуск (`HKCU\…\Run`).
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

DeskBeam is a tiny Windows tray receiver for one-click, low-latency Mac → PC screen sharing over LAN or Tailscale. It is a single self-contained `DeskBeam-win-x64.exe` (.NET 8 WinForms + WebView2), and it needs no installation.

- **Discovery**: Bonjour `_deskbeam._tcp.local.` (Zeroconf), plus a manual `host:port` and the last known address. This means it also works where mDNS is blocked.
- **Control channel**: outgoing WebSocket to the Mac (`ws://mac:57820/`), with HMAC-SHA256 challenge auth after one-time 6-digit pairing. The secret is DPAPI-protected. The client sends a keepalive ping every 5 s and reconnects with 1 s, then 2 s, then 5 s backoff.
- **Video**: the WebView2 page is served from `http://127.0.0.1:<random>/`. That origin is a secure context, so WebCodecs works, and its `ws://` connection to the Mac is not blocked as mixed content. The page decodes H.264 Annex B access units (13-byte header) with `VideoDecoder`, using `optimizeForLatency` and preferring hardware. It drops late delta frames and requests a keyframe, so latency never accumulates.
- **Hotkeys**: `F11` or double-click toggles fullscreen. `Esc`, the ✕ button or `Alt+F4` closes the viewer and sends `viewer_closed` to the Mac.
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
