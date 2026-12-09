'use strict';

/*
 * DeskDeck Bridge
 * Node.js ultra-light backend for an old Android tablet used as a
 * StandBy / Desk Companion over USB (adb reverse tcp:8765 tcp:8765).
 *
 * Native modules only + ws. No Electron, no polling when no client is connected.
 */

const http = require('http');
const fs = require('fs');
const path = require('path');
const os = require('os');
const { execFile } = require('child_process');
const WebSocket = require('ws');

const HOST = '127.0.0.1';
const PORT = 8765;
const TICK_MS = 2000;
const NOTIF_EVERY_TICKS = 2;          // notifications every ~4 s
const NOTIF_FULL_EVERY_MS = 60000;    // full refresh to catch DB resets/deletions
const PLAYER_RESYNC_MS = 10000;       // resend elapsed time even if metadata is unchanged
const INDEX_FILE = path.join(__dirname, 'index.html');
const LCD_FILE = path.join(__dirname, 'lcd.html');

let indexHtml = '';
try {
  indexHtml = fs.readFileSync(INDEX_FILE, 'utf8');
} catch (err) {
  console.error('[deskdeck] No se pudo leer index.html:', err.message);
}
let lcdHtml = '';
try {
  lcdHtml = fs.readFileSync(LCD_FILE, 'utf8');
} catch (err) {
  console.error('[deskdeck] No se pudo leer lcd.html:', err.message);
}

/* ------------------------------------------------------------------ */
/* Helpers                                                             */
/* ------------------------------------------------------------------ */

function run(cmd, args, timeout) {
  return new Promise((resolve) => {
    execFile(
      cmd,
      args,
      { timeout: timeout || 2500, maxBuffer: 8 * 1024 * 1024 },
      (err, stdout, stderr) => {
        resolve({
          ok: !err,
          stdout: stdout || '',
          stderr: stderr || '',
          error: err || null
        });
      }
    );
  });
}

function num(value) {
  const n = Number(value);
  return Number.isFinite(n) ? n : 0;
}

function clean(value, max) {
  return String(value == null ? '' : value)
    .replace(/[\u0000-\u001f\u007f]/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, max || 300);
}

function hashString(value) {
  const s = String(value || '');
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return (h >>> 0).toString(36);
}

function colorFor(id) {
  const h = parseInt(hashString(id), 36) || 0;
  const hue = h % 360;
  return 'hsl(' + hue + ', 62%, 48%)';
}

function emptyPlayer() {
  return {
    state: 'stopped',
    title: 'Sin reproducción',
    artist: 'Abre Spotify, Música o un navegador',
    album: '',
    duration: 0,
    elapsedTime: 0,
    artwork: null,
    artworkId: 'idle',
    color: 'hsl(210, 8%, 26%)',
    source: 'none'
  };
}

/* ------------------------------------------------------------------ */
/* Now Playing: nowplaying-cli                                         */
/* ------------------------------------------------------------------ */

const NP_CANDIDATES = [
  '/opt/local/bin/nowplaying-cli',
  '/usr/local/bin/nowplaying-cli',
  '/opt/homebrew/bin/nowplaying-cli'
];

let npCli = null;
for (const candidate of NP_CANDIDATES) {
  try {
    if (fs.existsSync(candidate)) {
      npCli = candidate;
      break;
    }
  } catch (err) {
    /* ignore */
  }
}

function parseGet(output, keys) {
  const lines = String(output || '').replace(/\r/g, '').split('\n');
  const map = {};

  for (const key of keys) {
    const prefix = key + '=';
    const line = lines.find((item) => item.indexOf(prefix) === 0);
    if (line !== undefined) map[key] = line.slice(prefix.length);
  }

  const plain = lines.filter(
    (line) => line.length > 0 && !/^[A-Za-z0-9_]+=/.test(line)
  );
  let p = 0;
  for (const key of keys) {
    if (map[key] === undefined && plain[p] !== undefined) map[key] = plain[p++];
  }
  return map;
}

function detectMime(base64) {
  if (base64.indexOf('/9j/') === 0) return 'image/jpeg';
  if (base64.indexOf('iVBOR') === 0) return 'image/png';
  if (base64.indexOf('R0lGOD') === 0) return 'image/gif';
  if (base64.indexOf('UklGR') === 0) return 'image/webp';
  return null;
}

const artCache = {
  key: '',
  artwork: null,
  artworkId: '',
  color: '',
  lastTry: 0
};

