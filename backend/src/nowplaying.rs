use std::collections::HashMap;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use serde_json::{json, Map, Value};

use crate::util::{clean, color_for, hash_string, now_ms, num, run};

#[derive(Clone)]
pub struct Player {
    pub state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    pub elapsed_time: f64,
    pub artwork: Option<String>,
    pub artwork_id: String,
    pub color: String,
    pub source: String,
}

impl Player {
    pub fn empty() -> Self {
        Player {
            state: "stopped".to_string(),
            title: "Sin reproducción".to_string(),
            artist: "Abre Spotify, Música o tu reproductor".to_string(),
            album: String::new(),
            duration: 0.0,
            elapsed_time: 0.0,
            artwork: None,
            artwork_id: "idle".to_string(),
            color: "hsl(210, 8%, 26%)".to_string(),
            source: "none".to_string(),
        }
    }

    pub fn signature(&self) -> String {
        format!(
            "{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}\u{1f}{}",
            self.state,
            self.title,
            self.artist,
            self.album,
            self.duration,
            self.artwork_id,
            self.source
        )
    }

    pub fn to_json(&self, include_artwork: bool) -> Value {
        let mut map = Map::new();
        map.insert("state".to_string(), json!(&self.state));
        map.insert("title".to_string(), json!(&self.title));
        map.insert("artist".to_string(), json!(&self.artist));
        map.insert("album".to_string(), json!(&self.album));
        map.insert("duration".to_string(), json!(self.duration));
        map.insert("elapsedTime".to_string(), json!(self.elapsed_time));
        map.insert("artworkId".to_string(), json!(&self.artwork_id));
        map.insert("color".to_string(), json!(&self.color));
        map.insert("source".to_string(), json!(&self.source));
        if include_artwork {
            let artwork = match &self.artwork {
                Some(data) => json!(data),
                None => Value::Null,
            };
            map.insert("artwork".to_string(), artwork);
        }
        Value::Object(map)
    }
}

#[derive(Clone)]
struct Art {
    artwork: Option<String>,
    id: String,
    color: String,
}

struct ArtCache {
    key: String,
    art: Art,
    last_try: u64,
}

fn empty_art() -> Art {
    Art {
        artwork: None,
        id: String::new(),
        color: String::new(),
    }
}

pub struct NowPlaying {
    cli: Option<String>,
    mc: Option<String>,
    cache: ArtCache,
    last_deep: u64,
}

impl NowPlaying {
    pub fn new(cli: Option<String>, mc: Option<String>) -> Self {
        NowPlaying {
            cli,
            mc,
            cache: ArtCache {
                key: String::new(),
                art: empty_art(),
                last_try: 0,
            },
            last_deep: 0,
        }
    }

    pub async fn get(&mut self) -> Player {
        // media-control lee MediaRemote de forma fiable en macOS 15.4+.
        // Kaset a veces retira su sesión de MediaRemote (sobre todo al
        // pausar), así que su interfaz AppleScript cubre esos huecos.
        // AppleScript/navegadores quedan como último recurso y se prueban
        // como mucho cada 10 s: sin nada reproduciendo son caros.
        let mut player = self.get_media_control().await;
        if player.is_none() {
            player = self.get_kaset().await;
        }
        if player.is_none() {
            player = self.get_cli().await;
        }
        if player.is_none() {
            let now = now_ms();
            if now.saturating_sub(self.last_deep) >= 10_000 {
                self.last_deep = now;
                player = self.get_native().await;
                if player.is_none() {
                    player = self.get_browser().await;
                }
            }
        }

        match player {
            Some(player) => normalize(player),
            None => Player::empty(),
        }
    }

