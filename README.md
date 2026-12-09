# DeskDeck

Panel tipo StandBy para una tablet Android antigua conectada por USB a una Mac Intel con macOS Sequoia.

La tablet abre `http://localhost:8765` y habla por WebSocket con `ws://localhost:8765`. Todo el tráfico viaja por `adb reverse`; no hace falta Wi-Fi ni Internet en la tablet.

El backend está escrito en **Rust** (Tokio + tungstenite, runtime de un solo hilo). El binario pesa ~660 KB, usa ~1 MB de RSS en reposo y no ejecuta ningún proceso externo mientras no haya una tablet conectada.

## Archivos

```
~/deskdeck-bridge/
├── deskdeck                      # binario Rust compilado
├── index.html                    # frontend autónomo (sin CDN, sin frameworks)
├── start-usb.sh                  # adb reverse + arranque/verificación
├── build-rust.sh                 # compila backend/ y copia el binario
├── com.deskdeck.bridge.plist     # LaunchAgent
├── tools/media-control/          # copia local de media-control (MediaRemote)
├── backend/
│   ├── Cargo.toml
│   └── src/
│       ├── main.rs               # HTTP, WebSocket, bucle de sincronización
│       ├── nowplaying.rs         # media-control, Kaset, nowplaying-cli y navegadores
│       ├── notifications.rs      # sqlite3 + parser de bplist
│       ├── system.rs             # CPU, memoria, red, disco y procesos nativos
│       └── util.rs               # hash, fechas, ejecución de comandos
├── server.js                     # backend Node heredado (opcional)
└── README.md
```

## 1. Compilar

Instala Rust una vez (toolchain mínimo):

```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
source "$HOME/.cargo/env"
```

Compila y copia el binario:

```bash
cd ~/deskdeck-bridge
chmod +x build-rust.sh start-usb.sh
./build-rust.sh
```

Equivale a:

```bash
cargo build --release --manifest-path backend/Cargo.toml
cp backend/target/release/deskdeck .
```

El perfil de release usa `opt-level = "z"`, LTO, `panic = "abort"` y `strip`, por eso el binario queda en ~660 KB.

## 2. Now Playing

Desde macOS 15.4 MediaRemote está restringido y `nowplaying-cli` devuelve `null` en muchos casos. Por eso el backend usa como fuente principal **media-control**, que incluye un adaptador para seguir leyendo MediaRemote en Sequoia.

El repositorio trae una copia funcional en `tools/media-control/`; no hace falta instalarla. Si prefieres Homebrew:

```bash
brew install media-control
```

El backend busca, en este orden:

```
<directorio del binario>/tools/media-control/bin/media-control
<directorio actual>/tools/media-control/bin/media-control
/usr/local/opt/media-control/bin/media-control
/opt/homebrew/opt/media-control/bin/media-control
/opt/local/bin/media-control
/usr/local/bin/media-control
/opt/homebrew/bin/media-control
```

Cadena de respaldo:

1. `media-control` (cualquier reproductor que use MediaRemote: Spotify, Música, TIDAL, Kaset, navegadores…).
2. AppleScript de **Kaset** (`get player info`), porque Kaset a veces retira su sesión de MediaRemote al pausar.
3. `nowplaying-cli`, si está instalado en `/opt/local/bin`, `/usr/local/bin` u `/opt/homebrew/bin`.
4. AppleScript de Spotify, Música e iTunes.
5. Pestaña activa de Safari/Brave/Chrome/Edge.

El campo `mediaControl` de `/health` indica qué binario se está usando. La carátula de media-control llega como TIFF y se convierte a JPEG con `sips` solo cuando cambia la pista; la de Kaset se descarga una vez por pista.

Para el fallback de navegadores hay que activar **Permitir JavaScript desde eventos de Apple**:

- Safari: menú **Desarrollo** → **Permitir JavaScript desde eventos de Apple**.
- Chrome/Brave/Edge: menú **Ver** → **Desarrollador** → **Permitir JavaScript desde eventos de Apple**.