async function artworkFor(key) {
  const now = Date.now();
  if (
    artCache.key === key &&
    (artCache.artwork || now - artCache.lastTry < 15000)
  ) {
    return artCache;
  }

  artCache.key = key;
  artCache.lastTry = now;
  artCache.artwork = null;
  artCache.artworkId = hashString(key);
  artCache.color = colorFor(artCache.artworkId);

  if (!npCli) return artCache;

  const result = await run(npCli, ['get', 'artworkData'], 3000);
  if (!result.ok) return artCache;

  let base64 = result.stdout.trim();
  if (base64.indexOf('artworkData=') === 0) {
    base64 = base64.slice('artworkData='.length);
  } else if (base64.indexOf('artworkData:') === 0) {
    base64 = base64.slice('artworkData:'.length);
  }
  base64 = base64.replace(/\s+/g, '');

  if (
    base64.length > 64 &&
    base64.length < 4 * 1024 * 1024 &&
    /^[A-Za-z0-9+/]+={0,2}$/.test(base64.slice(0, 200))
  ) {
    const mime = detectMime(base64);
    if (mime) {
      artCache.artwork = 'data:' + mime + ';base64,' + base64;
      artCache.artworkId = 'a' + hashString(base64.slice(0, 512) + ':' + base64.length);
      artCache.color = colorFor(artCache.artworkId);
    }
  }

  return artCache;
}

async function getNowPlayingCli() {
  if (!npCli) return null;

  const keys = ['title', 'artist', 'album', 'duration', 'elapsedTime', 'playbackRate'];
  const result = await run(npCli, ['get'].concat(keys), 2500);
  if (!result.ok) return null;

  const values = parseGet(result.stdout, keys);
  const title = clean(values.title, 180);
  const artist = clean(values.artist, 180);
  const album = clean(values.album, 180);
  if (!title && !artist) return null;

  const art = await artworkFor(title + '\u0001' + artist + '\u0001' + album);
  const rate = values.playbackRate === undefined ? 1 : num(values.playbackRate);

  return {
    state: rate > 0 ? 'playing' : 'paused',
    title: title || 'Sin título',
    artist: artist || 'Artista desconocido',
    album: album,
    duration: num(values.duration),
    elapsedTime: num(values.elapsedTime),
    artwork: art.artwork,
    artworkId: art.artworkId,
    color: art.color,
    source: 'nowplaying-cli'
  };
}

/* ------------------------------------------------------------------ */
/* Now Playing: AppleScript fallback (Spotify / Music)                 */
/* ------------------------------------------------------------------ */

const NATIVE_SCRIPT = [
  'set d to (ASCII character 31)',
  'set out to ""',
  'try',
  '  if application "Spotify" is running then',
  '    tell application "Spotify"',
  '      if player state is playing or player state is paused then',
  '        set t to name of current track',
  '        if t is not "" then',
  '          set out to "spotify" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & ((duration of current track) / 1000) & d & (player position)',
  '        end if',
  '      end if',
  '    end tell',
  '  end if',
  'end try',
  'if out is "" then',
  '  try',
  '    if application "Music" is running then',
  '      tell application "Music"',
  '        if player state is not stopped then',
  '          set t to name of current track',
  '          if t is not "" then',
  '            set out to "music" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & (duration of current track) & d & (player position)',
  '          end if',
  '        end if',
  '      end tell',
  '    end if',
  '  end try',
  'end if',
  'if out is "" then',
  '  try',
  '    if application "iTunes" is running then',
  '      tell application "iTunes"',
  '        if player state is not stopped then',
  '          set t to name of current track',
  '          if t is not "" then',
  '            set out to "itunes" & d & (player state as string) & d & t & d & (artist of current track) & d & (album of current track) & d & (duration of current track) & d & (player position)',
  '          end if',
  '        end if',
  '      end tell',
  '    end if',
  '  end try',
  'end if',
  'return out'
].join('\n');

async function getNativeNowPlaying() {
  const result = await run('/usr/bin/osascript', ['-e', NATIVE_SCRIPT], 4000);
  if (!result.ok) return null;

  const line = result.stdout.trim();
  if (!line) return null;

  const parts = line.split('\u001f');
  if (parts.length < 7) return null;

  const source = parts[0];
  const state = parts[1];
  const title = clean(parts[2], 180);
  const artist = clean(parts[3], 180);
  const album = clean(parts[4], 180);
  const duration = num(parts[5]);
  const elapsedTime = num(parts[6]);
  if (!title && !artist) return null;

  const id = hashString(title + '\u0001' + artist + '\u0001' + album);

  return {
    state: state === 'playing' ? 'playing' : 'paused',
    title: title || 'Sin título',
    artist: artist || 'Artista desconocido',
    album: album,
    duration: duration,
    elapsedTime: elapsedTime,
    artwork: null,
    artworkId: id,
    color: colorFor(id),
    source: source
  };
}

/* ------------------------------------------------------------------ */
/* Now Playing: browser fallback (Safari / Brave / Chrome / Edge)       */
/* ------------------------------------------------------------------ */

const BROWSER_JS = "(function(){try{" +
  "var m=document.querySelector('video,audio');" +
  "var md=(navigator.mediaSession&&navigator.mediaSession.metadata)||null;" +
  "if(!m&&!md)return '';" +
  "var a=md&&md.artwork&&md.artwork.length?md.artwork[md.artwork.length-1].src:'';" +
  "return JSON.stringify({" +
  "title:(md&&md.title)||document.title||''," +
  "artist:(md&&md.artist)||''," +
  "album:(md&&md.album)||''," +
  "state:m?(!m.paused?'playing':'paused'):'paused'," +
  "duration:(m&&isFinite(m.duration)?m.duration:0)," +
  "elapsed:(m?m.currentTime:0)," +
  "artwork:a" +
  "});}catch(e){return ''}})()";