    async fn get_media_control(&mut self) -> Option<Player> {
        let mc = self.mc.clone()?;
        let result = run(&mc, &["get", "--no-artwork"], 3000).await;
        if !result.ok {
            return None;
        }

        let data: Value = serde_json::from_str(result.stdout.trim()).ok()?;
        let title = clean(
            data.get("title").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );
        let artist = clean(
            data.get("artist").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );
        let album = clean(
            data.get("album").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );

        if title.is_empty() && artist.is_empty() {
            return None;
        }

        let key = format!("{}\u{1}{}\u{1}{}", title, artist, album);
        let art = self.artwork_for_media_control(&mc, &key).await;
        let rate = data
            .get("playbackRate")
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);
        let playing = data
            .get("playing")
            .and_then(|value| value.as_bool())
            .unwrap_or(rate > 0.0);
        let duration = data
            .get("duration")
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0);

        // MediaRemote entrega la posición en el instante `timestamp`, no en
        // el instante de la consulta. Extrapolamos para que la barra de
        // progreso no retroceda cada 10 s.
        let mut elapsed_time = data
            .get("elapsedTime")
            .and_then(|value| value.as_f64())
            .unwrap_or(0.0)
            .max(0.0);
        if playing && rate > 0.0 {
            if let Some(stamp) = data
                .get("timestamp")
                .and_then(|value| value.as_str())
                .and_then(parse_iso8601_ms)
            {
                let now = now_ms();
                if now > stamp {
                    elapsed_time += (now - stamp) as f64 / 1000.0 * rate;
                }
            }
        }
        if duration > 0.0 && elapsed_time > duration {
            elapsed_time = duration;
        }

        Some(Player {
            state: if playing { "playing" } else { "paused" }.to_string(),
            title: if title.is_empty() {
                "Sin título".to_string()
            } else {
                title
            },
            artist: if artist.is_empty() {
                "Artista desconocido".to_string()
            } else {
                artist
            },
            album,
            duration,
            elapsed_time,
            artwork: art.artwork,
            artwork_id: art.id,
            color: art.color,
            source: "media-control".to_string(),
        })
    }

    async fn artwork_for_media_control(&mut self, mc: &str, key: &str) -> Art {
        let now = now_ms();
        if self.cache.key == key
            && (self.cache.art.artwork.is_some()
                || now.saturating_sub(self.cache.last_try) < 15_000)
        {
            return self.cache.art.clone();
        }

        self.cache.key = key.to_string();
        self.cache.last_try = now;
        self.cache.art = Art {
            artwork: None,
            id: hash_string(key),
            color: color_for(&hash_string(key)),
        };

        // Solo pedimos la carátula cuando cambia la pista: el JSON completo
        // pesa ~1,8 MB porque MediaRemote entrega la imagen como TIFF.
        let result = run(mc, &["get"], 5000).await;
        if !result.ok {
            return self.cache.art.clone();
        }
        let data: Value = match serde_json::from_str(result.stdout.trim()) {
            Ok(value) => value,
            Err(_) => return self.cache.art.clone(),
        };

        let encoded = match data.get("artworkData").and_then(|value| value.as_str()) {
            Some(value) => value.trim(),
            None => return self.cache.art.clone(),
        };
        if encoded.len() <= 64 || encoded.len() > 8 * 1024 * 1024 {
            return self.cache.art.clone();
        }

        let bytes = match BASE64.decode(encoded) {
            Ok(bytes) => bytes,
            Err(_) => return self.cache.art.clone(),
        };

        self.store_art(key, bytes).await
    }

    async fn store_art(&mut self, key: &str, bytes: Vec<u8>) -> Art {
        let (bytes, mime) = match image_mime(&bytes) {
            Some(mime) => (bytes, mime),
            None if is_tiff(&bytes) => match tiff_to_jpeg(&bytes).await {
                Some(jpeg) => (jpeg, "image/jpeg"),
                None => return self.cache.art.clone(),
            },
            None => return self.cache.art.clone(),
        };

        let encoded = BASE64.encode(&bytes);
        let head: String = encoded.chars().take(512).collect();
        let id = format!(
            "m{}",
            hash_string(&format!("{}:{}:{}", key, head, encoded.len()))
        );
        let artwork = format!("data:{};base64,{}", mime, encoded);

        self.cache.art = Art {
            artwork: Some(artwork),
            id: id.clone(),
            color: color_for(&id),
        };
        self.cache.art.clone()
    }

    async fn get_kaset(&mut self) -> Option<Player> {
        // pgrep evita que `tell application "Kaset"` lance la app si está
        // cerrada.
        let found = run("/usr/bin/pgrep", &["-x", "Kaset"], 1000).await;
        if !found.ok {
            return None;
        }

        let result = run(
            "/usr/bin/osascript",
            &["-e", "tell application \"Kaset\" to get player info"],
            3000,
        )
        .await;
        if !result.ok {
            return None;
        }

        let data: Value = serde_json::from_str(result.stdout.trim()).ok()?;
        let track = data.get("currentTrack")?;
        if track.is_null() {
            return None;
        }

        let title = clean(
            track.get("name").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );
        let artist = clean(
            track.get("artist").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );
        let album = clean(
            track.get("album").and_then(|value| value.as_str()).unwrap_or(""),
            180,
        );
        if title.is_empty() && artist.is_empty() {
            return None;
        }

        let key = format!("{}\u{1}{}\u{1}{}", title, artist, album);
        let url = track
            .get("artworkURL")
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let art = self.artwork_for_kaset(&key, url).await;

        let paused = data
            .get("isPaused")
            .and_then(|value| value.as_bool())
            .unwrap_or(false);
        let playing = data
            .get("isPlaying")
            .and_then(|value| value.as_bool())
            .unwrap_or(!paused);

        Some(Player {
            state: if playing && !paused {
                "playing".to_string()
            } else {
                "paused".to_string()
            },
            title: if title.is_empty() {
                "Sin título".to_string()
            } else {
                title
            },
            artist: if artist.is_empty() {
                "Artista desconocido".to_string()
            } else {
                artist
            },
            album,
            duration: data
                .get("duration")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0),
            elapsed_time: data
                .get("position")
                .and_then(|value| value.as_f64())
                .unwrap_or(0.0)
                .max(0.0),
            artwork: art.artwork,
            artwork_id: art.id,
            color: art.color,
            source: "kaset".to_string(),
        })
    }

    async fn artwork_for_kaset(&mut self, key: &str, url: &str) -> Art {
        let now = now_ms();
        if self.cache.key == key
            && (self.cache.art.artwork.is_some()
                || now.saturating_sub(self.cache.last_try) < 15_000)
        {
            return self.cache.art.clone();
        }

        self.cache.key = key.to_string();
        self.cache.last_try = now;
        self.cache.art = Art {
            artwork: None,
            id: hash_string(key),
            color: color_for(&hash_string(key)),
        };

        if url.is_empty() {
            return self.cache.art.clone();
        }

        // Solo se descarga al cambiar de pista. Se pide una miniatura mayor
        // que la de 60 px que expone Kaset.
        let url = kaset_art_url(url);
        let stamp = now_ms();
        let path = std::env::temp_dir().join(format!(
            "deskdeck-kaset-{}-{}.img",
            std::process::id(),
            stamp
        ));
        let path_arg = path.to_string_lossy().into_owned();
        let result = run(
            "/usr/bin/curl",
            &["-sL", "--max-time", "4", "-o", &path_arg, &url],
            5000,
        )
        .await;

        let bytes = if result.ok {
            std::fs::read(&path).ok()
        } else {
            None
        };
        let _ = std::fs::remove_file(&path);

        match bytes {
            Some(bytes) if !bytes.is_empty() => self.store_art(key, bytes).await,
            _ => self.cache.art.clone(),
        }
    }

    async fn artwork_for(&mut self, key: &str) -> Art {
        let now = now_ms();
        if self.cache.key == key
            && (self.cache.art.artwork.is_some()
                || now.saturating_sub(self.cache.last_try) < 15_000)
        {
            return self.cache.art.clone();
        }

        self.cache.key = key.to_string();
        self.cache.last_try = now;
        self.cache.art = Art {
            artwork: None,
            id: hash_string(key),
            color: color_for(&hash_string(key)),
        };

        let cli = match &self.cli {
            Some(cli) => cli.clone(),
            None => return self.cache.art.clone(),
        };

        let result = run(&cli, &["get", "artworkData"], 3000).await;
        if !result.ok {
            return self.cache.art.clone();
        }

        let mut base64 = result.stdout.trim().to_string();
        if let Some(rest) = base64.strip_prefix("artworkData=") {
            base64 = rest.to_string();
        } else if let Some(rest) = base64.strip_prefix("artworkData:") {
            base64 = rest.to_string();
        }
        base64.retain(|ch| !ch.is_whitespace());

        if base64.len() > 64 && base64.len() < 4 * 1024 * 1024 && is_base64_head(&base64) {
            if let Some(mime) = detect_mime(&base64) {
                let head: String = base64.chars().take(512).collect();
                let artwork = format!("data:{};base64,{}", mime, base64);
                let id = format!("a{}", hash_string(&format!("{}:{}", head, base64.len())));
                self.cache.art = Art {
                    artwork: Some(artwork),
                    id: id.clone(),
                    color: color_for(&id),
                };
            }
        }

        self.cache.art.clone()
    }

    async fn get_cli(&mut self) -> Option<Player> {
        let cli = self.cli.clone()?;
        let keys = [
            "title",
            "artist",
            "album",
            "duration",
            "elapsedTime",
            "playbackRate",
        ];

        let mut args: Vec<&str> = vec!["get"];
        args.extend_from_slice(&keys);

        let result = run(&cli, &args, 2500).await;
        if !result.ok {
            return None;
        }

        let values = parse_get(&result.stdout, &keys);
        let title = clean(values.get("title").map(String::as_str).unwrap_or(""), 180);
        let artist = clean(values.get("artist").map(String::as_str).unwrap_or(""), 180);
        let album = clean(values.get("album").map(String::as_str).unwrap_or(""), 180);

        if title.is_empty() && artist.is_empty() {
            return None;
        }

        let art = self
            .artwork_for(&format!("{}\u{1}{}\u{1}{}", title, artist, album))
            .await;
        let rate = match values.get("playbackRate") {
            Some(value) => num(value),
            None => 1.0,
        };

        Some(Player {
            state: if rate > 0.0 { "playing" } else { "paused" }.to_string(),
            title: if title.is_empty() {
                "Sin título".to_string()
            } else {
                title
            },
            artist: if artist.is_empty() {
                "Artista desconocido".to_string()
            } else {
                artist
            },
            album,
            duration: num(values.get("duration").map(String::as_str).unwrap_or("")),
            elapsed_time: num(
                values
                    .get("elapsedTime")
                    .map(String::as_str)
                    .unwrap_or(""),
            ),
            artwork: art.artwork,
            artwork_id: art.id,
            color: art.color,
            source: "nowplaying-cli".to_string(),
        })
    }

    async fn get_native(&mut self) -> Option<Player> {
        let result = run("/usr/bin/osascript", &["-e", NATIVE_SCRIPT], 4000).await;
        if !result.ok {
            return None;
        }

        let line = result.stdout.trim();
        if line.is_empty() {
            return None;
        }

        let parts: Vec<&str> = line.split('\u{1f}').collect();
        if parts.len() < 7 {
            return None;
        }

        let source = parts[0];
        let state = parts[1];
        let title = clean(parts[2], 180);
        let artist = clean(parts[3], 180);
        let album = clean(parts[4], 180);
        let duration = num(parts[5]);
        let elapsed_time = num(parts[6]);

        if title.is_empty() && artist.is_empty() {
            return None;
        }

        let id = hash_string(&format!("{}\u{1}{}\u{1}{}", title, artist, album));

        Some(Player {
            state: if state == "playing" {
                "playing"
            } else {
                "paused"
            }
            .to_string(),
            title: if title.is_empty() {
                "Sin título".to_string()
            } else {
                title
            },
            artist: if artist.is_empty() {
                "Artista desconocido".to_string()
            } else {
                artist
            },
            album,
            duration,
            elapsed_time,
            artwork: None,
            artwork_id: id.clone(),
            color: color_for(&id),
            source: source.to_string(),
        })
    }

    async fn get_browser(&mut self) -> Option<Player> {
        let script = browser_script();
        let args = ["-e", script.as_str()];
        let result = run("/usr/bin/osascript", &args, 5000).await;
        if !result.ok {
            return None;
        }

        let line = result.stdout.trim();
        if line.is_empty() {
            return None;
        }

        let idx = line.find('\u{1f}')?;
        let source = &line[..idx];
        let data: Value = serde_json::from_str(&line[idx + 1..]).ok()?;

        let raw_title = data.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let raw_artist = data.get("artist").and_then(|v| v.as_str()).unwrap_or("");
        if raw_title.is_empty() && raw_artist.is_empty() {
            return None;
        }

        let title = clean(raw_title, 180);
        let artist = clean(raw_artist, 180);
        let album = clean(
            data.get("album").and_then(|v| v.as_str()).unwrap_or(""),
            180,
        );
        if title.is_empty() && artist.is_empty() {
            return None;
        }

        let mut artwork = None;
        let mut artwork_id = hash_string(&format!("{}\u{1}{}\u{1}{}", title, artist, album));
        let mut color = color_for(&artwork_id);

        if let Some(art) = data.get("artwork").and_then(|v| v.as_str()) {
            if art.starts_with("data:image/") && art.len() < 2_000_000 {
                let head: String = art.chars().take(512).collect();
                artwork_id = format!("b{}", hash_string(&format!("{}:{}", head, art.len())));
                color = color_for(&artwork_id);
                artwork = Some(art.to_string());
            }
        }

        let state = data
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("paused");

        Some(Player {
            state: if state == "playing" {
                "playing"
            } else {
                "paused"
            }
            .to_string(),
            title: if title.is_empty() {
                "Sin título".to_string()
            } else {
                title
            },
            artist: if artist.is_empty() {
                "Artista desconocido".to_string()
            } else {
                artist
            },
            album,
            duration: data.get("duration").and_then(|v| v.as_f64()).unwrap_or(0.0),
            elapsed_time: data.get("elapsed").and_then(|v| v.as_f64()).unwrap_or(0.0),
            artwork,
            artwork_id,
            color,
            source: format!("browser:{}", source),
        })
    }
}