Sin esa opción los navegadores no exponen `navigator.mediaSession` por AppleScript.

## 3. Permisos de macOS

### Full Disk Access para notificaciones

La base de datos que se lee es:

```
~/Library/Group Containers/group.com.apple.usernoted/db2/db
```

1. Abre **Ajustes del Sistema** → **Privacidad y Seguridad** → **Acceso total al disco**.
2. Pulsa **+**.
3. Pulsa `Cmd+Shift+G` y escribe `/Users/rimeri/deskdeck-bridge/deskdeck`.
4. Añade el binario y reinicia el LaunchAgent (o el servidor).
5. Si vuelves a compilar el binario, macOS puede pedir el permiso otra vez: elimínalo de la lista y vuelve a añadir la ruta.

Comprobación manual:

```bash
sqlite3 -readonly "$HOME/Library/Group Containers/group.com.apple.usernoted/db2/db" \
  "select count(*) from record;"
```

Si eso funciona en Terminal pero DeskDeck muestra el aviso de Full Disk Access, el permiso debe darse al binario `deskdeck`, no solo a Terminal.

> Al arrancar `./deskdeck` desde Terminal, macOS puede aplicar el permiso de Terminal en lugar del binario. Con LaunchAgent el proceso responsable es `deskdeck`, así que si las notificaciones dejan de verse al instalar el agente, concede Full Disk Access explícitamente a `/Users/rimeri/deskdeck-bridge/deskdeck`.

El backend invoca `/usr/bin/sqlite3` en modo `-readonly`; el binario de Rust no necesita permisos especiales de SQLite.

### Automatización

La primera vez que DeskDeck controle Spotify, Música o `System Events`, macOS pedirá permiso de **Automatización**. Acéptalo.

Si lo rechazaste:

**Ajustes del Sistema** → **Privacidad y Seguridad** → **Automatización** → activa los permisos para `deskdeck` (o para Terminal, si lo lanzaste desde ahí).

## 4. Tablet Android por USB

En la tablet:

1. Activa **Opciones de desarrollador**.
2. Activa **Depuración USB**.
3. Conecta el cable y acepta la huella RSA.

En la Mac:

```bash
adb devices
# Debe aparecer el dispositivo como "device", no "unauthorized".

adb reverse tcp:8765 tcp:8765
adb reverse --list
```

Abre en el navegador de la tablet:

```
http://localhost:8765
```

> **Privacy Browser desactiva JavaScript por defecto.** Si la tablet usa Privacy Browser, pulsa el botón **Javascript** de la barra superior (o actívalo en Ajustes → General → JavaScript). Sin JavaScript la página solo muestra el aviso “DeskDeck necesita JavaScript”. Si prefieres no tocar ese ajuste en cada pestaña, usa Chrome, Brave, Firefox u otro navegador con JavaScript activado.

Para que el navegador no se duerma, pulsa **WakeLock** y **Pantalla completa** una vez. En tablets antiguas el WakeLock puede requerir interacción del usuario.

### Página de recursos del sistema

Desliza el dedo de derecha a izquierda sobre el panel (o pulsa el segundo punto de la barra inferior) para abrir la página **Recursos del sistema**.

Muestra, al estilo de `btop`:

- CPU total y por núcleo, con carga media de 1/5/15 minutos.
- Memoria usada, comprimida, swap y espacio libre.
- Tráfico de red de bajada y subida en tiempo real, con una gráfica de los últimos segundos.
- Ocupación del disco raíz.
- Los procesos que más CPU consumen, con su RAM residente.

Solo se muestrea mientras esa página está visible: la tablet envía `{ "type": "sys" }` cada segundo y el backend responde con `{ "type": "sys", "data": { ... } }`. Al volver al panel principal se detiene el sondeo y se reanuda Now Playing. Si todos los clientes están en la página de sistema, el backend pausa por completo las consultas de reproductor y notificaciones.