function browserScript() {
  const js = BROWSER_JS;
  const blocks = [
    {
      app: 'Safari',
      source: 'safari',
      command: 'do JavaScript "' + js + '" in current tab of front window'
    },
    {
      app: 'Brave Browser',
      source: 'brave',
      command: 'execute front window\'s active tab javascript "' + js + '"'
    },
    {
      app: 'Google Chrome',
      source: 'chrome',
      command: 'execute front window\'s active tab javascript "' + js + '"'
    },
    {
      app: 'Microsoft Edge',
      source: 'edge',
      command: 'execute front window\'s active tab javascript "' + js + '"'
    }
  ];

  const lines = ['set d to (ASCII character 31)', 'set out to ""'];

  for (const block of blocks) {
    lines.push('if out is "" then');
    lines.push('  try');
    lines.push('    if application "' + block.app + '" is running then');
    lines.push('      tell application "' + block.app + '"');
    lines.push('        if (count of windows) > 0 then');
    lines.push('          set r to ' + block.command);
    lines.push(
      '          if r is not missing value and r is not "" then set out to "' +
        block.source +
        '" & d & r'
    );
    lines.push('        end if');
    lines.push('      end tell');
    lines.push('    end if');
    lines.push('  end try');
    lines.push('end if');
  }

  lines.push('return out');
  return lines.join('\n');
}

async function getBrowserNowPlaying() {
  const result = await run('/usr/bin/osascript', ['-e', browserScript()], 5000);
  if (!result.ok) return null;

  const line = result.stdout.trim();
  if (!line) return null;

  const idx = line.indexOf('\u001f');
  if (idx < 0) return null;

  const source = line.slice(0, idx);
  let data;
  try {
    data = JSON.parse(line.slice(idx + 1));
  } catch (err) {
    return null;
  }
  if (!data || (!data.title && !data.artist)) return null;

  const title = clean(data.title, 180);
  const artist = clean(data.artist, 180);
  const album = clean(data.album, 180);
  if (!title && !artist) return null;

  let artwork = null;
  let artworkId = hashString(title + '\u0001' + artist + '\u0001' + album);
  let color = colorFor(artworkId);

  if (
    typeof data.artwork === 'string' &&
    data.artwork.indexOf('data:image/') === 0 &&
    data.artwork.length < 2000000
  ) {
    artwork = data.artwork;
    artworkId = 'b' + hashString(artwork.slice(0, 512) + ':' + artwork.length);
    color = colorFor(artworkId);
  }

  return {
    state: data.state === 'playing' ? 'playing' : 'paused',
    title: title || 'Sin título',
    artist: artist || 'Artista desconocido',
    album: album,
    duration: num(data.duration),
    elapsedTime: num(data.elapsed),
    artwork: artwork,
    artworkId: artworkId,
    color: color,
    source: 'browser:' + source
  };
}

/* ------------------------------------------------------------------ */
/* Normalization                                                       */
/* ------------------------------------------------------------------ */

function normalizePlayer(player) {
  if (!player) return emptyPlayer();

  const title = clean(player.title, 180);
  const artist = clean(player.artist, 180);
  if (!title && !artist) return emptyPlayer();

  const duration = Math.max(0, num(player.duration));
  let elapsedTime = Math.max(0, num(player.elapsedTime));
  if (duration > 0 && elapsedTime > duration) elapsedTime = duration;

  const id = player.artworkId || hashString(title + '\u0001' + artist);

  return {
    state:
      player.state === 'playing'
        ? 'playing'
        : player.state === 'paused'
        ? 'paused'
        : 'stopped',
    title: title || 'Sin título',
    artist: artist || 'Artista desconocido',
    album: clean(player.album, 180),
    duration: duration,
    elapsedTime: elapsedTime,
    artwork: player.artwork || null,
    artworkId: id,
    color: player.color || colorFor(id),
    source: player.source || 'unknown'
  };
}

async function getNowPlaying() {
  let player = null;

  try {
    player = await getNowPlayingCli();
  } catch (err) {
    /* ignore */
  }

  if (!player) {
    try {
      player = await getNativeNowPlaying();
    } catch (err) {
      /* ignore */
    }
  }

  if (!player) {
    try {
      player = await getBrowserNowPlaying();
    } catch (err) {
      /* ignore */
    }
  }

  return normalizePlayer(player);
}

/* ------------------------------------------------------------------ */
/* macOS notifications (read-only sqlite3)                             */
/* ------------------------------------------------------------------ */

const NOTIF_DB = path.join(
  os.homedir(),
  'Library/Group Containers/group.com.apple.usernoted/db2/db'
);
const SQLITE = '/usr/bin/sqlite3';
const NOTIF_SEP = '\u001f';

let latestNotifications = [];
let notifError = null;
let lastRecId = 0;
let lastNotifSignature = '';
let lastNotifAt = 0;
let lastNotifFullAt = 0;