fn normalize(mut player: Player) -> Player {
    let title = clean(&player.title, 180);
    let artist = clean(&player.artist, 180);
    if title.is_empty() && artist.is_empty() {
        return Player::empty();
    }

    let duration = player.duration.max(0.0);
    let mut elapsed_time = player.elapsed_time.max(0.0);
    if duration > 0.0 && elapsed_time > duration {
        elapsed_time = duration;
    }

    if player.artwork_id.is_empty() {
        player.artwork_id = hash_string(&format!("{}\u{1}{}", title, artist));
    }
    if player.color.is_empty() {
        player.color = color_for(&player.artwork_id);
    }
    if player.source.is_empty() {
        player.source = "unknown".to_string();
    }

    player.state = match player.state.as_str() {
        "playing" => "playing",
        "paused" => "paused",
        _ => "stopped",
    }
    .to_string();
    player.title = if title.is_empty() {
        "Sin título".to_string()
    } else {
        title
    };
    player.artist = if artist.is_empty() {
        "Artista desconocido".to_string()
    } else {
        artist
    };
    player.album = clean(&player.album, 180);
    player.duration = duration;
    player.elapsed_time = elapsed_time;
    player
}

fn kaset_art_url(url: &str) -> String {
    let mut out = url.to_string();
    for size in ["w60-h60", "w120-h120", "w226-h226"] {
        if out.contains(size) {
            out = out.replace(size, "w544-h544");
        }
    }
    out
}

