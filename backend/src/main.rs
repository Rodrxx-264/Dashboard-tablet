mod notifications;
mod nowplaying;
mod system;
mod util;

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, Notify};
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

use notifications::NotifState;
use nowplaying::{NowPlaying, Player};
use util::now_ms;

const HOST: &str = "127.0.0.1";
const PORT: u16 = 8765;
const TICK_MS: u64 = 2000;
const NOTIF_FULL_EVERY_MS: u64 = 60_000;
const PLAYER_RESYNC_MS: u64 = 10_000;
const WS_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
const NP_CANDIDATES: [&str; 3] = [
    "/opt/local/bin/nowplaying-cli",
    "/usr/local/bin/nowplaying-cli",
    "/opt/homebrew/bin/nowplaying-cli",
];
const MC_CANDIDATES: [&str; 6] = [
    "/usr/local/opt/media-control/bin/media-control",
    "/opt/homebrew/opt/media-control/bin/media-control",
    "/opt/local/bin/media-control",
    "/usr/local/bin/media-control",
    "/opt/homebrew/bin/media-control",
    "/opt/local/opt/media-control/bin/media-control",
];

enum Out {
    Text(String),
    Pong(Vec<u8>),
}

struct Cache {
    player: Value,
    notifications: Value,
}

struct App {
    index_html: Vec<u8>,
    index_ok: bool,
    np_cli: Option<String>,
    mc_cli: Option<String>,
    clients: AtomicUsize,
    sys_clients: AtomicUsize,
    loop_running: AtomicBool,
    force: AtomicBool,
    notify: Notify,
    cache: Mutex<Cache>,
    sys: Mutex<system::SysMonitor>,
    senders: Mutex<Vec<(u64, mpsc::UnboundedSender<Out>)>>,
    next_id: AtomicUsize,
    start: Instant,
}

impl App {
    fn snapshot_json(&self) -> String {
        let cache = self.cache.lock().unwrap();
        json!({
            "type": "snapshot",
            "player": cache.player,
            "notifications": cache.notifications,
            "serverTime": now_ms()
        })
        .to_string()
    }

    fn send_all(&self, text: &str) {
        let mut senders = self.senders.lock().unwrap();
        senders.retain(|(_, sender)| sender.send(Out::Text(text.to_string())).is_ok());
    }

    fn add_client(&self, sender: mpsc::UnboundedSender<Out>) -> u64 {
        let id = self.next_id.fetch_add(1, SeqCst) as u64;
        self.senders.lock().unwrap().push((id, sender));
        id
    }

    fn remove_client(&self, id: u64) {
        self.senders.lock().unwrap().retain(|(client_id, _)| *client_id != id);
    }

    fn current_source(&self) -> String {
        let cache = self.cache.lock().unwrap();
        cache
            .player
            .get("source")
            .and_then(|value| value.as_str())
            .unwrap_or("")
            .to_string()
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let (index_html, index_ok) = load_index();
    let np_cli = detect_np_cli();
    let mc_cli = detect_media_control();

    let app = Arc::new(App {
        index_html,
        index_ok,
        np_cli: np_cli.clone(),
        mc_cli: mc_cli.clone(),
        clients: AtomicUsize::new(0),
        sys_clients: AtomicUsize::new(0),
        loop_running: AtomicBool::new(false),
        force: AtomicBool::new(false),
        notify: Notify::new(),
        cache: Mutex::new(Cache {
            player: Player::empty().to_json(true),
            notifications: json!({ "items": [], "error": null, "updatedAt": 0 }),
        }),
        sys: Mutex::new(system::SysMonitor::new()),
        senders: Mutex::new(Vec::new()),
        next_id: AtomicUsize::new(1),
        start: Instant::now(),
    });

    let listener = match TcpListener::bind((HOST, PORT)).await {
        Ok(listener) => listener,
        Err(error) => {
            if error.kind() == std::io::ErrorKind::AddrInUse {
                eprintln!(
                    "[deskdeck] El puerto {} ya está en uso. Detén el otro proceso.",
                    PORT
                );
            } else {
                eprintln!("[deskdeck] Error del servidor: {}", error);
            }
            std::process::exit(1);
        }
    };

    println!("[deskdeck] http://{}:{}", HOST, PORT);
    println!(
        "[deskdeck] media-control: {}",
        mc_cli
            .clone()
            .unwrap_or_else(|| "no encontrado".to_string())
    );
    println!(
        "[deskdeck] nowplaying-cli: {}",
        np_cli
            .clone()
            .unwrap_or_else(|| "no encontrado (fallback osascript)".to_string())
    );
    println!("[deskdeck] esperando tablet por adb reverse...");

    loop {
        match listener.accept().await {
            Ok((stream, _peer)) => {
                let app = app.clone();
                tokio::spawn(async move {
                    handle_connection(app, stream).await;
                });
            }
            Err(error) => {
                eprintln!("[deskdeck] Error aceptando conexión: {}", error);
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn load_index() -> (Vec<u8>, bool) {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("index.html"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("index.html"));
    }

    for path in candidates {
        match std::fs::read(&path) {
            Ok(bytes) => return (bytes, true),
            Err(_) => continue,
        }
    }

    eprintln!("[deskdeck] No se pudo leer index.html junto al ejecutable.");
    (
        b"index.html no encontrado junto al ejecutable de DeskDeck".to_vec(),
        false,
    )
}

fn detect_np_cli() -> Option<String> {
    for candidate in NP_CANDIDATES {
        if std::path::Path::new(candidate).exists() {
            return Some(candidate.to_string());
        }
    }
    None
}

fn detect_media_control() -> Option<String> {
    let mut candidates: Vec<std::path::PathBuf> = Vec::new();

    // Copia local incluida con DeskDeck: funciona sin depender de Homebrew.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tools/media-control/bin/media-control"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("tools/media-control/bin/media-control"));
    }
    for candidate in MC_CANDIDATES {
        candidates.push(std::path::PathBuf::from(candidate));
    }

    for path in candidates {
        if path.is_file() {
            return Some(path.to_string_lossy().into_owned());
        }
    }
    None
}

/* ------------------------------------------------------------------ */
/* HTTP + WebSocket                                                     */
/* ------------------------------------------------------------------ */

async fn read_head(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];

    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            return Ok(buffer);
        }
        if buffer.len() > 16_384 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request too large",
            ));
        }
    }
}