const APP_NAMES = {
  'com.apple.MobileSMS': 'Mensajes',
  'com.apple.mail': 'Mail',
  'com.apple.iCal': 'Calendario',
  'com.apple.reminders': 'Recordatorios',
  'com.apple.Safari': 'Safari',
  'com.apple.Music': 'Música',
  'com.apple.systempreferences': 'Ajustes',
  'com.apple.UserNotificationCenter': 'Sistema',
  'com.apple.facetime': 'FaceTime',
  'com.apple.Photos': 'Fotos',
  'com.apple.AppStore': 'App Store',
  'com.brave.Browser': 'Brave',
  'com.google.Chrome': 'Chrome',
  'com.microsoft.Edge': 'Edge',
  'com.spotify.client': 'Spotify',
  'com.sertacozercan.Kaset': 'Kaset',
  'com.tinyspeck.slackmacgap': 'Slack',
  'com.microsoft.VSCode': 'VS Code',
  'com.apple.Terminal': 'Terminal',
  'com.apple.ActivityMonitor': 'Monitor de Actividad'
};

function friendlyApp(bundle) {
  if (!bundle) return 'Notificación';
  if (APP_NAMES[bundle]) return APP_NAMES[bundle];
  if (bundle.indexOf('com.apple.') === 0) {
    const tail = bundle.split('.').pop();
    return tail ? tail.charAt(0).toUpperCase() + tail.slice(1) : 'Sistema';
  }
  return bundle;
}

function coreDataDate(value) {
  const n = Number(value);
  if (!Number.isFinite(n) || n <= 0) return null;
  if (n > 1e12) return new Date(n);
  return new Date((978307200 + n) * 1000);
}

function readUInt(buf, offset, size) {
  let value = 0;
  for (let i = 0; i < size; i++) value = value * 256 + buf[offset + i];
  return value;
}

function readInt(buf, offset, size) {
  if (size === 1) return buf.readInt8(offset);
  if (size === 2) return buf.readInt16BE(offset);
  if (size === 4) return buf.readInt32BE(offset);
  if (size === 8) return Number(buf.readBigInt64BE(offset));
  return 0;
}

/*
 * Minimal binary plist parser. It only needs to understand the object types
 * used by usernoted (dict, array, string, integer, real, date, data, bool).
 */
function parseBplist(buf) {
  if (buf.length < 40 || buf.toString('ascii', 0, 8) !== 'bplist00') {
    throw new Error('not a bplist');
  }

  const trailer = buf.length - 32;
  const offsetSize = buf[trailer + 6];
  const refSize = buf[trailer + 7];
  const numObjects = readUInt(buf, trailer + 8, 8);
  const topObject = readUInt(buf, trailer + 16, 8);
  const offsetTableOffset = readUInt(buf, trailer + 24, 8);

  if (!offsetSize || !refSize || offsetSize > 8 || refSize > 8) {
    throw new Error('bad bplist trailer');
  }
  if (!numObjects || numObjects > 200000 || offsetTableOffset >= buf.length) {
    throw new Error('bad bplist sizes');
  }
  if (topObject >= numObjects) throw new Error('bad top object');

  const offsets = new Array(numObjects);
  for (let i = 0; i < numObjects; i++) {
    const off = readUInt(buf, offsetTableOffset + i * offsetSize, offsetSize);
    if (off >= buf.length) throw new Error('bad object offset');
    offsets[i] = off;
  }

  const cache = new Map();

  function parseAt(offset, depth) {
    if (depth > 64) throw new Error('bplist too deep');
    if (cache.has(offset)) return cache.get(offset);
    if (offset < 8 || offset >= buf.length) throw new Error('bad offset');

    const marker = buf[offset];
    const type = marker >> 4;
    const info = marker & 0x0f;
    let pos = offset + 1;
    let value;

    function readLength() {
      if (info !== 0x0f) return info;
      const sizeMarker = buf[pos++];
      if ((sizeMarker & 0xf0) !== 0x10) throw new Error('bad length marker');
      const n = 1 << (sizeMarker & 0x0f);
      const length = readUInt(buf, pos, n);
      pos += n;
      return length;
    }

    switch (type) {
      case 0x0:
        value = info === 0x8 ? false : info === 0x9 ? true : null;
        break;
      case 0x1: {
        const n = 1 << info;
        value = readInt(buf, pos, n);
        break;
      }
      case 0x2: {
        const n = 1 << info;
        value = n === 4 ? buf.readFloatBE(pos) : buf.readDoubleBE(pos);
        break;
      }
      case 0x3:
        value = new Date(978307200000 + buf.readDoubleBE(pos) * 1000);
        break;
      case 0x4: {
        const length = readLength();
        value = buf.slice(pos, pos + length);
        break;
      }
      case 0x5: {
        const length = readLength();
        value = buf.toString('ascii', pos, pos + length);
        break;
      }
      case 0x6: {
        const length = readLength();
        const copy = Buffer.from(buf.slice(pos, pos + length * 2));
        copy.swap16();
        value = copy.toString('utf16le');
        break;
      }
      case 0x8: {
        const n = info + 1;
        value = readUInt(buf, pos, n);
        break;
      }
      case 0xa:
      case 0xc: {
        const count = readLength();
        const arr = [];
        for (let i = 0; i < count; i++) {
          const ref = readUInt(buf, pos, refSize);
          pos += refSize;
          if (ref >= offsets.length) throw new Error('bad array ref');
          arr.push(parseAt(offsets[ref], depth + 1));
        }
        value = arr;
        break;
      }
      case 0xd: {
        const count = readLength();
        const keys = [];
        const values = [];
        for (let i = 0; i < count; i++) {
          const ref = readUInt(buf, pos, refSize);
          pos += refSize;
          if (ref >= offsets.length) throw new Error('bad key ref');
          keys.push(parseAt(offsets[ref], depth + 1));
        }
        for (let i = 0; i < count; i++) {
          const ref = readUInt(buf, pos, refSize);
          pos += refSize;
          if (ref >= offsets.length) throw new Error('bad value ref');
          values.push(parseAt(offsets[ref], depth + 1));
        }
        const obj = {};
        for (let i = 0; i < count; i++) {
          if (typeof keys[i] === 'string') obj[keys[i]] = values[i];
        }
        value = obj;
        break;
      }
      default:
        value = null;
    }

    cache.set(offset, value);
    return value;
  }

  return parseAt(offsets[topObject], 0);
}

