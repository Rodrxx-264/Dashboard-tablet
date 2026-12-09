use std::collections::{BTreeMap, HashMap};

use serde_json::{json, Value};

use crate::util::{clean, hex_decode, iso_from_unix_ms, now_ms, num, run};

const SEP: char = '\u{1f}';
const SQLITE: &str = "/usr/bin/sqlite3";

/* ------------------------------------------------------------------ */
/* Binary plist parser (subset used by usernoted)                      */
/* ------------------------------------------------------------------ */

#[derive(Clone, Debug)]
enum PVal {
    Null,
    Bool(bool),
    Int(i64),
    Real(f64),
    Data(Vec<u8>),
    Str(String),
    Array(Vec<PVal>),
    Dict(Vec<(String, PVal)>),
}

fn read_uint(buf: &[u8], offset: usize, size: usize) -> Result<u64, String> {
    if size == 0 || size > 8 {
        return Err("bad integer size".to_string());
    }
    let end = offset
        .checked_add(size)
        .ok_or_else(|| "integer overflow".to_string())?;
    if end > buf.len() {
        return Err("out of bounds".to_string());
    }
    let mut value: u64 = 0;
    for byte in &buf[offset..end] {
        value = (value << 8) | *byte as u64;
    }
    Ok(value)
}

fn read_signed(buf: &[u8], offset: usize, size: usize) -> Result<i64, String> {
    let raw = read_uint(buf, offset, size)?;
    match size {
        1 => Ok(raw as u8 as i8 as i64),
        2 => Ok(raw as u16 as i16 as i64),
        4 => Ok(raw as u32 as i32 as i64),
        _ => Ok(raw as i64),
    }
}

fn read_f64(buf: &[u8], offset: usize) -> Result<f64, String> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| "float overflow".to_string())?;
    if end > buf.len() {
        return Err("out of bounds".to_string());
    }
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&buf[offset..end]);
    Ok(f64::from_bits(u64::from_be_bytes(bytes)))
}

fn read_f32(buf: &[u8], offset: usize) -> Result<f32, String> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| "float overflow".to_string())?;
    if end > buf.len() {
        return Err("out of bounds".to_string());
    }
    let mut bytes = [0u8; 4];
    bytes.copy_from_slice(&buf[offset..end]);
    Ok(f32::from_bits(u32::from_be_bytes(bytes)))
}

struct Bplist<'a> {
    buf: &'a [u8],
    offsets: Vec<usize>,
    ref_size: usize,
    cache: HashMap<usize, PVal>,
}