fn accept_key(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(WS_GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

async fn respond(
    stream: &mut TcpStream,
    code: u16,
    content_type: &str,
    body: &[u8],
    head_only: bool,
) {
    let status = match code {
        200 => "200 OK",
        500 => "500 Internal Server Error",
        404 => "404 Not Found",
        _ => "200 OK",
    };
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        status,
        content_type,
        body.len()
    );

    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if !head_only && stream.write_all(body).await.is_err() {
        return;
    }
    let _ = stream.shutdown().await;
}

async fn handle_connection(app: Arc<App>, mut stream: TcpStream) {
    let raw = match read_head(&mut stream).await {
        Ok(raw) => raw,
        Err(_) => return,
    };

    let text = String::from_utf8_lossy(&raw);
    let mut lines = text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts.next().unwrap_or("");
    let target = request_parts.next().unwrap_or("/");
    let path = target.split('?').next().unwrap_or("/");

    let mut headers: HashMap<String, String> = HashMap::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some(idx) = line.find(':') {
            headers.insert(
                line[..idx].trim().to_ascii_lowercase(),
                line[idx + 1..].trim().to_string(),
            );
        }
    }

    let wants_websocket = method == "GET"
        && headers
            .get("upgrade")
            .map(|value| value.eq_ignore_ascii_case("websocket"))
            .unwrap_or(false);

    if wants_websocket {
        if let Some(key) = headers.get("sec-websocket-key") {
            let response = format!(
                "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
                accept_key(key)
            );
            if stream.write_all(response.as_bytes()).await.is_err() {
                return;
            }
            let websocket =
                WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
            handle_websocket(app, websocket).await;
            return;
        }
    }

    let head_only = method == "HEAD";
    if method == "GET" || head_only {
        if path == "/" || path == "/index.html" {
            if !app.index_ok {
                respond(
                    &mut stream,
                    500,
                    "text/plain; charset=utf-8",
                    b"index.html no encontrado junto al ejecutable de DeskDeck",
                    head_only,
                )
                .await;
                return;
            }
            respond(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                &app.index_html,
                head_only,
            )
            .await;
            return;
        }

        if path == "/health" {
            let body = {
                let cache = app.cache.lock().unwrap();
                let notif_error = cache
                    .notifications
                    .get("error")
                    .cloned()
                    .unwrap_or(Value::Null);
                json!({
                    "ok": true,
                    "clients": app.clients.load(SeqCst),
                    "sysClients": app.sys_clients.load(SeqCst),
                    "mediaControl": app.mc_cli,
                    "nowplayingCli": app.np_cli,
                    "notificationsError": notif_error,
                    "uptime": app.start.elapsed().as_secs()
                })
                .to_string()
            };
            respond(
                &mut stream,
                200,
                "application/json; charset=utf-8",
                body.as_bytes(),
                head_only,
            )
            .await;
            return;
        }
    }

    respond(
        &mut stream,
        404,
        "text/plain; charset=utf-8",
        b"Not found",
        head_only,
    )
    .await;
}