/// Convierte un instante ISO 8601 (el `timestamp` de media-control) a
/// milisegundos desde la época. Acepta `Z`, fracciones y desfases `±HH:MM`.
fn parse_iso8601_ms(value: &str) -> Option<u64> {
    if value.len() < 20 {
        return None;
    }

    let year: i64 = value.get(0..4)?.parse().ok()?;
    let month: i64 = value.get(5..7)?.parse().ok()?;
    let day: i64 = value.get(8..10)?.parse().ok()?;
    let hour: i64 = value.get(11..13)?.parse().ok()?;
    let minute: i64 = value.get(14..16)?.parse().ok()?;
    let second: i64 = value.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let mut rest = &value[19..];
    let mut millis: i64 = 0;

    if let Some(fraction) = rest.strip_prefix('.') {
        let digits: String = fraction.chars().take_while(|ch| ch.is_ascii_digit()).collect();
        if digits.is_empty() {
            return None;
        }
        let mut padded = digits.clone();
        while padded.len() < 3 {
            padded.push('0');
        }
        millis = padded[..3].parse().ok()?;
        rest = &fraction[digits.len()..];
    }

    let mut offset_seconds: i64 = 0;
    match rest.as_bytes().first() {
        Some(b'Z') | Some(b'z') => {}
        Some(b'+') | Some(b'-') => {
            let sign = if rest.as_bytes()[0] == b'-' { -1 } else { 1 };
            let body = &rest[1..];
            let (offset_hours, offset_minutes) = if let Some((hours, minutes)) = body.split_once(':') {
                (hours.parse::<i64>().ok()?, minutes.parse::<i64>().ok()?)
            } else if body.len() >= 4 {
                (body[..2].parse().ok()?, body[2..4].parse().ok()?)
            } else {
                return None;
            };
            offset_seconds = sign * (offset_hours * 3600 + offset_minutes * 60);
        }
        _ => {}
    }

    // days_from_civil (Howard Hinnant).
    let adjusted_year = year - if month <= 2 { 1 } else { 0 };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era =
        year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;

    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second - offset_seconds;
    if seconds < 0 {
        return None;
    }

    Some(seconds as u64 * 1000 + millis as u64)
}