impl<'a> Bplist<'a> {
    fn slice(&self, start: usize, len: usize) -> Result<&'a [u8], String> {
        let end = start
            .checked_add(len)
            .ok_or_else(|| "slice overflow".to_string())?;
        if end > self.buf.len() {
            return Err("out of bounds".to_string());
        }
        Ok(&self.buf[start..end])
    }

    fn read_length(&self, info: u8, pos: &mut usize) -> Result<usize, String> {
        if info != 0x0f {
            return Ok(info as usize);
        }
        let marker = *self
            .buf
            .get(*pos)
            .ok_or_else(|| "missing length marker".to_string())?;
        *pos += 1;
        if marker & 0xf0 != 0x10 {
            return Err("bad length marker".to_string());
        }
        let size = 1usize << (marker & 0x0f);
        let length = read_uint(self.buf, *pos, size)?;
        *pos += size;
        Ok(length as usize)
    }

    fn parse_at(&mut self, offset: usize, depth: usize) -> Result<PVal, String> {
        if depth > 64 {
            return Err("bplist too deep".to_string());
        }
        if let Some(value) = self.cache.get(&offset) {
            return Ok(value.clone());
        }
        if offset < 8 || offset >= self.buf.len() {
            return Err("bad object offset".to_string());
        }

        let marker = self.buf[offset];
        let kind = marker >> 4;
        let info = marker & 0x0f;
        let mut pos = offset + 1;

        let value = match kind {
            0x0 => match info {
                0x8 => PVal::Bool(false),
                0x9 => PVal::Bool(true),
                _ => PVal::Null,
            },
            0x1 => {
                let size = 1usize << info;
                PVal::Int(read_signed(self.buf, pos, size)?)
            }
            0x2 => {
                let size = 1usize << info;
                if size == 4 {
                    PVal::Real(read_f32(self.buf, pos)? as f64)
                } else {
                    PVal::Real(read_f64(self.buf, pos)?)
                }
            }
            0x3 => PVal::Real(read_f64(self.buf, pos)?),
            0x4 => {
                let len = self.read_length(info, &mut pos)?;
                PVal::Data(self.slice(pos, len)?.to_vec())
            }
            0x5 => {
                let len = self.read_length(info, &mut pos)?;
                PVal::Str(String::from_utf8_lossy(self.slice(pos, len)?).into_owned())
            }
            0x6 => {
                let len = self.read_length(info, &mut pos)?;
                let raw = self.slice(pos, len.saturating_mul(2))?;
                let units: Vec<u16> = raw
                    .chunks_exact(2)
                    .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
                    .collect();
                PVal::Str(String::from_utf16_lossy(&units))
            }
            0x8 => {
                let size = info as usize + 1;
                PVal::Int(read_uint(self.buf, pos, size)? as i64)
            }
            0xa | 0xc => {
                let count = self.read_length(info, &mut pos)?;
                let mut items = Vec::with_capacity(count.min(10_000));
                for _ in 0..count {
                    let reference = read_uint(self.buf, pos, self.ref_size)? as usize;
                    pos += self.ref_size;
                    if reference >= self.offsets.len() {
                        return Err("bad array reference".to_string());
                    }
                    let child = self.offsets[reference];
                    items.push(self.parse_at(child, depth + 1)?);
                }
                PVal::Array(items)
            }
            0xd => {
                let count = self.read_length(info, &mut pos)?;
                let mut key_offsets = Vec::with_capacity(count.min(10_000));
                for _ in 0..count {
                    let reference = read_uint(self.buf, pos, self.ref_size)? as usize;
                    pos += self.ref_size;
                    if reference >= self.offsets.len() {
                        return Err("bad key reference".to_string());
                    }
                    key_offsets.push(self.offsets[reference]);
                }
                let mut value_offsets = Vec::with_capacity(count.min(10_000));
                for _ in 0..count {
                    let reference = read_uint(self.buf, pos, self.ref_size)? as usize;
                    pos += self.ref_size;
                    if reference >= self.offsets.len() {
                        return Err("bad value reference".to_string());
                    }
                    value_offsets.push(self.offsets[reference]);
                }
                let mut entries = Vec::with_capacity(count.min(10_000));
                for index in 0..count {
                    let key = self.parse_at(key_offsets[index], depth + 1)?;
                    let value = self.parse_at(value_offsets[index], depth + 1)?;
                    if let PVal::Str(key) = key {
                        entries.push((key, value));
                    }
                }
                PVal::Dict(entries)
            }
            _ => PVal::Null,
        };

        self.cache.insert(offset, value.clone());
        Ok(value)
    }
}

fn parse_bplist(buf: &[u8]) -> Result<PVal, String> {
    if buf.len() < 40 || &buf[0..8] != b"bplist00" {
        return Err("not a bplist".to_string());
    }

    let trailer = buf.len() - 32;
    let offset_size = buf[trailer + 6] as usize;
    let ref_size = buf[trailer + 7] as usize;
    let num_objects = read_uint(buf, trailer + 8, 8)?;
    let top_object = read_uint(buf, trailer + 16, 8)?;
    let offset_table = read_uint(buf, trailer + 24, 8)?;

    if offset_size == 0 || ref_size == 0 || offset_size > 8 || ref_size > 8 {
        return Err("bad bplist trailer".to_string());
    }
    if num_objects == 0 || num_objects > 200_000 {
        return Err("bad bplist sizes".to_string());
    }
    let num_objects = num_objects as usize;
    if offset_table as usize >= buf.len() {
        return Err("bad offset table".to_string());
    }
    if top_object as usize >= num_objects {
        return Err("bad top object".to_string());
    }

    let mut offsets = Vec::with_capacity(num_objects);
    for index in 0..num_objects {
        let start = offset_table as usize + index * offset_size;
        let offset = read_uint(buf, start, offset_size)? as usize;
        if offset >= buf.len() {
            return Err("bad object offset".to_string());
        }
        offsets.push(offset);
    }

    let top = offsets[top_object as usize];
    let mut parser = Bplist {
        buf,
        offsets,
        ref_size,
        cache: HashMap::new(),
    };
    parser.parse_at(top, 0)
}