function deepFind(obj, keys, depth) {
  if (obj == null || depth > 8) return '';
  if (Array.isArray(obj)) {
    for (const item of obj) {
      const found = deepFind(item, keys, depth + 1);
      if (found) return found;
    }
    return '';
  }
  if (typeof obj !== 'object') return '';

  for (const key of Object.keys(obj)) {
    const lower = key.toLowerCase();
    if (keys.indexOf(lower) >= 0) {
      const value = obj[key];
      if (typeof value === 'string' && value.trim()) return value;
    }
  }
  for (const key of Object.keys(obj)) {
    const found = deepFind(obj[key], keys, depth + 1);
    if (found) return found;
  }
  return '';
}

function extractNotification(bytes, appId, deliveredDate, requestDate) {
  let parsed = null;
  let textFallback = '';

  if (bytes && bytes.length) {
    if (bytes.toString('ascii', 0, 8) === 'bplist00') {
      try {
        parsed = parseBplist(bytes);
      } catch (err) {
        parsed = null;
      }
    }
    if (!parsed) {
      const text = bytes.toString('utf8').replace(/\u0000/g, ' ').trim();
      if (text) {
        try {
          const json = JSON.parse(text);
          if (json && typeof json === 'object') parsed = json;
          else textFallback = text;
        } catch (err) {
          textFallback = text;
        }
      }
    }
  }

  let title = '';
  let subtitle = '';
  let body = '';
  let bundle = appId || '';

  if (parsed && typeof parsed === 'object') {
    const req =
      parsed.req && typeof parsed.req === 'object' ? parsed.req : parsed;
    title = clean(req.titl || req.title || '', 180);
    subtitle = clean(req.subt || req.subtitle || '', 180);
    body = clean(req.body || req.message || req.mess || '', 400);

    if (!title) title = clean(deepFind(parsed, ['titl', 'title'], 0), 180);
    if (!subtitle) {
      subtitle = clean(deepFind(parsed, ['subt', 'subtitle'], 0), 180);
    }
    if (!body) {
      body = clean(deepFind(parsed, ['body', 'message', 'mess'], 0), 400);
    }
    bundle =
      clean(
        (typeof parsed.app === 'string' ? parsed.app : '') ||
          (typeof parsed.bundle === 'string' ? parsed.bundle : '') ||
          (typeof parsed['bundle-id'] === 'string' ? parsed['bundle-id'] : '') ||
          appId,
        180
      ) ||
      appId ||
      '';
  }

  if (!title && !subtitle && !body && textFallback) {
    body = clean(textFallback, 400);
  }

  const timestamp = coreDataDate(deliveredDate || requestDate);

  return {
    id: '',
    app: friendlyApp(bundle),
    bundle: clean(bundle, 180),
    title: title,
    subtitle: subtitle,
    body: body,
    timestamp: timestamp ? timestamp.toISOString() : null
  };
}

function parseNotifRows(stdout) {
  const items = [];
  const lines = String(stdout || '').split('\n');

  for (const line of lines) {
    if (!line) continue;
    const parts = line.split(NOTIF_SEP);
    if (parts.length < 4) continue;

    const recId = Number(parts[0]);
    if (!Number.isFinite(recId)) continue;

    let bytes = null;
    if (parts[2]) {
      try {
        bytes = Buffer.from(parts[2], 'hex');
      } catch (err) {
        bytes = null;
      }
    }

    const item = extractNotification(
      bytes,
      parts[1] || '',
      Number(parts[3]),
      Number(parts[4] || 0)
    );
    item.id = String(recId);
    items.push(item);
  }

  return items;
}