Las métricas se leen con APIs nativas de macOS (Mach, `sysctl`, `libproc` y `statfs`); no se lanza ningún proceso externo ni se añade un bucle de fondo. La primera muestra de CPU aparece a los ~2 s, porque necesita dos lecturas para calcular el porcentaje.

> El backend Node heredado (`server.js`) no implementa `sys`. Con él, la página muestra el aviso **“Sin datos del backend”**. Usa el binario Rust o recompílalo con `./build-rust.sh`.

## 5. Arranque manual

```bash
cd ~/deskdeck-bridge
./start-usb.sh
```

El script:

- busca `adb` y el dispositivo,
- ejecuta `adb reverse tcp:8765 tcp:8765`,
- comprueba `http://127.0.0.1:8765/health`,
- arranca el binario Rust `./deskdeck` si no está corriendo (si no existe, cae al `server.js` heredado),
- abre `http://localhost:8765` en la tablet.

Sin abrir el navegador de la tablet:

```bash
./start-usb.sh --no-open
```

Backend en primer plano para depurar:

```bash
cd ~/deskdeck-bridge
./deskdeck
```

## 6. LaunchAgent

```bash
cp ~/deskdeck-bridge/com.deskdeck.bridge.plist ~/Library/LaunchAgents/
plutil -lint ~/Library/LaunchAgents/com.deskdeck.bridge.plist

launchctl bootout gui/$(id -u)/com.deskdeck.bridge 2>/dev/null || true
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.deskdeck.bridge.plist
launchctl enable gui/$(id -u)/com.deskdeck.bridge
launchctl kickstart -k gui/$(id -u)/com.deskdeck.bridge
```

Comprobar:

```bash
launchctl print gui/$(id -u)/com.deskdeck.bridge | head -40
tail -f ~/Library/Logs/DeskDeck.log
tail -f ~/Library/Logs/DeskDeck.error.log
```

Detener:

```bash
launchctl bootout gui/$(id -u)/com.deskdeck.bridge
```

El plist ejecuta `~/deskdeck-bridge/deskdeck` si existe; si no, usa Node con `server.js`. Incluye `Nice: 10`, `LowPriorityIO: true`, `ProcessType: Background` y `KeepAlive`.

## 7. Verificación

```bash
curl -s http://127.0.0.1:8765/health
```

Ejemplo:

```json
{"ok":true,"clients":0,"sysClients":0,"mediaControl":"/Users/rimeri/deskdeck-bridge/tools/media-control/bin/media-control","nowplayingCli":"/usr/local/bin/nowplaying-cli","notificationsError":null,"uptime":12}
```

Con la tablet conectada, `clients` debe ser `1`. `sysClients` cuenta cuántos de esos clientes están en la página de recursos.

## 8. Comportamiento y rendimiento

Medido en esta Mac (Intel x86_64, macOS 15.8.3) con el binario release:

| Estado | RSS | CPU |
|---|---|---|
| Sin tablet conectada | ~0,9–1,3 MB | 0,0 % |
| Tablet conectada, bucle activo | ~1,3–1,4 MB | 0,0–0,1 % |
| Tablet en la página Sistema | ~2,0–3,0 MB | 0,0–0,2 % |
| Binario en disco | 635 KB | — |

