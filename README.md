# O-Panel

**O-Panel** is a lightweight macOS companion dashboard for an older Android tablet. The “O” stands for **OLED**: the tablet becomes an always-available auxiliary display for the Mac, connected over USB rather than Wi-Fi.

The dashboard runs in the tablet’s browser. A small Rust service on the Mac serves the page and streams live data over WebSocket. Android Debug Bridge (ADB) reverse port forwarding connects the tablet’s `localhost` to the Mac.

```text
macOS data sources ── O-Panel Rust service :8765 ── ADB reverse over USB ── Android browser
                             HTTP + WebSocket
```

## Features

- Clock dashboard with date, 12/24-hour format, optional seconds, calendar, and light/dark appearance.
- LCD-inspired alternative at `/lcd.html`, with the same music and notification WebSocket protocol.
- Now Playing metadata, album artwork when the source provides it, progress, and playback/volume controls.
- macOS notification list with per-notification dismissal and local dismissal history.
- A second page with CPU, per-core activity, memory, swap, network traffic, disk usage, and top processes.
- USB connection status, fullscreen, screen dimming, and WakeLock controls.
- No frontend frameworks, CDNs, or internet connection required on the tablet.

## Requirements

- A Mac running macOS. The bundled `media-control` adapter targets macOS and supports Intel Macs; Apple Silicon may require a compatible `media-control` build.
- An Android tablet with Developer options and USB debugging enabled.
- Android Platform Tools (`adb`).
- Rust and Cargo to build the native backend.
- A browser on Android with JavaScript enabled.

The tablet does not need Wi-Fi or internet access. The computer needs internet only if Rust dependencies must be fetched for the first build.

## Project layout

```text
O-Panel/
├── deskdeck                         # built Rust server (generated)
├── index.html                       # standard dashboard, served at /
├── lcd.html                         # standalone LCD dashboard source
├── server.js                        # legacy Node backend (optional)
├── start-usb.sh                     # device check, adb reverse, server start
├── build-rust.sh                    # builds and copies the Rust executable
├── com.deskdeck.bridge.plist         # optional macOS LaunchAgent
├── backend/
│   └── src/
│       ├── main.rs                  # HTTP, WebSocket, client state, sync loop
│       ├── nowplaying.rs            # media source discovery and artwork
│       ├── notifications.rs         # macOS notification database reader
│       ├── system.rs                # native system metrics
│       └── util.rs                  # common helpers
└── tools/media-control/             # bundled macOS MediaRemote helper
```

## Build

Install the minimal Rust toolchain if needed:

```sh
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source "$HOME/.cargo/env"
```

Build O-Panel from the project directory:

```sh
chmod +x build-rust.sh start-usb.sh
./build-rust.sh
```

The script runs Cargo in release mode and copies the executable to `./deskdeck`. The release profile optimizes for a small binary using size optimization, LTO, one codegen unit, abort-on-panic, and stripping.

## Connect the tablet over USB

1. On Android, enable **Developer options** and **USB debugging**.
2. Connect the tablet to the Mac and accept its USB debugging prompt.
3. From the project directory, run:

   ```sh
   ./start-usb.sh
   ```

The script finds ADB and the connected device, configures `adb reverse tcp:8765 tcp:8765`, checks or starts the server, and opens the dashboard on the tablet. To configure the connection without opening the browser:

```sh
./start-usb.sh --no-open
```

Open these addresses in the tablet browser:

- `http://localhost:8765/` — standard dashboard.
- `http://localhost:8765/lcd.html` — LCD dashboard when using the Node backend. The Rust server currently serves `/` and `/index.html`; it does not serve `/lcd.html`.

The tablet’s `localhost` is forwarded to the Mac by ADB. If the USB cable is unplugged or ADB restarts, run `./start-usb.sh` again.

## Dashboard views

### Standard view

The standard dashboard is served from `index.html`. It includes the clock, notification panel, and Now Playing widget. The clock opens a calendar when tapped. The Settings dialog includes the light/dark/LCD appearance selector, seconds visibility, WakeLock, and a refresh action.