function notifSignature() {
  return (
    (notifError || '') +
    '|' +
    latestNotifications
      .map((item) => item.id)
      .join(',')
  );
}

function permissionError(stderr) {
  return /unable to open database|authorization denied|not permitted|operation not permitted|disk i\/o/i.test(
    String(stderr || '')
  );
}

async function refreshNotifications(full) {
  const now = Date.now();
  if (full) lastNotifFullAt = now;

  if (!fs.existsSync(NOTIF_DB)) {
    const nextError =
      'No se encontró la base de datos de notificaciones de macOS.';
    if (nextError !== notifError) {
      notifError = nextError;
      lastNotifSignature = notifSignature();
      return true;
    }
    notifError = nextError;
    return false;
  }

  const useFull = full || !lastRecId;
  const sql = useFull
    ? 'SELECT rec_id, app_id, hex(data), delivered_date, request_date FROM record ORDER BY rec_id DESC LIMIT 10;'
    : 'SELECT rec_id, app_id, hex(data), delivered_date, request_date FROM record WHERE rec_id > ' +
      lastRecId +
      ' ORDER BY rec_id ASC LIMIT 20;';

  const result = await run(
    SQLITE,
    [
      '-readonly',
      '-cmd',
      '.timeout 1500',
      '-separator',
      NOTIF_SEP,
      NOTIF_DB,
      sql
    ],
    5000
  );

  if (!result.ok) {
    const nextError = permissionError(result.stderr)
      ? 'Sin acceso a notificaciones. Concede Full Disk Access a /opt/local/bin/node o /usr/local/bin/node (el binario que ejecuta DeskDeck) en Ajustes del Sistema > Privacidad y Seguridad > Acceso total al disco.'
      : 'No se pudieron leer las notificaciones de macOS: ' +
        clean(result.stderr || (result.error && result.error.message), 180);

    if (nextError !== notifError) {
      notifError = nextError;
      lastNotifSignature = notifSignature();
      return true;
    }
    notifError = nextError;
    return false;
  }

  const items = parseNotifRows(result.stdout);

  if (useFull) {
    latestNotifications = items;
    lastRecId = items.length ? Number(items[0].id) : 0;
  } else if (items.length) {
    const merged = new Map();
    for (const item of latestNotifications) merged.set(item.id, item);
    for (const item of items) merged.set(item.id, item);
    latestNotifications = Array.from(merged.values())
      .sort((a, b) => Number(b.id) - Number(a.id))
      .slice(0, 10);
    lastRecId = Math.max(lastRecId, Number(items[items.length - 1].id));
  }

  notifError = null;
  lastNotifAt = now;

  const signature = notifSignature();
  if (signature !== lastNotifSignature) {
    lastNotifSignature = signature;
    return true;
  }
  return false;
}

function publicNotifications() {
  return {
    items: latestNotifications,
    error: notifError,
    updatedAt: lastNotifAt
  };
}

/* ------------------------------------------------------------------ */
/* State and broadcast                                                 */
/* ------------------------------------------------------------------ */

let latestPlayer = null;
let lastPlayerSig = '';
let lastPlayerSentAt = 0;
let lastArtId = '';
let syncBusy = false;
let syncTimer = null;
let tickCount = 0;
let forceNextSync = false;

function publicPlayer(includeArtwork) {
  const copy = Object.assign({}, latestPlayer || emptyPlayer());
  if (!includeArtwork) delete copy.artwork;
  return copy;
}

function playerSignature(player) {
  return [
    player.state,
    player.title,
    player.artist,
    player.album,
    player.duration,
    player.artworkId,
    player.source
  ].join('\u0001');
}

function broadcast(payload) {
  if (!wss || wss.clients.size === 0) return;
  const data = JSON.stringify(payload);
  for (const client of wss.clients) {
    if (client.readyState === WebSocket.OPEN) {
      try {
        client.send(data);
      } catch (err) {
        /* ignore */
      }
    }
  }
}

function sendSnapshot(ws) {
  try {
    ws.send(
      JSON.stringify({
        type: 'snapshot',
        player: publicPlayer(true),
        notifications: publicNotifications(),
        serverTime: Date.now()
      })
    );
  } catch (err) {
    /* ignore */
  }
}

/* ------------------------------------------------------------------ */
/* Commands from the tablet                                            */
/* ------------------------------------------------------------------ */

const NP_COMMANDS = {
  playpause: ['togglePlayPause', 'play-pause', 'playpause'],
  next: ['nextTrack', 'next-track', 'next'],
  previous: ['previousTrack', 'previous-track', 'previous']
};

async function npCommand(command) {
  if (!npCli) return false;
  const candidates = NP_COMMANDS[command];
  if (!candidates) return false;

  for (const subcommand of candidates) {
    const result = await run(npCli, [subcommand], 2000);
    if (result.ok) return true;
  }
  return false;
}