- **Sin tablet conectada:** no hay bucle de sincronización, no se lanzan `osascript`, `sqlite3`, `media-control` ni `nowplaying-cli`. El proceso solo espera en el listener TCP.
- **Con tablet conectada:** un único bucle cada 2 s. El reproductor se envía solo si cambia, con resync de `elapsedTime` cada 10 s. Las notificaciones se consultan cada ~4 s y se hace una lectura completa cada 60 s.
- **Frontend:** interpola la barra de progreso localmente; no pide datos cada segundo.
- **Carátula:** Base64 se envía solo cuando cambia; si no hay carátula se usa un color estable derivado de título/artista/álbum.
- **SQLite:** el backend lanza `/usr/bin/sqlite3 -readonly` solo mientras hay cliente; el proceso termina en cada consulta.
- **bplist:** se parsea en Rust, sin `plutil` ni procesos por notificación.
- **Página Sistema:** muestreo nativo bajo demanda (~1 Hz) solo mientras la página está visible. No lanza procesos. Mientras todos los clientes están ahí, el bucle de Now Playing y notificaciones queda en pausa; al volver al panel se fuerza una actualización inmediata.
- **Memoria del muestreo:** el RSS sube durante los primeros samples y se estabiliza alrededor de 3 MB; en pruebas de 60 s a 1 Hz no crece de forma sostenida. Al salir de la página se detiene todo el sondeo, aunque el asignador puede retener ese pico hasta reiniciar el proceso.
- **Primera muestra de CPU:** el porcentaje por núcleo y por proceso necesita dos lecturas; la primera respuesta devuelve ceros y la siguiente ya trae valores reales.
- **Sin screen streaming, sin Electron, sin frameworks, sin Node en tiempo de ejecución.**

## 9. Backend Node heredado

`server.js` sigue incluido por si quieres comparar o volver atrás. Requiere `npm install ws` y Node 18+. `start-usb.sh` lo usa solo si falta el binario `deskdeck`. El LaunchAgent también tiene ese fallback.

## 10. Solución de problemas

### El puerto 8765 está ocupado

```bash
lsof -nP -iTCP:8765 -sTCP:LISTEN
```

Detén el proceso duplicado (por ejemplo un `node server.js` viejo) o descarga el LaunchAgent antes de arrancar `start-usb.sh`.

### `adb devices` muestra `unauthorized`

Desbloquea la tablet y acepta el diálogo de depuración USB. Si no aparece:

```bash
adb kill-server
adb start-server
adb devices
```

### No aparecen notificaciones

- Comprueba el aviso en el panel: indica falta de Full Disk Access.
- Verifica la ruta de la base de datos:

```bash
ls -l "$HOME/Library/Group Containers/group.com.apple.usernoted/db2/db"
```

- Concede Full Disk Access a `/Users/rimeri/deskdeck-bridge/deskdeck` y reinicia el servicio.
- Si recompilaste el binario, vuelve a conceder el permiso.

### El reproductor muestra «Sin reproducción»

- Comprueba la fuente detectada:

```bash
curl -s http://127.0.0.1:8765/health
tools/media-control/bin/media-control get --no-artwork
```

- Si `mediaControl` es `null`, la copia de `tools/media-control` no está junto al binario o no tiene permisos de ejecución.
- Si `media-control` devuelve `null` pero la app está sonando (caso típico de Kaset), el backend prueba su AppleScript. Acepta el permiso de **Automatización** para controlar Kaset cuando macOS lo pida.
- `nowplaying-cli` no se usa si `media-control` está disponible; en macOS 15.4+ suele devolver `null` aunque haya música.

### No hay carátula

- `media-control` entrega la imagen como TIFF; se convierte a JPEG con `sips`. Si `sips` falla, el panel usa el color/hash estable.
- La carátula de Kaset se descarga desde su URL una vez por pista; sin conexión a Internet se usará el degradado.

### Los botones no controlan el reproductor

- Acepta el permiso de Automatización.
- Con Kaset como fuente se usan sus comandos AppleScript (`playpause`, `next track`, `previous track`).
- Para el resto se intenta `media-control`, `nowplaying-cli`, AppleScript y, por último, teclas multimedia (puede requerir permiso de Accesibilidad).

### La tablet no carga la página

```bash
adb reverse --list
adb reverse tcp:8765 tcp:8765
curl -s http://127.0.0.1:8765/health
```

`adb reverse` se pierde al desconectar el cable o reiniciar `adb`; vuelve a ejecutar `start-usb.sh`.