The LCD option navigates to `/lcd.html` and stores the choice in browser storage/cookie. To select the LCD page at `/` on subsequent visits, the HTTP server must implement the preference routing. The current Rust backend serves `index.html` directly and does not implement that cookie-based selection; `server.js` contains the optional routing and `/lcd.html` route.

### LCD view

`lcd.html` is a self-contained alternative with a calculator/watch-inspired green LCD, instrument bezel, notification list, digital clock, Now Playing module, physical-style controls, brightness dimmer, fullscreen, and settings. It uses the same WebSocket messages as the standard page.

The HTML file is standalone, but serving it at `/lcd.html` requires an HTTP handler for that path. The legacy Node backend (`server.js`) includes that handler. To use it with the Rust backend, add an equivalent route and load `lcd.html`; otherwise open the file through a local static server that also proxies WebSocket to port 8765.

### System resources

Swipe left on the standard dashboard or select the second page indicator to open **System Resources**. It reports:

- Total and per-core CPU utilization, load averages, and top processes.
- Memory use, application/wired/compressed breakdown, and swap.
- Network receive/transmit rates and totals.
- Root volume disk use and free space.

Metrics are sampled only while at least one connected client has the system page open. The first CPU sample may show zero because utilization requires two readings; subsequent samples contain measured values.

## WebSocket and synchronization

The Rust service listens on `127.0.0.1:8765` and serves the dashboard over HTTP. The page opens a WebSocket to the same host and port. A snapshot contains player and notification state; subsequent messages update either part independently. The browser sends playback commands, refresh requests, ping messages, and system-page requests.

The Rust service waits without running the polling loop when no tablet is connected. With clients connected, it checks Now Playing periodically, refreshes notifications periodically, and resends elapsed time to keep the progress display aligned. Artwork is sent when it changes. System metrics are requested at about 1 Hz only while the system page is visible.

The legacy Node backend supports HTTP, WebSocket, Now Playing, notifications, and the LCD route. It does **not** implement the system-metrics message; CPU/RAM/network/disk data require the Rust `deskdeck` server.

## Now Playing and album artwork

The Rust backend tries available sources in order, including `media-control`, Kaset, `nowplaying-cli`, AppleScript support for Music/Spotify/iTunes, and browser fallbacks. The `media-control` helper is bundled under `tools/media-control/`; the backend also checks common Homebrew and MacPorts paths.

Album artwork is source-dependent. MediaRemote artwork may arrive as TIFF and is converted to JPEG on track changes. The dashboard shows a generated fallback when the active player does not provide image data. Browser-based media fallbacks on macOS may require enabling **Allow JavaScript from Apple Events** in the browser’s Develop/Developer menu.

To see which helper is active, check `/health`:

```sh
curl -s http://127.0.0.1:8765/health
```

The `mediaControl` and `nowplayingCli` fields report the discovered executables.

## macOS permissions

### Notifications: Full Disk Access

O-Panel reads the macOS user notification database at:

```text
~/Library/Group Containers/group.com.apple.usernoted/db2/db
```

Grant **Full Disk Access** to the process that runs O-Panel:

1. Open **System Settings → Privacy & Security → Full Disk Access**.
2. Add the `deskdeck` executable located in the project directory.
3. Restart the server after granting access.

When launched by the LaunchAgent, add the executable itself, not only Terminal. Rebuilding the binary may require removing and re-adding it to Full Disk Access.

You can check that the database is readable with:

```sh
sqlite3 -readonly "$HOME/Library/Group Containers/group.com.apple.usernoted/db2/db" \
  "select count(*) from record;"
```

The Rust backend invokes `/usr/bin/sqlite3` in read-only mode and parses notification payloads in-process.

### Automation

macOS may request Automation access the first time O-Panel controls a media app or System Events. Allow the relevant app under **System Settings → Privacy & Security → Automation**. If O-Panel runs from a LaunchAgent, grant access to that executable where macOS lists it.

## Controls and stored preferences

- **12H/24H and seconds:** clock display controls/settings.
- **Calendar:** tap the clock/date area.
- **Notifications:** dismiss individual items or clear the visible list; dismissed IDs are stored in browser `localStorage`.
- **Media:** previous, play/pause, next, volume up/down (available commands depend on the active source).
- **Brightness:** a black overlay dims the browser view; the chosen value is stored locally.
- **Fullscreen:** uses the browser Fullscreen API when supported.
- **WakeLock:** requests a screen wake lock when supported. Availability depends on browser, Android version, and secure-context behavior.
- **Theme and clock preferences:** stored in browser `localStorage` and are local to that browser profile.