async function appleMediaCommand(command, source) {
  const verb =
    command === 'playpause'
      ? 'playpause'
      : command === 'next'
      ? 'next track'
      : 'previous track';

  if (source === 'spotify' || source === 'music' || source === 'itunes') {
    const appName =
      source === 'spotify' ? 'Spotify' : source === 'itunes' ? 'iTunes' : 'Music';
    const direct = await run(
      '/usr/bin/osascript',
      ['-e', 'tell application "' + appName + '" to ' + verb],
      2500
    );
    if (direct.ok) return true;
  }

  const script = [
    'try',
    '  if application "Spotify" is running then',
    '    tell application "Spotify" to ' + verb,
    '    return "ok"',
    '  end if',
    'end try',
    'try',
    '  if application "Music" is running then',
    '    tell application "Music" to ' + verb,
    '    return "ok"',
    '  end if',
    'end try',
    'try',
    '  if application "iTunes" is running then',
    '    tell application "iTunes" to ' + verb,
    '    return "ok"',
    '  end if',
    'end try',
    'return ""'
  ].join('\n');

  const result = await run('/usr/bin/osascript', ['-e', script], 3000);
  return result.ok && result.stdout.trim() === 'ok';
}

async function mediaKey(command) {
  const code = command === 'playpause' ? 100 : command === 'next' ? 101 : 98;
  const result = await run(
    '/usr/bin/osascript',
    ['-e', 'tell application "System Events" to key code ' + code],
    2500
  );
  return result.ok;
}

async function systemVolume(delta) {
  const script = [
    'set v to output volume of (get volume settings)',
    'set v to v + (' + delta + ')',
    'if v > 100 then set v to 100',
    'if v < 0 then set v to 0',
    'set volume output volume v',
    'return v'
  ].join('\n');

  const result = await run('/usr/bin/osascript', ['-e', script], 2500);
  return result.ok;
}

async function systemMute() {
  const script = [
    'set m to output muted of (get volume settings)',
    'set volume output muted (not m)',
    'if m then return "unmuted"',
    'return "muted"'
  ].join('\n');

  const result = await run('/usr/bin/osascript', ['-e', script], 2500);
  return result.ok;
}

async function handleCommand(command) {
  if (
    [
      'playpause',
      'next',
      'previous',
      'volume_up',
      'volume_down',
      'mute'
    ].indexOf(command) < 0
  ) {
    return;
  }

  let ok = false;

  try {
    if (command === 'volume_up' || command === 'volume_down') {
      ok = await systemVolume(command === 'volume_up' ? 6 : -6);
    } else if (command === 'mute') {
      ok = await systemMute();
    } else {
      if (npCli) ok = await npCommand(command);

      if (!ok) {
        const source = latestPlayer ? latestPlayer.source : '';
        if (source.indexOf('browser:') !== 0) {
          ok = await appleMediaCommand(command, source);
        }
        if (!ok) ok = await mediaKey(command);
      }
    }
  } catch (err) {
    ok = false;
  }

  broadcast({
    type: 'toast',
    message: ok ? 'Comando enviado' : 'No se pudo ejecutar el comando',
    ok: ok,
    serverTime: Date.now()
  });

  setTimeout(() => requestSync(true), 500);
}

/* ------------------------------------------------------------------ */
/* Synchronization loop (only while a tablet is connected)             */
/* ------------------------------------------------------------------ */

async function syncNow(force) {
  if (syncBusy) {
    if (force) forceNextSync = true;
    return;
  }
  if (force) forceNextSync = false;
  if (!wss || wss.clients.size === 0) return;

  syncBusy = true;

  try {
    const player = await getNowPlaying();
    latestPlayer = player;

    const signature = playerSignature(player);
    const now = Date.now();

    if (
      force ||
      signature !== lastPlayerSig ||
      now - lastPlayerSentAt >= PLAYER_RESYNC_MS
    ) {
      const includeArtwork = force || player.artworkId !== lastArtId;
      broadcast({
        type: 'player',
        player: publicPlayer(includeArtwork),
        serverTime: now
      });
      lastPlayerSig = signature;
      lastPlayerSentAt = now;
      lastArtId = player.artworkId;
    }

    if (
      force ||
      tickCount % NOTIF_EVERY_TICKS === 0 ||
      now - lastNotifAt >= NOTIF_FULL_EVERY_MS
    ) {
      const full = force || now - lastNotifFullAt >= NOTIF_FULL_EVERY_MS;
      const changed = await refreshNotifications(full);
      if (changed || force) {
        broadcast({
          type: 'notifications',
          notifications: publicNotifications(),
          serverTime: Date.now()
        });
      }
    }
  } catch (err) {
    /* keep the bridge alive */
  } finally {
    syncBusy = false;
  }
}

async function tick() {
  tickCount++;
  await syncNow(forceNextSync);
}

function ensureLoop() {
  if (syncTimer) return;
  tickCount = 0;
  syncTimer = setInterval(() => {
    tick();
  }, TICK_MS);
  tick();
}

function stopLoopIfIdle() {
  if (wss && wss.clients.size > 0) return;
  if (syncTimer) {
    clearInterval(syncTimer);
    syncTimer = null;
  }
  lastPlayerSig = '';
  lastPlayerSentAt = 0;
  lastArtId = '';
  lastNotifSignature = '';
}