fn parse_get(output: &str, keys: &[&str]) -> HashMap<String, String> {
    let normalized = output.replace('\r', "");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut map: HashMap<String, String> = HashMap::new();

    for key in keys {
        let prefix = format!("{}=", key);
        if let Some(line) = lines.iter().find(|line| line.starts_with(&prefix)) {
            map.insert((*key).to_string(), line[prefix.len()..].to_string());
        }
    }

    let plain: Vec<&&str> = lines
        .iter()
        .filter(|line| !line.is_empty() && !looks_like_key_value(line))
        .collect();

    let mut index = 0;
    for key in keys {
        if !map.contains_key(*key) && index < plain.len() {
            map.insert((*key).to_string(), (*plain[index]).to_string());
            index += 1;
        }
    }

    map
}

fn looks_like_key_value(line: &str) -> bool {
    if let Some(idx) = line.find('=') {
        if idx == 0 {
            return false;
        }
        return line[..idx]
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    }
    false
}

fn is_base64_head(base64: &str) -> bool {
    let head: String = base64.chars().take(200).collect();
    let trimmed = head.trim_end_matches('=');
    if head.len() - trimmed.len() > 2 {
        return false;
    }
    trimmed
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '+' || ch == '/')
}

fn image_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some("image/jpeg");
    }
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some("image/png");
    }
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }
    if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    None
}