## Run the server manually

Start the Rust service in the foreground:

```sh
./deskdeck
```

Stop it with `Ctrl+C`. The server binds to `127.0.0.1:8765`; the tablet reaches it through ADB reverse forwarding.

## Optional macOS LaunchAgent

The supplied plist starts O-Panel at user login and keeps it alive. It prefers the Rust binary when present and falls back to Node otherwise.

```sh
mkdir -p "$HOME/Library/LaunchAgents"
cp ./com.deskdeck.bridge.plist "$HOME/Library/LaunchAgents/"
plutil -lint "$HOME/Library/LaunchAgents/com.deskdeck.bridge.plist"

launchctl bootout "gui/$(id -u)/com.deskdeck.bridge" 2>/dev/null || true
launchctl bootstrap "gui/$(id -u)" "$HOME/Library/LaunchAgents/com.deskdeck.bridge.plist"
launchctl enable "gui/$(id -u)/com.deskdeck.bridge"
launchctl kickstart -k "gui/$(id -u)/com.deskdeck.bridge"
```

Inspect or stop it with:

```sh
launchctl print "gui/$(id -u)/com.deskdeck.bridge"
tail -f "$HOME/Library/Logs/DeskDeck.log"
tail -f "$HOME/Library/Logs/DeskDeck.error.log"
launchctl bootout "gui/$(id -u)/com.deskdeck.bridge"
```

ADB reverse is tied to the USB/ADB session and may still need to be re-established after reconnecting the tablet.

## Health check

```sh
curl -s http://127.0.0.1:8765/health
```

The Rust service returns fields such as:

```json
{
  "ok": true,
  "clients": 1,
  "sysClients": 0,
  "mediaControl": "/path/to/media-control",
  "nowplayingCli": "/path/to/nowplaying-cli",
  "notificationsError": null,
  "uptime": 42
}
```

`clients` is the number of active WebSocket clients. `sysClients` counts clients currently viewing system metrics. `notificationsError` describes a notification access/read error, if any.

## Troubleshooting

### The tablet cannot open the dashboard

```sh
adb devices
adb reverse --list
curl -s http://127.0.0.1:8765/health
```

The device should show as `device`, the reverse list should contain `tcp:8765`, and the health endpoint should return `"ok":true`. Re-run `./start-usb.sh` after reconnecting the cable.

### Port 8765 is already in use

```sh
lsof -nP -iTCP:8765 -sTCP:LISTEN
```

Stop the old O-Panel server before starting another instance. Do not run the Rust and Node backends simultaneously on the same port.

### The dashboard connects, but system metrics are blank

Use the Rust `./deskdeck` backend. The Node fallback does not implement system metrics. Open the second page and allow a couple of samples for CPU utilization to become available.

### Notifications are empty or show a permission error

Check `/health` and grant Full Disk Access to the actual `deskdeck` process. Confirm the notification database is readable with the SQLite command above, then restart O-Panel.

### Music metadata is missing

Confirm the Mac is actively playing media and that `/health` reports a discovered `mediaControl` or `nowplayingCli`. Some browser sources require the browser’s Apple Events JavaScript permission. Source APIs may omit artwork even when title and artist are available.

### The LCD URL returns 404

The current Rust server serves the standard `index.html` page and health endpoint. `/lcd.html` is implemented by the legacy Node backend only. Add an LCD route to Rust or run a suitable static HTTP server with the O-Panel WebSocket endpoint before expecting that URL to work.

### JavaScript is disabled in the tablet browser

O-Panel requires JavaScript for the clock, WebSocket, player, notifications, and controls. Enable JavaScript in the browser settings and reload the page.

## Legacy Node backend

`server.js` is retained as an optional, older backend. It uses Node.js and the `ws` package:

```sh
npm install
npm start
```

Use the Rust backend for the complete feature set, especially system resources. The Node server and Rust server both use port `8765`, so only one can run at a time.

## License

This project is distributed under the MIT License. See the repository license file for details.