function requestSync(force) {
  forceNextSync = forceNextSync || !!force;
  if (!wss || wss.clients.size === 0) return;
  ensureLoop();
  syncNow(forceNextSync);
}

/* ------------------------------------------------------------------ */
/* HTTP + WebSocket server                                             */
/* ------------------------------------------------------------------ */

const server = http.createServer((req, res) => {
  const pathname = String(req.url || '/').split('?')[0];

  if (req.method === 'GET' || req.method === 'HEAD') {
    if (pathname === '/lcd.html') {
      if (!lcdHtml) {
        res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8', 'Cache-Control': 'no-store' });
        res.end('lcd.html no encontrado junto a server.js');
        return;
      }
      res.writeHead(200, {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store, no-cache, must-revalidate',
        'X-Content-Type-Options': 'nosniff',
        'Content-Length': Buffer.byteLength(lcdHtml)
      });
      res.end(req.method === 'HEAD' ? undefined : lcdHtml);
      return;
    }
    if (pathname === '/' || pathname === '/index.html') {
      const preferredTheme = String(req.headers.cookie || '').split(';').map((part) => part.trim()).find((part) => part.indexOf('dd_theme=') === 0);
      const useLcd = preferredTheme && decodeURIComponent(preferredTheme.slice('dd_theme='.length)) === 'lcd';
      const homeHtml = useLcd && lcdHtml ? lcdHtml : indexHtml;
      if (!homeHtml) {
        res.writeHead(500, {
          'Content-Type': 'text/plain; charset=utf-8',
          'Cache-Control': 'no-store'
        });
        res.end('index.html no encontrado junto a server.js');
        return;
      }

      res.writeHead(200, {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store, no-cache, must-revalidate',
        'X-Content-Type-Options': 'nosniff',
        'Content-Length': Buffer.byteLength(homeHtml)
      });
      res.end(req.method === 'HEAD' ? undefined : homeHtml);
      return;
    }

    if (pathname === '/health') {
      const body = JSON.stringify({
        ok: true,
        clients: wss ? wss.clients.size : 0,
        nowplayingCli: npCli,
        notificationsError: notifError,
        uptime: Math.round(process.uptime())
      });
      res.writeHead(200, {
        'Content-Type': 'application/json; charset=utf-8',
        'Cache-Control': 'no-store'
      });
      res.end(req.method === 'HEAD' ? undefined : body);
      return;
    }
  }

  res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
  res.end('Not found');
});

const wss = new WebSocket.Server({
  server: server,
  perMessageDeflate: false,
  maxPayload: 4096
});

wss.on('connection', (ws) => {
  ws.isAlive = true;

  ws.on('pong', () => {
    ws.isAlive = true;
  });

  sendSnapshot(ws);
  ensureLoop();
  requestSync(true);

  const pingTimer = setInterval(() => {
    if (ws.readyState !== WebSocket.OPEN) return;
    if (!ws.isAlive) {
      ws.terminate();
      return;
    }
    ws.isAlive = false;
    ws.ping();
  }, 30000);

  ws.on('message', (raw) => {
    let message;
    try {
      message = JSON.parse(String(raw));
    } catch (err) {
      return;
    }
    if (!message || typeof message.type !== 'string') return;

    if (message.type === 'hello') {
      sendSnapshot(ws);
      requestSync(true);
    } else if (message.type === 'ping') {
      try {
        ws.send(
          JSON.stringify({ type: 'pong', t: message.t || Date.now() })
        );
      } catch (err) {
        /* ignore */
      }
    } else if (message.type === 'refresh') {
      requestSync(true);
    } else if (
      message.type === 'command' &&
      typeof message.command === 'string'
    ) {
      handleCommand(message.command);
    }
  });

  ws.on('close', () => {
    clearInterval(pingTimer);
    stopLoopIfIdle();
  });

  ws.on('error', () => {
    /* ignore per-socket errors */
  });
});

server.listen(PORT, HOST, () => {
  console.log('[deskdeck] http://' + HOST + ':' + PORT);
  console.log(
    '[deskdeck] nowplaying-cli: ' +
      (npCli || 'no encontrado (fallback osascript)')
  );
  console.log('[deskdeck] esperando tablet por adb reverse...');
});

server.on('error', (err) => {
  if (err && err.code === 'EADDRINUSE') {
    console.error(
      '[deskdeck] El puerto ' + PORT + ' ya está en uso. Detén el otro proceso.'
    );
  } else {
    console.error('[deskdeck] Error del servidor:', err.message);
  }
  process.exitCode = 1;
});

function shutdown() {
  if (syncTimer) clearInterval(syncTimer);
  for (const client of wss.clients) {
    try {
      client.close();
    } catch (err) {
      /* ignore */
    }
  }
  wss.close(() => {
    server.close(() => process.exit(0));
  });
  setTimeout(() => process.exit(0), 1500).unref();
}

process.on('SIGINT', shutdown);
process.on('SIGTERM', shutdown);