fn dict_get<'a>(value: &'a PVal, key: &str) -> Option<&'a PVal> {
    if let PVal::Dict(entries) = value {
        for (entry_key, entry_value) in entries {
            if entry_key == key {
                return Some(entry_value);
            }
        }
    }
    None
}

fn dict_str(value: &PVal, key: &str) -> Option<String> {
    match dict_get(value, key) {
        Some(PVal::Str(text)) => Some(text.clone()),
        Some(PVal::Int(number)) => Some(number.to_string()),
        Some(PVal::Real(number)) => Some(number.to_string()),
        _ => None,
    }
}

fn first_string(value: &PVal, keys: &[&str]) -> String {
    for key in keys {
        if let Some(text) = dict_str(value, key) {
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

fn deep_find(value: &PVal, keys: &[&str], depth: usize) -> String {
    if depth > 8 {
        return String::new();
    }
    match value {
        PVal::Array(items) => {
            for item in items {
                let found = deep_find(item, keys, depth + 1);
                if !found.is_empty() {
                    return found;
                }
            }
        }
        PVal::Dict(entries) => {
            for (key, entry) in entries {
                let lower = key.to_lowercase();
                if keys.iter().any(|wanted| lower == *wanted) {
                    if let PVal::Str(text) = entry {
                        if !text.trim().is_empty() {
                            return text.clone();
                        }
                    }
                }
            }
            for (_, entry) in entries {
                let found = deep_find(entry, keys, depth + 1);
                if !found.is_empty() {
                    return found;
                }
            }
        }
        _ => {}
    }
    String::new()
}

fn json_to_pval(value: &Value) -> PVal {
    match value {
        Value::Null => PVal::Null,
        Value::Bool(flag) => PVal::Bool(*flag),
        Value::Number(number) => match number.as_i64() {
            Some(int) => PVal::Int(int),
            None => PVal::Real(number.as_f64().unwrap_or(0.0)),
        },
        Value::String(text) => PVal::Str(text.clone()),
        Value::Array(items) => PVal::Array(items.iter().map(json_to_pval).collect()),
        Value::Object(map) => PVal::Dict(
            map.iter()
                .map(|(key, value)| (key.clone(), json_to_pval(value)))
                .collect(),
        ),
    }
}

/* ------------------------------------------------------------------ */
/* Notifications                                                       */
/* ------------------------------------------------------------------ */

#[derive(Clone)]
pub struct Notif {
    pub id: String,
    pub app: String,
    pub bundle: String,
    pub title: String,
    pub subtitle: String,
    pub body: String,
    pub timestamp: Option<String>,
}

pub struct NotifState {
    items: Vec<Notif>,
    error: Option<String>,
    last_rec_id: i64,
    last_sig: String,
    pub last_at: u64,
    pub last_full_at: u64,
}

impl NotifState {
    pub fn new() -> Self {
        NotifState {
            items: Vec::new(),
            error: None,
            last_rec_id: 0,
            last_sig: String::new(),
            last_at: 0,
            last_full_at: 0,
        }
    }

    fn signature(&self) -> String {
        let ids: Vec<&str> = self.items.iter().map(|item| item.id.as_str()).collect();
        format!(
            "{}|{}",
            self.error.clone().unwrap_or_default(),
            ids.join(",")
        )
    }

    pub fn public_json(&self) -> Value {
        let items: Vec<Value> = self
            .items
            .iter()
            .map(|item| {
                json!({
                    "id": item.id,
                    "app": item.app,
                    "bundle": item.bundle,
                    "title": item.title,
                    "subtitle": item.subtitle,
                    "body": item.body,
                    "timestamp": item.timestamp
                })
            })
            .collect();

        json!({
            "items": items,
            "error": self.error,
            "updatedAt": self.last_at
        })
    }

    pub async fn refresh(&mut self, full: bool) -> bool {
        let now = now_ms();
        if full {
            self.last_full_at = now;
        }

        let db = db_path();
        if !std::path::Path::new(&db).exists() {
            let next_error =
                "No se encontró la base de datos de notificaciones de macOS.".to_string();
            if self.error.as_deref() != Some(next_error.as_str()) {
                self.error = Some(next_error);
                self.last_sig = self.signature();
                return true;
            }
            self.error = Some(next_error);
            return false;
        }

        let use_full = full || self.last_rec_id == 0;
        let sql = if use_full {
            "SELECT rec_id, app_id, hex(data), delivered_date, request_date FROM record ORDER BY rec_id DESC LIMIT 10;".to_string()
        } else {
            format!(
                "SELECT rec_id, app_id, hex(data), delivered_date, request_date FROM record WHERE rec_id > {} ORDER BY rec_id ASC LIMIT 20;",
                self.last_rec_id
            )
        };

        let separator = SEP.to_string();
        let args = [
            "-readonly",
            "-cmd",
            ".timeout 1500",
            "-separator",
            separator.as_str(),
            db.as_str(),
            sql.as_str(),
        ];

        let result = run(SQLITE, &args, 5000).await;

        if !result.ok {
            let next_error = if permission_error(&result.stderr) {
                "Sin acceso a notificaciones. Concede Full Disk Access al binario de DeskDeck (~/deskdeck-bridge/deskdeck) en Ajustes del Sistema > Privacidad y Seguridad > Acceso total al disco.".to_string()
            } else {
                format!(
                    "No se pudieron leer las notificaciones de macOS: {}",
                    clean(&result.stderr, 180)
                )
            };

            if self.error.as_deref() != Some(next_error.as_str()) {
                self.error = Some(next_error);
                self.last_sig = self.signature();
                return true;
            }
            self.error = Some(next_error);
            return false;
        }

        let items = parse_rows(&result.stdout);

        if use_full {
            self.items = items;
            self.last_rec_id = self
                .items
                .first()
                .and_then(|item| item.id.parse::<i64>().ok())
                .unwrap_or(0);
        } else if !items.is_empty() {
            let mut merged: BTreeMap<i64, Notif> = BTreeMap::new();
            for item in &self.items {
                if let Ok(id) = item.id.parse::<i64>() {
                    merged.insert(id, item.clone());
                }
            }
            for item in &items {
                if let Ok(id) = item.id.parse::<i64>() {
                    merged.insert(id, item.clone());
                }
            }
            let mut list: Vec<Notif> = merged.into_values().rev().collect();
            list.truncate(10);
            self.items = list;

            if let Some(last) = items.last() {
                if let Ok(id) = last.id.parse::<i64>() {
                    if id > self.last_rec_id {
                        self.last_rec_id = id;
                    }
                }
            }
        }

        self.error = None;
        self.last_at = now;

        let signature = self.signature();
        if signature != self.last_sig {
            self.last_sig = signature;
            true
        } else {
            false
        }
    }
}

fn db_path() -> String {
    match std::env::var("HOME") {
        Ok(home) => format!(
            "{}/Library/Group Containers/group.com.apple.usernoted/db2/db",
            home
        ),
        Err(_) => String::new(),
    }
}

fn parse_rows(stdout: &str) -> Vec<Notif> {
    let mut items = Vec::new();

    for line in stdout.split('\n') {
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split(SEP).collect();
        if parts.len() < 4 {
            continue;
        }

        let rec_id = match parts[0].trim().parse::<i64>() {
            Ok(value) => value,
            Err(_) => continue,
        };

        let bytes = if parts[2].is_empty() {
            None
        } else {
            hex_decode(parts[2])
        };

        let delivered = num(parts[3]);
        let request = parts.get(4).map(|value| num(value)).unwrap_or(0.0);

        let mut item = extract(bytes.as_deref(), parts[1], delivered, request);
        item.id = rec_id.to_string();
        items.push(item);
    }

    items
}

fn extract(bytes: Option<&[u8]>, app_id: &str, delivered: f64, request: f64) -> Notif {
    let mut parsed: Option<PVal> = None;
    let mut text_fallback = String::new();

    if let Some(raw) = bytes {
        if !raw.is_empty() {
            if raw.starts_with(b"bplist00") {
                parsed = parse_bplist(raw).ok();
            }
            if parsed.is_none() {
                let text = String::from_utf8_lossy(raw).replace('\0', " ");
                let text = text.trim().to_string();
                if !text.is_empty() {
                    match serde_json::from_str::<Value>(&text) {
                        Ok(value @ Value::Object(_)) | Ok(value @ Value::Array(_)) => {
                            parsed = Some(json_to_pval(&value));
                        }
                        _ => text_fallback = text,
                    }
                }
            }
        }
    }

    let mut title = String::new();
    let mut subtitle = String::new();
    let mut body = String::new();
    let mut bundle = app_id.to_string();

    if let Some(root) = &parsed {
        let req = match dict_get(root, "req") {
            Some(value @ PVal::Dict(_)) | Some(value @ PVal::Array(_)) => value,
            _ => root,
        };

        title = clean(&first_string(req, &["titl", "title"]), 180);
        subtitle = clean(&first_string(req, &["subt", "subtitle"]), 180);
        body = clean(&first_string(req, &["body", "message", "mess"]), 400);

        if title.is_empty() {
            title = clean(&deep_find(root, &["titl", "title"], 0), 180);
        }
        if subtitle.is_empty() {
            subtitle = clean(&deep_find(root, &["subt", "subtitle"], 0), 180);
        }
        if body.is_empty() {
            body = clean(&deep_find(root, &["body", "message", "mess"], 0), 400);
        }

        let parsed_bundle = first_string(root, &["app", "bundle", "bundle-id"]);
        bundle = if parsed_bundle.is_empty() {
            app_id.to_string()
        } else {
            parsed_bundle
        };
    }

    if title.is_empty() && subtitle.is_empty() && body.is_empty() && !text_fallback.is_empty() {
        body = clean(&text_fallback, 400);
    }

    let timestamp = core_data_date(if delivered > 0.0 { delivered } else { request });

    Notif {
        id: String::new(),
        app: friendly_app(&bundle),
        bundle: clean(&bundle, 180),
        title,
        subtitle,
        body,
        timestamp,
    }
}

fn permission_error(stderr: &str) -> bool {
    let lower = stderr.to_lowercase();
    lower.contains("unable to open database")
        || lower.contains("authorization denied")
        || lower.contains("not permitted")
        || lower.contains("operation not permitted")
        || lower.contains("disk i/o")
}

fn core_data_date(value: f64) -> Option<String> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    let ms = if value > 1e12 {
        value
    } else {
        (978_307_200.0 + value) * 1000.0
    };
    Some(iso_from_unix_ms(ms as i64))
}

fn friendly_app(bundle: &str) -> String {
    if bundle.is_empty() {
        return "Notificación".to_string();
    }

    let known = match bundle {
        "com.apple.MobileSMS" => Some("Mensajes"),
        "com.apple.mail" => Some("Mail"),
        "com.apple.iCal" => Some("Calendario"),
        "com.apple.reminders" => Some("Recordatorios"),
        "com.apple.Safari" => Some("Safari"),
        "com.apple.Music" => Some("Música"),
        "com.apple.systempreferences" => Some("Ajustes"),
        "com.apple.UserNotificationCenter" => Some("Sistema"),
        "com.apple.facetime" => Some("FaceTime"),
        "com.apple.Photos" => Some("Fotos"),
        "com.apple.AppStore" => Some("App Store"),
        "com.brave.Browser" => Some("Brave"),
        "com.google.Chrome" => Some("Chrome"),
        "com.microsoft.Edge" => Some("Edge"),
        "com.spotify.client" => Some("Spotify"),
        "com.sertacozercan.Kaset" => Some("Kaset"),
        "com.tinyspeck.slackmacgap" => Some("Slack"),
        "com.microsoft.VSCode" => Some("VS Code"),
        "com.apple.Terminal" => Some("Terminal"),
        "com.apple.ActivityMonitor" => Some("Monitor de Actividad"),
        _ => None,
    };

    if let Some(name) = known {
        return name.to_string();
    }

    if bundle.starts_with("com.apple.") {
        if let Some(tail) = bundle.rsplit('.').next() {
            if !tail.is_empty() {
                let mut chars = tail.chars();
                if let Some(first) = chars.next() {
                    return first.to_uppercase().collect::<String>() + chars.as_str();
                }
            }
        }
        return "Sistema".to_string();
    }

    bundle.to_string()
}