async fn handle_websocket(app: Arc<App>, websocket: WebSocketStream<TcpStream>) {
    let (mut sink, mut source) = websocket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Out>();

    app.clients.fetch_add(1, SeqCst);
    let client_id = app.add_client(tx.clone());

    let _ = tx.send(Out::Text(app.snapshot_json()));
    ensure_loop(&app);
    request_sync(&app, true);

    let writer = tokio::spawn(async move {
        let mut ping = tokio::time::interval(Duration::from_secs(30));
        ping.tick().await;

        loop {
            tokio::select! {
                message = rx.recv() => {
                    match message {
                        Some(Out::Text(text)) => {
                            if sink.send(Message::Text(text)).await.is_err() {
                                break;
                            }
                        }
                        Some(Out::Pong(payload)) => {
                            if sink.send(Message::Pong(payload)).await.is_err() {
                                break;
                            }
                        }
                        None => break,
                    }
                }
                _ = ping.tick() => {
                    if sink.send(Message::Ping(Vec::new())).await.is_err() {
                        break;
                    }
                }
            }
        }

        let _ = sink.close().await;
    });

    let mut on_sys = false;

    while let Some(message) = source.next().await {
        match message {
            Ok(Message::Text(text)) => handle_text(&app, &tx, &text, &mut on_sys).await,
            Ok(Message::Binary(_)) => {}
            Ok(Message::Ping(payload)) => {
                let _ = tx.send(Out::Pong(payload.to_vec()));
            }
            Ok(Message::Close(_)) => break,
            Ok(_) => {}
            Err(_) => break,
        }
    }

    if on_sys {
        app.sys_clients.fetch_sub(1, SeqCst);
    }
    app.remove_client(client_id);
    app.clients.fetch_sub(1, SeqCst);
    writer.abort();
}

async fn handle_text(
    app: &Arc<App>,
    sender: &mpsc::UnboundedSender<Out>,
    text: &str,
    on_sys: &mut bool,
) {
    let message: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return,
    };

    let kind = match message.get("type").and_then(|value| value.as_str()) {
        Some(kind) => kind,
        None => return,
    };

    match kind {
        "hello" => {
            let _ = sender.send(Out::Text(app.snapshot_json()));
            request_sync(app, true);
        }
        "ping" => {
            let timestamp = message.get("t").cloned().unwrap_or_else(|| json!(now_ms()));
            let _ = sender.send(Out::Text(
                json!({ "type": "pong", "t": timestamp }).to_string(),
            ));
        }
        "refresh" => request_sync(app, true),
        "page" => {
            let page = message
                .get("page")
                .and_then(|value| value.as_str())
                .unwrap_or("home");

            if page == "sys" {
                if !*on_sys {
                    *on_sys = true;
                    app.sys_clients.fetch_add(1, SeqCst);
                }
            } else if *on_sys {
                *on_sys = false;
                app.sys_clients.fetch_sub(1, SeqCst);
            }

            // Al volver al panel principal hay que refrescar de inmediato.
            if page != "sys" {
                request_sync(app, true);
            }
        }
        "sys" => {
            let app = app.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                let data = tokio::task::spawn_blocking(move || {
                    let mut monitor = app.sys.lock().unwrap();
                    monitor.sample()
                })
                .await;

                if let Ok(data) = data {
                    let _ = sender.send(Out::Text(
                        json!({ "type": "sys", "data": data }).to_string(),
                    ));
                }
            });
        }
        "command" => {
            if let Some(command) = message.get("command").and_then(|value| value.as_str()) {
                if is_allowed_command(command) {
                    let app = app.clone();
                    let command = command.to_string();
                    tokio::spawn(async move {
                        handle_command(app, command).await;
                    });
                }
            }
        }
        _ => {}
    }
}

/* ------------------------------------------------------------------ */
/* Commands                                                            */
/* ------------------------------------------------------------------ */

fn is_allowed_command(command: &str) -> bool {
    matches!(
        command,
        "playpause" | "next" | "previous" | "volume_up" | "volume_down" | "mute"
    )
}