fn is_tiff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"II*\0") || bytes.starts_with(b"MM\0*")
}

async fn tiff_to_jpeg(bytes: &[u8]) -> Option<Vec<u8>> {
    let stamp = now_ms();
    let dir = std::env::temp_dir();
    let input = dir.join(format!(
        "deskdeck-art-{}-{}.tiff",
        std::process::id(),
        stamp
    ));
    let output = dir.join(format!("deskdeck-art-{}-{}.jpg", std::process::id(), stamp));

    if std::fs::write(&input, bytes).is_err() {
        return None;
    }

    let input_arg = input.to_string_lossy().into_owned();
    let output_arg = output.to_string_lossy().into_owned();
    let result = run(
        "/usr/bin/sips",
        &[
            "-s",
            "format",
            "jpeg",
            "-s",
            "formatOptions",
            "82",
            &input_arg,
            "--out",
            &output_arg,
        ],
        4000,
    )
    .await;

    let jpeg = if result.ok {
        std::fs::read(&output).ok()
    } else {
        None
    };

    let _ = std::fs::remove_file(&input);
    let _ = std::fs::remove_file(&output);

    match jpeg {
        Some(data) if data.starts_with(&[0xFF, 0xD8, 0xFF]) => Some(data),
        _ => None,
    }
}