async fn handle_command(app: Arc<App>, command: String) {
    let ok = match command.as_str() {
        "volume_up" => nowplaying::system_volume(6).await,
        "volume_down" => nowplaying::system_volume(-6).await,
        "mute" => nowplaying::system_mute().await,
        _ => {
            let mut ok = false;
            let source = app.current_source();

            // Cuando Kaset ha retirado su sesión de MediaRemote, sus
            // comandos por AppleScript son los únicos que responden.
            if source == "kaset" {
                ok = nowplaying::kaset_command(&command).await;
            }

            if !ok {
                if let Some(cli) = app.mc_cli.clone() {
                    ok = nowplaying::mc_command(&cli, &command).await;
                }
            }

            if !ok {
                if let Some(cli) = app.np_cli.clone() {
                    ok = nowplaying::np_command(&cli, &command).await;
                }
            }

            if !ok {
                if !source.starts_with("browser:") {
                    ok = nowplaying::apple_media_command(&command, &source).await;
                }
                if !ok {
                    ok = nowplaying::media_key(&command).await;
                }
            }

            ok
        }
    };

    app.send_all(
        &json!({
            "type": "toast",
            "message": if ok { "Comando enviado" } else { "No se pudo ejecutar el comando" },
            "ok": ok,
            "serverTime": now_ms()
        })
        .to_string(),
    );

    tokio::time::sleep(Duration::from_millis(500)).await;
    request_sync(&app, true);
}

/* ------------------------------------------------------------------ */
/* Synchronization loop (only while a client is connected)             */
/* ------------------------------------------------------------------ */

fn ensure_loop(app: &Arc<App>) {
    if app.loop_running.swap(true, SeqCst) {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        run_loop(app).await;
    });
}

fn request_sync(app: &Arc<App>, force: bool) {
    if force {
        app.force.store(true, SeqCst);
    }
    if app.clients.load(SeqCst) == 0 {
        return;
    }
    ensure_loop(app);
    app.notify.notify_one();
}

async fn run_loop(app: Arc<App>) {
    let mut provider = NowPlaying::new(app.np_cli.clone(), app.mc_cli.clone());
    let mut notif_state = NotifState::new();
    let mut last_signature = String::new();
    let mut last_sent_at: u64 = 0;
    let mut last_art_id = String::new();
    let mut cached_artwork: Option<String> = None;
    let mut tick: u64 = 0;

    loop {
        if app.clients.load(SeqCst) == 0 {
            app.loop_running.store(false, SeqCst);
            if app.clients.load(SeqCst) == 0 {
                break;
            }
            if !app.loop_running.swap(true, SeqCst) {
                continue;
            }
            break;
        }

        let force = app.force.swap(false, SeqCst);

        // Mientras todos los clientes están en la página de sistema, no hace
        // falta consultar Now Playing ni notificaciones: nadie los está
        // viendo. Se descarta cualquier refresco pendiente; al volver a la
        // página principal se pedirá uno nuevo.
        let clients = app.clients.load(SeqCst);
        let sys_clients = app.sys_clients.load(SeqCst);
        if clients > 0 && sys_clients >= clients {
            let _ = force;
            tokio::select! {
                _ = app.notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(TICK_MS)) => {}
            }
            continue;
        }

        tick += 1;

        let mut player = provider.get().await;
        let now = now_ms();

        let artwork_changed = player.artwork_id != last_art_id;
        if artwork_changed {
            cached_artwork = player.artwork.clone();
            last_art_id = player.artwork_id.clone();
        } else {
            player.artwork = cached_artwork.clone();
        }

        let signature = player.signature();
        {
            let mut cache = app.cache.lock().unwrap();
            cache.player = player.to_json(true);
        }

        if force || signature != last_signature || now.saturating_sub(last_sent_at) >= PLAYER_RESYNC_MS
        {
            let include_artwork = force || artwork_changed;
            app.send_all(
                &json!({
                    "type": "player",
                    "player": player.to_json(include_artwork),
                    "serverTime": now
                })
                .to_string(),
            );
            last_signature = signature;
            last_sent_at = now;
        }

        if force || tick % 2 == 0 || now.saturating_sub(notif_state.last_at) >= NOTIF_FULL_EVERY_MS
        {
            let full = force
                || now.saturating_sub(notif_state.last_full_at) >= NOTIF_FULL_EVERY_MS;
            let changed = notif_state.refresh(full).await;

            let notifications = notif_state.public_json();
            {
                let mut cache = app.cache.lock().unwrap();
                cache.notifications = notifications.clone();
            }
            if changed || force {
                app.send_all(
                    &json!({
                        "type": "notifications",
                        "notifications": notifications,
                        "serverTime": now_ms()
                    })
                    .to_string(),
                );
            }
        }

        tokio::select! {
            _ = app.notify.notified() => {}
            _ = tokio::time::sleep(Duration::from_millis(TICK_MS)) => {}
        }
    }
}