fn detect_mime(base64: &str) -> Option<&'static str> {
    if base64.starts_with("/9j/") {
        return Some("image/jpeg");
    }
    if base64.starts_with("iVBOR") {
        return Some("image/png");
    }
    if base64.starts_with("R0lGOD") {
        return Some("image/gif");
    }
    if base64.starts_with("UklGR") {
        return Some("image/webp");
    }
    None
}

const NATIVE_SCRIPT: &str = r#"set d to (ASCII character 31)
set out to ""
try
  if application "Spotify" is running then
    tell application "Spotify"
      if player state is playing or player state is paused then
        set t to name of current track
        if t is not "" then
          set out to "spotify" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & ((duration of current track) / 1000) & d & (player position)
        end if
      end if
    end tell
  end if
end try
if out is "" then
  try
    if application "Music" is running then
      tell application "Music"
        if player state is not stopped then
          set t to name of current track
          if t is not "" then
            set out to "music" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & (duration of current track) & d & (player position)
          end if
        end if
      end tell
    end if
  end try
end if
if out is "" then
  try
    if application "iTunes" is running then
      tell application "iTunes"
        if player state is not stopped then
          set t to name of current track
          if t is not "" then
            set out to "itunes" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & (duration of current track) & d & (player position)
          end if
        end if
      end tell
    end if
  end try
end if
return out"#;

const BROWSER_JS: &str = "(function(){try{var m=document.querySelector('video,audio');var md=(navigator.mediaSession&&navigator.mediaSession.metadata)||null;if(!m&&!md)return '';var a=md&&md.artwork&&md.artwork.length?md.artwork[md.artwork.length-1].src:'';return JSON.stringify({title:(md&&md.title)||document.title||'',artist:(md&&md.artist)||'',album:(md&&md.album)||'',state:m?(!m.paused?'playing':'paused'):'paused',duration:(m&&isFinite(m.duration)?m.duration:0),elapsed:(m?m.currentTime:0),artwork:a});}catch(e){return ''}})()";

fn browser_script() -> String {
    let js = BROWSER_JS;
    let blocks: [(&str, &str, String); 4] = [
        (
            "Safari",
            "safari",
            format!(
                "do JavaScript \"{}\" in current tab of front window",
                js
            ),
        ),
        (
            "Brave Browser",
            "brave",
            format!(
                "execute front window's active tab javascript \"{}\"",
                js
            ),
        ),
        (
            "Google Chrome",
            "chrome",
            format!(
                "execute front window's active tab javascript \"{}\"",
                js
            ),
        ),
        (
            "Microsoft Edge",
            "edge",
            format!(
                "execute front window's active tab javascript \"{}\"",
                js
            ),
        ),
    ];

    let mut lines: Vec<String> = vec![
        "set d to (ASCII character 31)".to_string(),
        "set out to \"\"".to_string(),
    ];

    for (app, source, command) in blocks.iter() {
        lines.push("if out is \"\" then".to_string());
        lines.push("  try".to_string());
        lines.push(format!("    if application \"{}\" is running then", app));
        lines.push(format!("      tell application \"{}\"", app));
        lines.push("        if (count of windows) > 0 then".to_string());
        lines.push(format!("          set r to {}", command));
        lines.push(format!(
            "          if r is not missing value and r is not \"\" then set out to \"{}\" & d & r",
            source
        ));
        lines.push("        end if".to_string());
        lines.push("      end tell".to_string());
        lines.push("    end if".to_string());
        lines.push("  end try".to_string());
        lines.push("end if".to_string());
    }

    lines.push("return out".to_string());
    lines.join("\n")
}

/* ------------------------------------------------------------------ */
/* Remote commands                                                     */
/* ------------------------------------------------------------------ */

pub async fn mc_command(cli: &str, command: &str) -> bool {
    let subcommand = match command {
        "playpause" => "toggle-play-pause",
        "next" => "next-track",
        "previous" => "previous-track",
        _ => return false,
    };

    run(cli, &[subcommand], 2500).await.ok
}

pub async fn kaset_command(command: &str) -> bool {
    let verb = match command {
        "playpause" => "playpause",
        "next" => "next track",
        "previous" => "previous track",
        _ => return false,
    };
    let script = format!("tell application \"Kaset\" to {}", verb);
    run("/usr/bin/osascript", &["-e", &script], 2500).await.ok
}

pub async fn np_command(cli: &str, command: &str) -> bool {
    let candidates: &[&str] = match command {
        "playpause" => &["togglePlayPause", "play-pause", "playpause"],
        "next" => &["nextTrack", "next-track", "next"],
        "previous" => &["previousTrack", "previous-track", "previous"],
        _ => return false,
    };

    for subcommand in candidates {
        if run(cli, &[*subcommand], 2000).await.ok {
            return true;
        }
    }
    false
}

pub async fn apple_media_command(command: &str, source: &str) -> bool {
    let verb = match command {
        "playpause" => "playpause",
        "next" => "next track",
        _ => "previous track",
    };

    if source == "spotify" || source == "music" || source == "itunes" {
        let app_name = match source {
            "spotify" => "Spotify",
            "itunes" => "iTunes",
            _ => "Music",
        };
        let direct_script = format!("tell application \"{}\" to {}", app_name, verb);
        let direct = run(
            "/usr/bin/osascript",
            &["-e", direct_script.as_str()],
            2500,
        )
        .await;
        if direct.ok {
            return true;
        }
    }

    let script = [
        "try".to_string(),
        "  if application \"Spotify\" is running then".to_string(),
        format!("    tell application \"Spotify\" to {}", verb),
        "    return \"ok\"".to_string(),
        "  end if".to_string(),
        "end try".to_string(),
        "try".to_string(),
        "  if application \"Music\" is running then".to_string(),
        format!("    tell application \"Music\" to {}", verb),
        "    return \"ok\"".to_string(),
        "  end if".to_string(),
        "end try".to_string(),
        "try".to_string(),
        "  if application \"iTunes\" is running then".to_string(),
        format!("    tell application \"iTunes\" to {}", verb),
        "    return \"ok\"".to_string(),
        "  end if".to_string(),
        "end try".to_string(),
        "return \"\"".to_string(),
    ]
    .join("\n");

    let result = run("/usr/bin/osascript", &["-e", script.as_str()], 3000).await;
    result.ok && result.stdout.trim() == "ok"
}

pub async fn media_key(command: &str) -> bool {
    let code = match command {
        "playpause" => 100,
        "next" => 101,
        _ => 98,
    };
    let script = format!("tell application \"System Events\" to key code {}", code);
    run("/usr/bin/osascript", &["-e", script.as_str()], 2500)
        .await
        .ok
}

pub async fn system_volume(delta: i32) -> bool {
    let script = [
        "set v to output volume of (get volume settings)".to_string(),
        format!("set v to v + ({})", delta),
        "if v > 100 then set v to 100".to_string(),
        "if v < 0 then set v to 0".to_string(),
        "set volume output volume v".to_string(),
        "return v".to_string(),
    ]
    .join("\n");

    run("/usr/bin/osascript", &["-e", script.as_str()], 2500)
        .await
        .ok
}

pub async fn system_mute() -> bool {
    let script = [
        "set m to output muted of (get volume settings)".to_string(),
        "set volume output muted (not m)".to_string(),
        "if m then return \"unmuted\"".to_string(),
        "return \"muted\"".to_string(),
    ]
    .join("\n");

    run("/usr/bin/osascript", &["-e", script.as_str()], 2500)
        .await
        .ok
}
