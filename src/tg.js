// Telegram storage layer. Signs in as the user (phone number + code, no bot)
// and keeps every file as a document in a private channel only they can see.
//
// The channel itself is the database: each file message carries a small JSON
// caption {"td":1,"p":"/folder","n":"name.ext"}, and each folder is a text
// message {"td":1,"d":"/folder"}. Nothing else is needed to rebuild the drive
// on another device.
const crypto = require('crypto');
const fs = require('fs');
const os = require('os');
const path = require('path');
const { pipeline } = require('stream/promises');
const bigInt = require('big-integer');
const { TelegramClient, Api } = require('telegram');
const { LAYER } = require('telegram/tl/AllTLObjects');
const { StringSession } = require('telegram/sessions');
const { CustomFile } = require('telegram/client/uploads');

const CHANNEL_TITLE = 'SkyStash Storage';
// The app's first name. A channel still carrying it is found and renamed.
const OLD_CHANNEL_TITLE = 'TeleDrive Storage';
const CHANNEL_ABOUT = 'Files stored by SkyStash. Do not delete this channel.';
const CHANNEL_PHOTO = path.join(__dirname, 'channel.jpg');

const FRIENDLY = {
  PHONE_NUMBER_INVALID: 'That phone number is not valid. Include the country code, e.g. +1 555 123 4567.',
  PHONE_CODE_INVALID: 'That code is not correct. Try again.',
  PHONE_CODE_EXPIRED: 'That code has expired. Start again to get a new one.',
  PHONE_CODE_EMPTY: 'Enter the code Telegram sent you.',
  PASSWORD_HASH_INVALID: 'That two-step verification password is not correct.',
  PHONE_NUMBER_BANNED: 'This phone number is banned from Telegram.',
  PHONE_NUMBER_FLOOD: 'Too many attempts with this number. Try again later.',
  API_ID_INVALID: 'The Telegram API keys are not valid.',
  AUTH_KEY_UNREGISTERED: 'This session was signed out. Sign in again.',
  CHANNEL_PRIVATE: 'The storage channel is missing in Telegram. Press Refresh to create a new one.',
};

// True when Telegram says the storage channel no longer exists for us.
function channelGone(err) {
  const code = (err && (err.errorMessage || err.message)) || '';
  return /CHANNEL_PRIVATE|CHANNEL_INVALID|CHAT_ID_INVALID/.test(code);
}

function friendly(err) {
  const code = err && (err.errorMessage || err.message || String(err));
  if (FRIENDLY[code]) return FRIENDLY[code];
  if (err && err.seconds) return `Telegram asks you to wait ${err.seconds} seconds before trying again.`;
  return code || 'Something went wrong.';
}

const MEDIA_EXT = /\.(jpe?g|png|gif|webp|bmp|heic|tiff?|mp4|m4v|mov|mkv|avi|webm|wmv)$/i;

// The real (downloadable) preview sizes Telegram keeps for a document.
function realThumbs(doc) {
  return (doc.thumbs || []).filter((t) => t.className === 'PhotoSize' || t.className === 'PhotoSizeProgressive');
}

// Makes a small JPEG preview of a local picture or video, the same one
// Windows Explorer shows. Returns a temp file path, or null.
async function makeThumb(src) {
  if (!MEDIA_EXT.test(src)) return null;
  try {
    const { nativeImage } = require('electron');
    const img = await nativeImage.createThumbnailFromPath(src, { width: 320, height: 320 });
    if (img.isEmpty()) return null;
    const out = path.join(os.tmpdir(), `td-thumb-${process.pid}-${Date.now()}.jpg`);
    fs.writeFileSync(out, img.toJPEG(80));
    return out;
  } catch {
    return null;
  }
}

const PART_SIZE = 512 * 1024;
// Telegram refuses a single file over 2 GB (4 GB for Premium). Anything larger
// is uploaded as several pieces under one group and joined back on download.
// 1900 MB is a whole number of 512 KB chunks (3800) and stays under the limit.
const PART_LIMIT = Number(process.env.TD_PART_LIMIT) || 1900 * 1024 * 1024;

// ---------- optional encryption ----------
// Files can be encrypted on this computer before they leave it: AES-256 in
// counter mode, with a key made from a passphrase only the user knows. Counter
// mode lets any 512 KB part be encrypted on its own, so resuming and split
// files keep working. Each Telegram file has its own random starting counter
// (iv). File names, folders and sizes are NOT hidden, only the contents.
const ENC_CHECK = 'skystash-key-check';

function encKeyFrom(passphrase, salt) {
  return crypto.scryptSync(String(passphrase), salt, 32, { N: 1 << 15, r: 8, p: 1, maxmem: 128 * 1024 * 1024 });
}

// A few bytes that tell a right key from a wrong one without revealing it.
function encCheck(key) {
  return crypto.createHmac('sha256', key).update(ENC_CHECK).digest().subarray(0, 6).toString('base64');
}

// The counter for 16-byte block number `block` of a stream that starts at `iv`.
function ctrAt(iv, block) {
  const out = Buffer.from(iv);
  let carry = block;
  for (let i = 15; i >= 0 && carry > 0; i--) {
    const sum = out[i] + (carry % 256);
    out[i] = sum & 255;
    carry = Math.floor(carry / 256) + (sum >> 8);
  }
  return out;
}

// Encrypts or decrypts (same operation) `bytes` that sit at `offset` in the stream.
// `offset` must be a multiple of 16; PART_SIZE is.
function cryptPart(key, iv, offset, bytes) {
  return crypto.createCipheriv('aes-256-ctr', key, ctrAt(iv, offset / 16)).update(bytes);
}

// The caption that describes a stored file: where it is, its name, and, when
// they apply, its place in a split file and how it was encrypted.
function fileMeta(e, folder, name) {
  const meta = { td: 1, p: folder, n: name };
  if (e.group) { meta.g = e.group; meta.i = e.partIndex; meta.c = e.partCount; meta.s = e.totalSize; }
  if (e.enc) { meta.e = 1; meta.es = e.enc.s; meta.ec = e.enc.c; meta.ev = e.enc.v; }
  if (e.mtime) meta.m = Math.round(e.mtime); // when the original was last changed
  if (e.stamp) meta.v = e.stamp; // the project save that stored it
  return meta;
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

function withTimeout(promise, ms) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error('TIMEOUT')), ms);
  });
  return Promise.race([promise, timeout]).finally(() => clearTimeout(timer));
}

// True when Telegram itself said no (bad request, signed out, forbidden), as
// opposed to a dropped connection, a timeout or a "slow down" that will pass.
function isRefusal(err) {
  if (err && /AUTH_KEY_UNREGISTERED|CANCELLED|INTERRUPTED/.test(err.message || '')) return true;
  if (!err || !err.errorMessage) return false;
  if (err.seconds) return false;
  return [400, 401, 403, 406].includes(err.code);
}

function normFolder(p) {
  const parts = String(p || '/').split('/').map((s) => s.trim()).filter(Boolean);
  return '/' + parts.join('/');
}

function joinFolder(parent, name) {
  return normFolder(parent + '/' + name);
}

function isInside(folder, candidate) {
  return candidate === folder || candidate.startsWith(folder === '/' ? '/' : folder + '/');
}

// ---------- saving a whole project ----------

// Never worth storing: they are rebuilt or re-downloaded from the project itself.
const SKIP_DIRS = new Set(['node_modules', '.git', '.hg', '.svn', '.venv', 'venv', '__pycache__', '.next', '.nuxt', '.gradle', '.idea', '.vs', '.cache']);
// Files that usually hold passwords and keys. Examples of them are fine.
const SECRET_FILE = /^\.env(\..+)?$/i;
const SECRET_EXAMPLE = /\.(example|sample|template|dist)$/i;
const PROJECT_FILE_LIMIT = 3000;
// Downloads ask Telegram for this many parts of this size at the same time.
const DL_PART = (Number(process.env.SKYSTASH_DL_KB) || 1024) * 1024;
const DL_WORKERS = Number(process.env.SKYSTASH_DL_WORKERS) || 4;
// Big files come down over this many extra connections side by side.
const DL_CONNS = Number(process.env.SKYSTASH_DL_CONNS) || 8;
const DL_MANY_FROM = 8 * 1024 * 1024;
const DL_DEBUG = !!process.env.SKYSTASH_DEBUG; // development only: time every part
// Older copies of changed project files live in /<tool>/_history/<project>/<time of the save>/...
const HISTORY_DIR = '_history';
const HISTORY_KEEP = 5; // versions kept per project
const AI_FOLDERS = new Set(['Claude', 'Cursor', 'VS Code', 'ChatGPT', 'Gemini', 'Copilot', 'Windsurf', 'AI']);
// A save's time as text that sorts by date and is fine as a folder name.
function makeStamp(d) {
  const p = (n) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}.${p(d.getMinutes())}.${p(d.getSeconds())}`;
}

// Reads the patterns of a .gitignore file. Covers the common forms: names,
// folders/, *.ext, path/with/slashes, ** and !negation. Later lines win.
function gitignoreRules(text) {
  const rules = [];
  for (let line of String(text).split(/\r?\n/)) {
    line = line.trim();
    if (!line || line.startsWith('#')) continue;
    const neg = line.startsWith('!');
    if (neg) line = line.slice(1);
    const dirOnly = line.endsWith('/');
    if (dirOnly) line = line.slice(0, -1);
    const anchored = line.includes('/');
    if (line.startsWith('/')) line = line.slice(1);
    if (!line) continue;
    let re = '';
    for (let i = 0; i < line.length; i++) {
      const c = line[i];
      if (c === '*') {
        if (line[i + 1] === '*') {
          i++;
          if (line[i + 1] === '/') { i++; re += '(?:.*/)?'; } else re += '.*';
        } else re += '[^/]*';
      } else if (c === '?') re += '[^/]';
      else re += c.replace(/[.+^${}()|[\]\\]/g, '\\$&');
    }
    try {
      rules.push({ neg, dirOnly, re: new RegExp((anchored ? '^' : '(?:^|/)') + re + '$') });
    } catch {}
  }
  return rules;
}

// Returns (relativePath, isDirectory) => true when that entry is left out.
function projectIgnore(root) {
  let rules = [];
  try {
    rules = gitignoreRules(fs.readFileSync(path.join(root, '.gitignore'), 'utf8'));
  } catch {}
  return (rel, isDir) => {
    const base = rel.slice(rel.lastIndexOf('/') + 1);
    if (isDir && SKIP_DIRS.has(base)) return true;
    if (!isDir && SECRET_FILE.test(base) && !SECRET_EXAMPLE.test(base)) return true;
    let out = false;
    for (const r of rules) {
      if (r.dirOnly && !isDir) continue;
      if (r.re.test(rel)) out = !r.neg;
    }
    return out;
  };
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

class TelegramDrive {
  constructor({ vault, emit }) {
    this.vault = vault;
    this.emit = emit;
    this.client = null;
    this.peer = null;
    this.items = new Map(); // message id -> entry
    this.pending = null; // login prompt waiting for the user
    this.queue = [];
    this.paused = []; // transfers the user paused; they wait here until resumed
    this.running = false;
    this.nextTransfer = 1;
  }

  // ---------- connection ----------

  async _makeClient() {
    const apiId = Number(this.vault.get('apiId'));
    const apiHash = this.vault.get('apiHash');
    const session = new StringSession(this.vault.get('session') || '');
    const client = new TelegramClient(session, apiId, apiHash, {
      connectionRetries: 5,
      deviceModel: 'SkyStash Desktop',
      appVersion: '0.1.0',
    });
    client.setLogLevel(process.env.SKYSTASH_DEBUG ? 'info' : 'error');
    client.setParseMode(undefined); // captions are JSON, never markdown
    this.client = client;
    return client;
  }

  // True when a saved session is still valid.
  async resume() {
    if (!this.vault.get('session')) return false;
    const client = await this._makeClient();
    const id = this.vault.get('channelId');
    const hash = this.vault.get('channelHash');
    this._connect = async () => {
      await client.connect();
      if (!(await client.checkAuthorization())) throw new Error('AUTH_KEY_UNREGISTERED');
      await this._openChannel();
      this.restoreUploads();
    };
    if (id && hash) {
      // Fast start: show the file list saved last time right away and let
      // the connection come up in the background. Every Telegram call waits
      // for it through _up().
      this.peer = new Api.InputPeerChannel({ channelId: bigInt(id), accessHash: bigInt(hash) });
      const saved = this.vault.get('index');
      if (Array.isArray(saved)) this.items = new Map(saved.map((e) => [e.id, e]));
      this.ready = this._connect();
      this.ready.catch(() => {});
      return true;
    }
    await this._up();
    return true;
  }

  // Waits for the background connection; retries it if the last try failed.
  async _up() {
    if (!this._connect) return;
    if (!this.ready) this.ready = this._connect();
    const attempt = this.ready;
    try {
      await attempt;
    } catch (err) {
      if (this.ready === attempt) this.ready = null;
      throw err;
    }
  }

  // Saves the file list (encrypted, in the vault) for the next fast start.
  persist() {
    clearTimeout(this.persistTimer);
    this.persistTimer = setTimeout(() => {
      if (this.vault.unlocked && this.peer) this.vault.set({ index: [...this.items.values()] });
    }, 800);
  }

  async disconnect() {
    this._dlClose();
    this._cancelLogin();
    clearTimeout(this.persistTimer);
    this._connect = null;
    this.ready = null;
    this.uploadsRestored = false;
    const client = this.client;
    this.client = null;
    this.peer = null;
    this.items.clear();
    this.thumbs = null;
    this.thumbChain = null;
    if (client) {
      try {
        await client.destroy();
      } catch {}
    }
  }

  // ---------- login ----------

  _ask(kind) {
    this.pending = deferred();
    this.pending.promise.catch(() => {});
    this.emit('login', { step: kind });
    return this.pending.promise;
  }

  _cancelLogin() {
    if (this.pending) {
      this.pending.reject(new Error('cancelled'));
      this.pending = null;
    }
  }

  provide(value) {
    if (!this.pending) return;
    const p = this.pending;
    this.pending = null;
    p.resolve(String(value).trim());
  }

  // Starts the phone -> code -> (two-step password) conversation. Progress is
  // reported through 'login' events; the renderer answers with provide().
  async login(phone) {
    await this.disconnect();
    const client = await this._makeClient();
    let firstPhone = phone;
    let fatal = null;
    let cancelled = false;
    // A cancelled attempt must not tear down the attempt that replaced it.
    const stop = async () => {
      if (this.client === client) await this.disconnect();
    };
    try {
      await client.start({
        phoneNumber: async () => {
          if (firstPhone) {
            const p = firstPhone;
            firstPhone = null;
            return p;
          }
          return this._ask('phone');
        },
        phoneCode: async () => this._ask('code'),
        password: async () => this._ask('password'),
        onError: async (err) => {
          if (this.client !== client || (err && err.message === 'cancelled')) {
            cancelled = true;
            return true;
          }
          const code = err && err.errorMessage;
          if (err && err.seconds || code === 'API_ID_INVALID' || code === 'PHONE_NUMBER_BANNED') {
            fatal = err;
            return true;
          }
          this.emit('login', { error: friendly(err) });
          return false;
        },
      });
    } catch (err) {
      await stop();
      if (cancelled || this.client !== client && !fatal) return { ok: false };
      return { ok: false, error: friendly(fatal || err) };
    }
    if (this.client !== client) return { ok: false };
    if (fatal || !(await client.checkAuthorization())) {
      await stop();
      return { ok: false, error: friendly(fatal || new Error('Sign-in did not complete.')) };
    }
    this.vault.set({ session: client.session.save() });
    await this._openChannel();
    return { ok: true };
  }

  async logout() {
    if (this.client) {
      try {
        await this.client.invoke(new Api.auth.LogOut());
      } catch {}
    }
    this.vault.set({ session: '', channelId: '', channelHash: '', channelPhoto: '', me: null, index: null, uploads: null });
    await this.disconnect();
  }

  async me() {
    const saved = this.vault.get('me');
    if (saved) return saved;
    await this._up();
    const u = await this.client.getMe();
    const me = {
      name: [u.firstName, u.lastName].filter(Boolean).join(' ') || u.username || 'You',
      phone: u.phone ? '+' + u.phone : '',
    };
    this.vault.set({ me });
    return me;
  }

  // ---------- storage channel ----------

  async _openChannel() {
    const client = this.client;
    let id = this.vault.get('channelId');
    let hash = this.vault.get('channelHash');

    if (id && hash) {
      const peer = new Api.InputPeerChannel({ channelId: bigInt(id), accessHash: bigInt(hash) });
      try {
        const res = await client.invoke(new Api.channels.GetChannels({ id: [peer] }));
        const chat = res.chats[0];
        // A deleted channel can come back as a "forbidden" stub instead of an error.
        if (!chat || chat.className !== 'Channel' || chat.left) throw new Error('CHANNEL_PRIVATE');
        this.peer = peer;
        if (chat.title === OLD_CHANNEL_TITLE) this._renameChannel();
        this._brandChannel();
        return;
      } catch (err) {
        if (!channelGone(err)) throw err; // e.g. offline: keep the saved channel
        id = hash = '';
      }
    }

    // A channel made earlier, e.g. on another device.
    let oldName = false;
    for await (const d of client.iterDialogs({})) {
      const e = d.entity;
      if (d.isChannel && e && e.creator && (e.title === CHANNEL_TITLE || e.title === OLD_CHANNEL_TITLE) && e.accessHash) {
        oldName = e.title === OLD_CHANNEL_TITLE;
        id = e.id.toString();
        hash = e.accessHash.toString();
        break;
      }
    }

    if (!id) {
      const res = await client.invoke(
        new Api.channels.CreateChannel({ title: CHANNEL_TITLE, about: CHANNEL_ABOUT, broadcast: true })
      );
      const chat = res.chats[0];
      id = chat.id.toString();
      hash = chat.accessHash.toString();
    }

    this.vault.set({ channelId: id, channelHash: hash });
    this.peer = new Api.InputPeerChannel({ channelId: bigInt(id), accessHash: bigInt(hash) });
    if (oldName) this._renameChannel();
    this._brandChannel(); // not awaited: the drive works without it
  }

  // The storage channel was deleted in Telegram while we were using it:
  // start a fresh one so the app keeps working.
  async recover() {
    this.vault.set({ channelId: '', channelHash: '', channelPhoto: '' });
    this.peer = null;
    this.items.clear();
    this.thumbs = null;
    await this._openChannel();
    this.persist();
    this.emit('changed', this.snapshot());
    this.emit('notice', 'Your storage channel was deleted in Telegram, so a new empty one was created.');
  }

  // Brings a channel made under the app's first name up to the current one.
  async _renameChannel() {
    try {
      const channel = new Api.InputChannel({ channelId: this.peer.channelId, accessHash: this.peer.accessHash });
      await this.client.invoke(new Api.channels.EditTitle({ channel, title: CHANNEL_TITLE }));
      await this.client.invoke(new Api.messages.EditChatAbout({ peer: this.peer, about: CHANNEL_ABOUT }));
    } catch {}
  }

  // Gives the storage channel the app's logo as its picture, once per logo.
  async _brandChannel() {
    try {
      if (!fs.existsSync(CHANNEL_PHOTO)) return;
      const bytes = fs.readFileSync(CHANNEL_PHOTO);
      const mark = this.vault.get('channelId') + ':' + crypto.createHash('sha1').update(bytes).digest('hex');
      if (this.vault.get('channelPhoto') === mark) return;
      const file = await this.client.uploadFile({
        file: new CustomFile('logo.png', bytes.length, '', bytes),
        workers: 1,
      });
      await this.client.invoke(
        new Api.channels.EditPhoto({
          channel: new Api.InputChannel({ channelId: this.peer.channelId, accessHash: this.peer.accessHash }),
          photo: new Api.InputChatUploadedPhoto({ file }),
        })
      );
      this.vault.set({ channelPhoto: mark });
    } catch {}
  }

  // ---------- listing ----------

  _entry(msg) {
    let meta = null;
    if (msg.message && msg.message.startsWith('{')) {
      try {
        const m = JSON.parse(msg.message);
        if (m && m.td === 1) meta = m;
      } catch {}
    }
    if (msg.document) {
      const file = msg.file;
      const e = {
        id: msg.id,
        type: 'file',
        name: (meta && meta.n) || (file && file.name) || `file-${msg.id}`,
        folder: normFolder(meta && meta.p),
        size: Number(msg.document.size),
        mime: msg.document.mimeType || '',
        date: msg.date * 1000,
        thumb: realThumbs(msg.document).length > 0,
      };
      // Piece of a file that was split because it was over the size limit.
      if (meta && meta.g) {
        e.group = meta.g;
        e.partIndex = meta.i | 0;
        e.partCount = meta.c | 0;
        e.totalSize = Number(meta.s) || e.size;
      }
      // Encrypted before upload: salt, key check and starting counter.
      if (meta && meta.e === 1 && meta.es && meta.ec && meta.ev) e.enc = { s: meta.es, c: meta.ec, v: meta.ev };
      if (meta && meta.m) e.mtime = Number(meta.m);
      if (meta && meta.v) e.stamp = String(meta.v);
      return e;
    }
    if (meta && meta.d) {
      return { id: msg.id, type: 'folder', path: normFolder(meta.d), date: msg.date * 1000 };
    }
    return null;
  }

  async refresh() {
    await this._up();
    const items = new Map();
    for await (const msg of this.client.iterMessages(this.peer, {})) {
      const e = this._entry(msg);
      if (e) items.set(e.id, e);
    }
    this.items = items;
    this.persist();
    return this.snapshot();
  }

  // Turns the raw messages into the files the user sees: the pieces of a split
  // file become one entry. Each file carries `partIds`, the message ids behind
  // it, so delete / download / rename act on every piece. `id` is the first
  // piece's id, so the rest of the app keeps treating a file as one thing.
  _logical() {
    const groups = new Map();
    const files = [];
    for (const e of this.items.values()) {
      if (e.type !== 'file') continue;
      if (e.group) {
        if (!groups.has(e.group)) groups.set(e.group, []);
        groups.get(e.group).push(e);
      } else {
        files.push({
          id: e.id, type: 'file', name: e.name, folder: e.folder, size: e.size,
          mime: e.mime, date: e.date, thumb: e.thumb, partIds: [e.id], enc: !!e.enc,
        });
      }
    }
    for (const parts of groups.values()) {
      parts.sort((a, b) => a.partIndex - b.partIndex);
      const first = parts[0];
      const complete = parts.length === first.partCount && parts.every((p, i) => p.partIndex === i);
      files.push({
        id: first.id, type: 'file', name: first.name, folder: first.folder,
        size: first.totalSize || parts.reduce((s, p) => s + p.size, 0),
        mime: first.mime, date: Math.min(...parts.map((p) => p.date)), thumb: false,
        split: true, complete, partCount: first.partCount, partIds: parts.map((p) => p.id), enc: !!first.enc,
      });
    }
    this._logicalCache = files;
    return files;
  }

  _file(id) {
    return (this._logicalCache || this._logical()).find((f) => f.id === id) || null;
  }

  snapshot() {
    const folders = new Set();
    const addFolder = (p) => {
      let cur = p; // every ancestor exists too
      while (cur !== '/') {
        folders.add(cur);
        cur = normFolder(path.posix.dirname(cur));
      }
    };
    for (const e of this.items.values()) {
      addFolder(e.type === 'file' ? e.folder : e.path);
    }
    const files = this._logical();
    let used = 0;
    for (const f of files) used += f.size;
    return { files, folders: [...folders].sort(), used, enc: this.encStatus() };
  }

  // ---------- previews ----------

  // Small preview of a file as a data: URL, or null. Kept in memory only, so
  // nothing readable is left on disk behind the app password.
  thumbnail(id) {
    if (!this.thumbs) this.thumbs = new Map();
    if (this.thumbs.has(id)) return this.thumbs.get(id);
    // One at a time, so a big folder does not flood Telegram with requests.
    const job = (this.thumbChain || Promise.resolve()).then(async () => {
      if (!this.client || !this.peer) return null;
      await this._up();
      const [msg] = await this.client.getMessages(this.peer, { ids: [id] });
      if (!msg || !msg.document) return null;
      const sizes = realThumbs(msg.document);
      if (!sizes.length) return null;
      const pick = sizes.find((s) => s.type === 'm') || sizes[0];
      const buf = await this.client.downloadMedia(msg, { thumb: pick });
      if (!buf || !buf.length) return null;
      return 'data:image/jpeg;base64,' + Buffer.from(buf).toString('base64');
    });
    this.thumbChain = job.catch(() => null);
    const cached = job.catch(() => {
      this.thumbs.delete(id);
      return null;
    });
    this.thumbs.set(id, cached);
    return cached;
  }

  // ---------- folders ----------

  async createFolder(parent, name) {
    const clean = String(name).replace(/[\\/]/g, ' ').trim();
    if (!clean) throw new Error('Give the folder a name.');
    const p = joinFolder(parent, clean);
    if (this.snapshot().folders.includes(p)) throw new Error('A folder with that name already exists.');
    const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: p }) });
    this.items.set(msg.id, { id: msg.id, type: 'folder', path: p, date: Date.now() });
    return this.snapshot();
  }

  async _setText(id, meta) {
    await this.client.editMessage(this.peer, { message: id, text: JSON.stringify(meta) });
  }

  // Moves or renames a folder with everything in it.
  async moveFolder(from, to) {
    from = normFolder(from);
    to = normFolder(to);
    if (from === '/' || from === to) return this.snapshot();
    if (isInside(from, to)) throw new Error('A folder cannot be moved into itself.');
    const swap = (p) => normFolder(to + p.slice(from.length));
    let hadMarker = false;
    for (const e of [...this.items.values()]) {
      if (e.type === 'file' && isInside(from, e.folder)) {
        const folder = swap(e.folder);
        await this._setText(e.id, fileMeta(e, folder, e.name));
        e.folder = folder;
      } else if (e.type === 'folder' && isInside(from, e.path)) {
        const p = swap(e.path);
        await this._setText(e.id, { td: 1, d: p });
        e.path = p;
        hadMarker = true;
      }
    }
    if (!hadMarker && !this.snapshot().folders.includes(to)) {
      const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: to }) });
      this.items.set(msg.id, { id: msg.id, type: 'folder', path: to, date: Date.now() });
    }
    return this.snapshot();
  }

  async deleteFolder(folder) {
    folder = normFolder(folder);
    if (folder === '/') throw new Error('The top folder cannot be deleted.');
    const ids = [];
    for (const e of this.items.values()) {
      if (isInside(folder, e.type === 'file' ? e.folder : e.path)) ids.push(e.id);
    }
    await this._delete(ids);
    // Keep the parent visible even if this was the only thing in it.
    const parent = normFolder(path.posix.dirname(folder));
    if (parent !== '/' && !this.snapshot().folders.includes(parent)) {
      const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: parent }) });
      this.items.set(msg.id, { id: msg.id, type: 'folder', path: parent, date: Date.now() });
    }
    return this.snapshot();
  }

  // ---------- files ----------

  async _delete(ids) {
    for (let i = 0; i < ids.length; i += 100) {
      const chunk = ids.slice(i, i + 100);
      await this.client.deleteMessages(this.peer, chunk, { revoke: true });
      chunk.forEach((id) => this.items.delete(id));
    }
  }

  async deleteFiles(ids) {
    const folders = new Set();
    const msgIds = [];
    for (const id of ids) {
      const f = this._file(id);
      if (!f) continue;
      folders.add(f.folder);
      for (const pid of f.partIds) if (this.items.has(pid)) msgIds.push(pid); // every piece
    }
    await this._delete(msgIds);
    // Don't let a folder vanish just because its last file was removed.
    const still = this.snapshot().folders;
    for (const f of folders) {
      if (f !== '/' && !still.includes(f)) {
        const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: f }) });
        this.items.set(msg.id, { id: msg.id, type: 'folder', path: f, date: Date.now() });
      }
    }
    return this.snapshot();
  }

  async updateFile(id, { name, folder }) {
    const f = this._file(id);
    if (!f) throw new Error('That file no longer exists.');
    const newName = name !== undefined ? String(name).replace(/[\\/]/g, ' ').trim() : f.name;
    if (!newName) throw new Error('Give the file a name.');
    const newFolder = folder !== undefined ? normFolder(folder) : f.folder;
    if (newName === f.name && newFolder === f.folder) return this.snapshot();
    // Rewrite every piece's caption, keeping that piece's own split fields.
    for (const pid of f.partIds) {
      const e = this.items.get(pid);
      if (!e) continue;
      await this._setText(pid, fileMeta(e, newFolder, newName));
      e.name = newName;
      e.folder = newFolder;
    }
    return this.snapshot();
  }

  // Copies files (and folders with everything in them) into `dest`. Nothing is
  // uploaded again: Telegram is asked to send the stored file once more.
  async copyItems(ids, folders, dest) {
    dest = normFolder(dest);
    await this._up();
    const taken = (folder, name) => this._logical().some((f) => f.folder === folder && f.name === name);
    const freeName = (folder, name) => {
      if (!taken(folder, name)) return name;
      const ext = path.extname(name);
      const stem = name.slice(0, name.length - ext.length);
      for (let i = 1; ; i++) {
        const n = `${stem} (copy${i > 1 ? ' ' + i : ''})${ext}`;
        if (!taken(folder, n)) return n;
      }
    };
    const copyFile = async (f, folder) => {
      const name = freeName(folder, f.name);
      const group = f.split ? crypto.randomBytes(8).toString('hex') : undefined;
      const msgs = await this.client.getMessages(this.peer, { ids: f.partIds });
      for (const msg of msgs) {
        const e = msg && this.items.get(msg.id);
        if (!msg || !msg.media || !e) throw new Error('That file no longer exists.');
        const meta = fileMeta({ ...e, group, stamp: undefined }, folder, name);
        const sent = await this.client.sendFile(this.peer, { file: msg.media, caption: JSON.stringify(meta), forceDocument: true });
        const ne = this._entry(sent);
        if (ne) this.items.set(ne.id, ne);
      }
    };
    const files = this._logical();
    for (const id of ids) {
      const f = files.find((x) => x.id === id);
      if (f) await copyFile(f, dest);
    }
    for (const from of folders.map(normFolder)) {
      if (from === '/') continue;
      if (isInside(from, dest)) throw new Error('A folder cannot be copied into itself.');
      const base = path.posix.basename(from);
      const all = this.snapshot().folders;
      let to = joinFolder(dest, base);
      for (let i = 1; all.includes(to); i++) to = joinFolder(dest, `${base} (copy${i > 1 ? ' ' + i : ''})`);
      const inside = files.filter((f) => isInside(from, f.folder));
      if (!inside.length) {
        const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: to }) });
        this.items.set(msg.id, { id: msg.id, type: 'folder', path: to, date: Date.now() });
      }
      for (const f of inside) await copyFile(f, normFolder(to + f.folder.slice(from.length)));
    }
    this.persist();
    return this.snapshot();
  }

  // ---------- speed limits ----------

  // In KB per second; 0 means no limit.
  limits() {
    const l = this.vault.get('limits') || {};
    return { up: Math.max(0, Number(l.up) || 0), down: Math.max(0, Number(l.down) || 0) };
  }

  setLimits({ up, down }) {
    const clean = (v) => {
      const n = Math.floor(Number(v));
      if (!Number.isFinite(n) || n < 0) throw new Error('Type a number, or 0 for no limit.');
      if (n > 0 && n < 16) throw new Error('The smallest limit is 16 KB/s.');
      return Math.min(n, 10000000);
    };
    this.vault.set({ limits: { up: clean(up), down: clean(down) } });
    this.pace = { up: 0, down: 0 };
  }

  // Holds a transfer back so that `bytes` more keep it within the limit.
  // Every caller books the next free slot, so parallel parts share one limit.
  async _pace(kind, bytes, job) {
    const rate = this.limits()[kind] * 1024;
    if (!rate) return;
    if (!this.pace) this.pace = { up: 0, down: 0 };
    const now = Date.now();
    const start = Math.max(now, this.pace[kind]);
    this.pace[kind] = start + (bytes / rate) * 1000;
    let wait = start - now;
    while (wait > 0) {
      if (job && (job.cancelled || job.pausing)) return;
      const step = Math.min(wait, 250);
      await sleep(step);
      wait -= step;
      if (!this.limits()[kind]) return; // the limit was switched off meanwhile
    }
  }

  // A download's progress callback that also keeps it within the limit.
  _paced(job, report) {
    let last = 0;
    return async (got, total) => {
      report(got, total);
      const n = Number(got);
      const more = n - last;
      last = n;
      if (more > 0) await this._pace('down', more, job);
    };
  }

  // ---------- encryption settings ----------

  encStatus() {
    const e = this.vault.get('enc') || {};
    return { on: !!(e.on && e.key), ready: !!e.key, used: this._encSample() !== null };
  }

  // Any encrypted file already in the drive. Its salt and check pin down the
  // one passphrase that opens the drive's encrypted files.
  _encSample() {
    for (const e of this.items.values()) if (e.type === 'file' && e.enc) return e.enc;
    return null;
  }

  // Makes the key from `passphrase` and turns encryption on. The salt comes
  // from the storage channel, so the same passphrase gives the same key on any
  // computer. If encrypted files exist, the passphrase must be theirs.
  setEncPassphrase(passphrase) {
    if (typeof passphrase !== 'string' || passphrase.length < 8) throw new Error('Use at least 8 characters.');
    const sample = this._encSample();
    const salt = sample
      ? sample.s
      : crypto.createHash('sha256').update('skystash-enc:' + this.vault.get('channelId')).digest().subarray(0, 16).toString('base64');
    const key = encKeyFrom(passphrase, Buffer.from(salt, 'base64'));
    const check = encCheck(key);
    if (sample && check !== sample.c) throw new Error('That is not the passphrase your encrypted files were made with.');
    this.vault.set({ enc: { on: true, salt, check, key: key.toString('base64') } });
  }

  setEncOn(on) {
    const e = this.vault.get('enc');
    if (!e || !e.key) throw new Error('Set an encryption passphrase first.');
    this.vault.set({ enc: { ...e, on: !!on } });
  }

  // The key for a file encrypted as `enc` says, or null if this computer does not have it.
  _encKeyFor(enc) {
    const e = this.vault.get('enc');
    if (!e || !e.key || e.salt !== enc.s || e.check !== enc.c) return null;
    return Buffer.from(e.key, 'base64');
  }

  // How a new upload will be encrypted, or null when encryption is off.
  _newEnc() {
    const e = this.vault.get('enc');
    if (!e || !e.on || !e.key) return null;
    return { s: e.salt, c: e.check, v: crypto.randomBytes(16).toString('base64') };
  }

  // ---------- transfers ----------

  // Local paths (files or whole folders) -> upload jobs under `folder`.
  enqueueUploads(paths, folder) {
    folder = normFolder(folder);
    const walk = (p, dest) => {
      let st;
      try {
        st = fs.statSync(p);
      } catch {
        return;
      }
      if (st.isDirectory()) {
        const sub = joinFolder(dest, path.basename(p));
        const names = fs.readdirSync(p);
        if (!names.length) this._enqueue({ kind: 'mkdir', name: path.basename(p), folder: sub });
        for (const n of names) walk(path.join(p, n), sub);
      } else if (st.isFile()) {
        this._enqueueFile(p, st, dest);
      }
    };
    for (const p of paths) walk(p, folder);
  }

  // One local file -> its upload job(s) under `dest`. `replaces` lists the
  // messages of an older copy, removed once the new one is safely stored.
  _enqueueFile(p, st, dest, replaces, extra = {}) {
    const base = path.basename(p);
    if (st.size > PART_LIMIT) {
      // Too big for one Telegram file: upload it as several pieces.
      const group = crypto.randomBytes(8).toString('hex');
      const count = Math.ceil(st.size / PART_LIMIT);
      for (let i = 0; i < count; i++) {
        const offset = i * PART_LIMIT;
        this._enqueue({
          kind: 'upload', src: p, fileName: base, name: `${base} (part ${i + 1} of ${count})`,
          folder: dest, size: Math.min(PART_LIMIT, st.size - offset), mtime: st.mtimeMs,
          partOffset: offset, group, partIndex: i, partCount: count, totalSize: st.size,
          enc: this._newEnc(), stamp: extra.stamp || null, archiveTo: extra.archiveTo || null,
          replaces: i === count - 1 ? replaces : null, // only after the last piece is in
        });
      }
    } else {
      this._enqueue({
        kind: 'upload', src: p, fileName: base, name: base, folder: dest, size: st.size, mtime: st.mtimeMs,
        partOffset: 0, enc: this._newEnc(), replaces, stamp: extra.stamp || null, archiveTo: extra.archiveTo || null,
      });
    }
  }

  // Saves a project folder under `destFolder`, keeping its structure. Files
  // already stored with the same size and modified time are left alone; a
  // changed file is uploaded and then takes the place of its old copy.
  // Dependency folders, .gitignore entries and .env files are left out.
  //
  // With `opts.history` (a folder), the old copy of a changed file is not
  // deleted: it is moved to <history>/<time of this save>/..., so the project
  // can be brought back as it was before this save. Moving costs nothing; it
  // only rewrites the file's label in Telegram.
  saveProject(srcDir, destFolder, opts = {}) {
    destFolder = normFolder(destFolder);
    const history = opts.history ? normFolder(opts.history) : null;
    const stamp = makeStamp(new Date());
    const root = path.resolve(srcDir);
    const ignored = projectIgnore(root);
    const found = [];
    const res = { queued: 0, unchanged: 0, ignored: 0, empty: 0, bytes: 0, replaced: 0, stamp };
    const walk = (dir, rel) => {
      for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
        if (ent.isSymbolicLink()) continue;
        const r = rel ? rel + '/' + ent.name : ent.name;
        const isDir = ent.isDirectory();
        if (ignored(r, isDir)) { res.ignored++; continue; }
        if (isDir) walk(path.join(dir, ent.name), r);
        else if (ent.isFile()) {
          const abs = path.join(dir, ent.name);
          let st;
          try { st = fs.statSync(abs); } catch { continue; }
          if (st.size === 0) { res.empty++; continue; }
          found.push({ abs, rel: r, st });
          if (found.length > PROJECT_FILE_LIMIT) {
            throw new Error(`This folder has more than ${PROJECT_FILE_LIMIT} files to save, which is too many to send to Telegram one by one. Add the generated or downloaded folders to .gitignore, or save a smaller folder.`);
          }
        }
      }
    };
    walk(root, '');

    const stored = new Map();
    for (const f of this._logical()) if (isInside(destFolder, f.folder)) stored.set(f.folder + '\n' + f.name, f);
    const waiting = new Set([this.current, ...this.queue].filter((j) => j && j.kind === 'upload').map((j) => j.folder + '\n' + j.src));
    for (const it of found) {
      const sub = path.posix.dirname(it.rel);
      const dest = sub === '.' ? destFolder : joinFolder(destFolder, sub);
      if (waiting.has(dest + '\n' + it.abs)) continue; // already on its way
      const old = stored.get(dest + '\n' + path.basename(it.abs));
      if (old) {
        const e = this.items.get(old.id);
        const same = old.complete !== false && old.size === it.st.size && e && e.mtime && Math.abs(e.mtime - it.st.mtimeMs) < 2;
        if (same) { res.unchanged++; continue; }
        res.replaced++;
      }
      const archiveTo = old && history ? (sub === '.' ? joinFolder(history, stamp) : joinFolder(joinFolder(history, stamp), sub)) : null;
      this._enqueueFile(it.abs, it.st, dest, old ? old.partIds : null, { stamp, archiveTo });
      res.queued++;
      res.bytes += it.st.size;
    }
    // Keep the last few versions only: the oldest ones make room for this one.
    if (history && res.replaced) {
      const old = this.projectVersions(history).slice(HISTORY_KEEP - 1);
      if (old.length) {
        const gone = new Set(old.map((v) => v.stamp));
        const ids = [];
        for (const e of this.items.values()) {
          if (e.type === 'file' && isInside(history, e.folder) && gone.has(e.folder.slice(history.length + 1).split('/')[0])) ids.push(e.id);
        }
        this._delete(ids).then(() => this.persist(), () => {});
      }
    }
    return res;
  }

  // The saved versions of a project, newest first: one per save that changed
  // something. Each holds the files as they were just before that save.
  projectVersions(history) {
    history = normFolder(history);
    const byStamp = new Map();
    for (const f of this._logical()) {
      if (!isInside(history, f.folder) || f.folder === history) continue;
      const stamp = f.folder.slice(history.length + 1).split('/')[0];
      byStamp.set(stamp, (byStamp.get(stamp) || 0) + 1);
    }
    return [...byStamp].map(([stamp, files]) => ({ stamp, files })).sort((a, b) => (a.stamp < b.stamp ? 1 : -1));
  }

  // The files that make up a project now, or (with `stamp`) as it was just
  // before the save made at that time. Each comes with its folder inside the project.
  projectFiles(folder, history, stamp) {
    folder = normFolder(folder);
    const now = this._logical().filter((f) => isInside(folder, f.folder));
    const rel = (f, base) => f.folder.slice(base.length + 1);
    if (!stamp) return now.map((f) => ({ f, dir: rel(f, folder) }));
    history = normFolder(history);
    // A file changed at or after that save: its earliest kept copy is what it was then.
    const then = new Map();
    for (const f of this._logical()) {
      if (!isInside(history, f.folder) || f.folder === history) continue;
      const inner = f.folder.slice(history.length + 1);
      const s = inner.split('/')[0];
      if (s < stamp) continue;
      const own = this.items.get(f.id);
      if (own && own.stamp && own.stamp >= stamp) continue; // did not exist yet
      const dir = inner.slice(s.length + 1);
      const key = dir + '\n' + f.name;
      if (!then.has(key) || s < then.get(key).s) then.set(key, { s, f, dir });
    }
    const out = [...then.values()].map(({ f, dir }) => ({ f, dir }));
    // A file not changed since: today's copy, unless it was first added later.
    for (const f of now) {
      const dir = rel(f, folder);
      if (then.has(dir + '\n' + f.name)) continue;
      const e = this.items.get(f.id);
      if (e && e.stamp && e.stamp >= stamp) continue;
      out.push({ f, dir });
    }
    return out;
  }

  // Downloads a project (or an older version of it) into `target`, keeping its folders.
  restoreProject(folder, history, stamp, target) {
    const files = this.projectFiles(folder, history, stamp);
    for (const { f, dir } of files) {
      this._enqueue(this._downloadJob(f, dir ? path.join(target, ...dir.split('/')) : target));
    }
    return { files: files.length, bytes: files.reduce((s, x) => s + x.f.size, 0) };
  }

  // Every project saved by an AI tool: /<tool>/<project>, with its history
  // in /<tool>/_history/<project>/<time>/...
  projects() {
    const map = new Map();
    for (const f of this._logical()) {
      const segs = f.folder.split('/').filter(Boolean);
      if (segs.length < 2) continue;
      const top = segs[0];
      const e = this.items.get(f.id);
      if (!AI_FOLDERS.has(top) && !(e && e.stamp)) continue;
      const old = segs[1] === HISTORY_DIR;
      const name = old ? segs[2] : segs[1];
      if (!name || (old && !segs[3])) continue;
      const key = top + '\n' + name;
      if (!map.has(key)) map.set(key, { top, name, folder: `/${top}/${name}`, history: `/${top}/${HISTORY_DIR}/${name}`, files: 0, size: 0, last: 0, versions: new Map() });
      const p = map.get(key);
      if (old) p.versions.set(segs[3], (p.versions.get(segs[3]) || 0) + 1);
      else { p.files++; p.size += f.size; p.last = Math.max(p.last, f.date || 0); }
    }
    return [...map.values()]
      .filter((p) => p.files > 0)
      .map((p) => ({ ...p, versions: [...p.versions].map(([stamp, files]) => ({ stamp, files })).sort((a, b) => (a.stamp < b.stamp ? 1 : -1)) }))
      .sort((a, b) => b.last - a.last);
  }

  _downloadJob(f, dest) {
    // A split file is one download job that fetches every piece and joins them.
    if (f.split) return { kind: 'download', name: f.name, parts: f.partIds, size: f.size, dest, incomplete: !f.complete };
    return { kind: 'download', name: f.name, id: f.id, size: f.size, dest };
  }

  enqueueDownloads(ids, destDir) {
    for (const id of ids) {
      const f = this._file(id);
      if (f) this._enqueue(this._downloadJob(f, destDir));
    }
  }

  // Downloads a folder, keeping its structure under destDir.
  enqueueFolderDownload(folder, destDir) {
    folder = normFolder(folder);
    const base = normFolder(path.posix.dirname(folder));
    for (const f of this._logical()) {
      if (isInside(folder, f.folder)) {
        const rel = f.folder.slice(base === '/' ? 1 : base.length + 1);
        this._enqueue(this._downloadJob(f, path.join(destDir, ...rel.split('/'))));
      }
    }
  }

  _enqueue(job) {
    job.tid = this.nextTransfer++;
    this.queue.push(job);
    this._report(job, 'queued', 0);
    if (job.kind === 'upload') this._saveUploads(true);
    this._pump();
  }

  _report(job, status, progress, error) {
    if (status !== 'active') job.speed = 0; // only a moving transfer has a speed
    this.emit('transfer', {
      tid: job.tid,
      kind: job.kind,
      name: job.name,
      size: job.size || 0,
      status,
      progress,
      error,
      speed: job.speed || 0,
    });
  }

  async _pump() {
    if (this.running) return;
    this.running = true;
    while (this.queue.length) {
      if (!this.client || !this.peer) {
        // Locked or signed out: unfinished uploads stay saved for next time.
        this.queue = [];
        this.paused = [];
        break;
      }
      const job = this.queue.shift();
      this.current = job;
      try {
        this._report(job, 'active', job.done && job.size ? (job.done * PART_SIZE) / job.size : 0);
        if (job.kind === 'upload') {
          // Offline right now: wait for the connection instead of failing.
          await this._persistently(job, this.client, () => 0, () => this._up());
          await this._upload(job);
        } else {
          await this._up();
          if (job.kind === 'download') await this._download(job);
          else if (job.kind === 'mkdir') await this._mkdir(job);
        }
        this._report(job, 'done', 1);
      } catch (err) {
        const code = err && err.message;
        if (code === 'INTERRUPTED') {
          // Locked or signed out mid-upload. The job stays saved in the
          // vault and comes back, at the part it reached, on the next unlock.
          this.current = null;
          continue;
        }
        if (code === 'PAUSED') {
          // The user paused it: keep how far it got and step aside for the next one.
          this.current = null;
          job.pausing = false;
          this.paused.push(job);
          this._report(job, 'paused', this._fraction(job));
          this._saveUploads(true);
          continue;
        }
        if (code === 'CANCELLED') {
          this.current = null;
          this._report(job, 'cancelled', 0);
          this._saveUploads(true);
          continue;
        }
        if (channelGone(err) && !job.retried) {
          job.retried = true;
          try {
            await this.recover();
            this.queue.unshift(job);
            continue;
          } catch {}
        }
        this._report(job, 'error', 0, friendly(err));
      }
      this.current = null;
      if (job.kind === 'upload') this._saveUploads(true);
      if (job.kind !== 'download') {
        this.persist();
        this.emit('changed', this.snapshot());
      }
    }
    this.running = false;
  }

  _throttled(job) {
    let last = 0;
    let lastBytes = 0;
    let lastT = Date.now();
    return (fraction) => {
      const now = Date.now();
      if (now - last > 200) {
        last = now;
        const bytes = Math.min(1, fraction) * (job.size || 0);
        const dt = (now - lastT) / 1000;
        if (dt > 0 && bytes >= lastBytes) {
          const inst = (bytes - lastBytes) / dt; // bytes per second since last tick
          job.speed = job.speed ? job.speed * 0.6 + inst * 0.4 : inst; // smoothed
        }
        lastBytes = bytes;
        lastT = now;
        this._report(job, 'active', Math.min(1, fraction));
      }
    };
  }

  async _mkdir(job) {
    if (this.snapshot().folders.includes(job.folder)) return;
    const msg = await this.client.sendMessage(this.peer, { message: JSON.stringify({ td: 1, d: job.folder }) });
    this.items.set(msg.id, { id: msg.id, type: 'folder', path: job.folder, date: Date.now() });
  }

  // Runs one Telegram call for an upload, and keeps trying while the
  // connection is down. Only a real refusal from Telegram ends it.
  async _persistently(job, client, progress, call) {
    for (;;) {
      if (job.cancelled) throw new Error('CANCELLED');
      if (job.pausing) throw new Error('PAUSED');
      if (this.client !== client) throw new Error('INTERRUPTED');
      try {
        const res = await withTimeout(call(), 120000);
        if (job.waiting) {
          job.waiting = false;
          this._report(job, 'active', progress());
        }
        return res;
      } catch (err) {
        if (isRefusal(err)) throw err;
        job.waiting = true;
        this._report(job, 'waiting', progress());
        await sleep(err && err.seconds ? err.seconds * 1000 : 3000);
      }
    }
  }

  // Sends a file in 512 KB parts and remembers how far it got, so a dropped
  // connection or a closed app continues from that part instead of the start.
  async _upload(job) {
    if (job.size === 0) throw new Error('Telegram cannot store empty files.');
    const client = this.client;
    const total = Math.ceil(job.size / PART_SIZE);
    const big = job.size > 10 * 1024 * 1024;
    if (!job.fileId) {
      job.fileId = bigInt.fromArray([...crypto.randomBytes(8)], 256).shiftRight(1).toString();
      job.done = 0;
    }
    const fileId = bigInt(job.fileId);
    const progress = () => job.done / total;
    const tick = this._throttled(job);
    const base = job.partOffset || 0; // where this piece starts in the source file
    const key = job.enc ? this._encKeyFor(job.enc) : null;
    if (job.enc && !key) throw new Error('This upload is encrypted. Enter your encryption passphrase in Settings, then add the file again.');
    const iv = job.enc ? Buffer.from(job.enc.v, 'base64') : null;

    const fd = await fs.promises.open(job.src, 'r');
    // After a pause and resume, workers left over from the earlier run must stop.
    const run = (job.run = (job.run || 0) + 1);
    try {
      let next = job.done;
      const finished = new Set();
      const worker = async () => {
        while (next < total) {
          if (job.run !== run) return;
          const i = next++;
          const len = Math.min(PART_SIZE, job.size - i * PART_SIZE);
          let bytes = Buffer.alloc(len);
          await fd.read(bytes, 0, len, base + i * PART_SIZE);
          if (key) bytes = cryptPart(key, iv, i * PART_SIZE, bytes);
          await this._pace('up', len, job);
          await this._persistently(job, client, progress, () =>
            client.invoke(
              big
                ? new Api.upload.SaveBigFilePart({ fileId, filePart: i, fileTotalParts: total, bytes })
                : new Api.upload.SaveFilePart({ fileId, filePart: i, bytes })
            )
          );
          if (this.client !== client) throw new Error('INTERRUPTED');
          finished.add(i);
          while (finished.has(job.done)) finished.delete(job.done++);
          this._saveUploads(false);
          if (!job.waiting) tick(progress());
        }
      };
      await Promise.all(Array.from({ length: Math.min(4, total) }, worker));
    } finally {
      await fd.close();
    }

    const logicalName = job.fileName || job.name;
    const tgName = job.group ? `${logicalName}.part${String(job.partIndex + 1).padStart(3, '0')}` : logicalName;
    const file = big
      ? new Api.InputFileBig({ id: fileId, parts: total, name: tgName })
      : new Api.InputFile({ id: fileId, parts: total, name: tgName, md5Checksum: '' });
    const meta = fileMeta(job, job.folder, logicalName);
    // No thumbnail for a piece of a split file (it would only show part of it),
    // nor for an encrypted file (it would show what the encryption hides).
    const thumb = job.group || job.enc ? null : await makeThumb(job.src);
    let msg;
    try {
      msg = await this._persistently(job, client, () => 1, () =>
        client.sendFile(this.peer, {
          file,
          caption: JSON.stringify(meta),
          forceDocument: true,
          thumb: thumb || undefined,
        })
      );
    } catch (err) {
      // Telegram only keeps unfinished parts for a while. If they have
      // expired, send the whole file again, once.
      const code = (err && err.errorMessage) || '';
      if (/FILE_PART|FILE_ID_INVALID|MD5_CHECKSUM/.test(code) && !job.restarted) {
        job.restarted = true;
        job.fileId = null;
        job.done = 0;
        return this._upload(job);
      }
      throw err;
    } finally {
      if (thumb) fs.rmSync(thumb, { force: true });
    }
    const e = this._entry(msg);
    if (e) this.items.set(e.id, e);
    if (job.replaces && job.replaces.length) {
      const old = job.replaces.filter((id) => id !== (e && e.id) && this.items.has(id));
      try {
        if (job.archiveTo) {
          // keep the old copy: move it into the project's history
          for (const id of old) {
            const o = this.items.get(id);
            await this._setText(id, fileMeta(o, job.archiveTo, o.name));
            o.folder = job.archiveTo;
          }
        } else {
          await this._delete(old);
        }
      } catch {} // the old copy staying behind is harmless; the next save retries
    }
  }

  // ---------- unfinished uploads ----------

  // Writes the uploads still to do into the vault, so they survive a restart.
  _saveUploads(now) {
    const write = () => {
      this.uploadsSavedAt = Date.now();
      if (!this.vault.unlocked) return;
      const list = [this.current, ...this.queue, ...this.paused]
        .filter((j) => j && j.kind === 'upload' && !j.cancelled)
        .map((j) => ({
          name: j.name, fileName: j.fileName, src: j.src, folder: j.folder, size: j.size, mtime: j.mtime,
          partOffset: j.partOffset || 0, group: j.group, partIndex: j.partIndex, partCount: j.partCount, totalSize: j.totalSize,
          fileId: j.fileId || null, done: j.done || 0, enc: j.enc || null, replaces: j.replaces || null,
          stamp: j.stamp || null, archiveTo: j.archiveTo || null,
          paused: this.paused.includes(j) || !!j.pausing,
        }));
      this.vault.set({ uploads: list });
    };
    if (now || Date.now() - (this.uploadsSavedAt || 0) > 2000) write();
  }

  // Called just before the app closes or locks: records exactly how far each
  // upload got, so it continues from that part next time.
  saveProgress() {
    this._saveUploads(true);
  }

  // Puts back the uploads that were unfinished when the app last closed.
  restoreUploads() {
    if (this.uploadsRestored) return;
    this.uploadsRestored = true;
    const saved = this.vault.get('uploads');
    this.paused = [];
    if (!Array.isArray(saved)) return;
    for (const u of saved) {
      let st;
      try {
        st = fs.statSync(u.src);
      } catch {
        continue; // the file was moved or deleted meanwhile
      }
      // A split piece reads a range of the source; compare against the whole file.
      const same = st.mtimeMs === u.mtime && (u.group ? true : st.size === u.size);
      const job = {
        kind: 'upload', name: u.name, fileName: u.fileName, src: u.src, folder: u.folder, size: u.size, mtime: st.mtimeMs,
        partOffset: u.partOffset || 0, group: u.group, partIndex: u.partIndex, partCount: u.partCount, totalSize: u.totalSize,
        // a file changed on disk starts over; an untouched one continues
        fileId: same ? u.fileId : null, done: same ? u.done : 0,
        // an untouched file keeps its counter; one that starts over gets a new one
        enc: u.enc ? (same ? u.enc : { ...u.enc, v: crypto.randomBytes(16).toString('base64') }) : null,
        replaces: Array.isArray(u.replaces) ? u.replaces : null,
        stamp: u.stamp || null, archiveTo: u.archiveTo || null,
      };
      if (u.paused) {
        // it was paused when the app closed: it stays paused
        job.tid = this.nextTransfer++;
        this.paused.push(job);
        this._report(job, 'paused', this._fraction(job));
      } else {
        this._enqueue(job);
      }
    }
  }

  // How much of an upload is already at Telegram (0..1).
  _fraction(job) {
    return job.kind === 'upload' && job.done && job.size ? Math.min(1, (job.done * PART_SIZE) / job.size) : 0;
  }

  // Pauses a transfer. A waiting one just steps out of the line. An upload
  // that is running stops after the parts already on their way, and keeps
  // what it sent. A running download cannot be paused.
  pauseTransfer(tid) {
    const queued = this.queue.find((j) => j.tid === tid);
    if (queued) {
      this.queue = this.queue.filter((j) => j !== queued);
      this.paused.push(queued);
      this._report(queued, 'paused', this._fraction(queued));
    } else if (this.current && this.current.tid === tid && this.current.kind === 'upload') {
      this.current.pausing = true;
    }
    this._saveUploads(true);
  }

  // Puts a paused transfer back at the front of the line.
  resumeTransfer(tid) {
    const job = this.paused.find((j) => j.tid === tid);
    if (!job) return;
    this.paused = this.paused.filter((j) => j !== job);
    job.pausing = false;
    this.queue.unshift(job);
    this._report(job, 'queued', this._fraction(job));
    this._saveUploads(true);
    this._pump();
  }

  cancelTransfer(tid) {
    const queued = this.queue.find((j) => j.tid === tid);
    if (queued) {
      this.queue = this.queue.filter((j) => j !== queued);
      this._report(queued, 'cancelled', 0);
    } else if (this.paused.some((j) => j.tid === tid)) {
      const job = this.paused.find((j) => j.tid === tid);
      this.paused = this.paused.filter((j) => j !== job);
      job.cancelled = true;
      this._report(job, 'cancelled', 0);
    } else if (this.current && this.current.tid === tid) {
      this.current.cancelled = true;
    }
    this._saveUploads(true);
  }

  // Fetches a stored file several parts at a time, which is much faster than
  // one part after another. If that way is refused, the plain way is used.
  async _fetch(msg, outFile, job, progress) {
    try {
      const t0 = Date.now();
      await this._fetchParallel(msg, outFile, job, progress);
      const secs = (Date.now() - t0) / 1000;
      const mb = Number(msg.document.size) / 1048576;
      if (mb > 5) console.log('[download] ' + mb.toFixed(0) + ' MB in ' + secs.toFixed(0) + ' s = ' + (mb / secs).toFixed(2) + ' MB/s');
    } catch (err) {
      const code = err && err.message;
      if (code === 'CANCELLED' || code === 'INTERRUPTED') throw err;
      console.log('[download] fast way not used:', (err && (err.errorMessage || err.message)) || err);
      await this.client.downloadMedia(msg, { outputFile: outFile, progressCallback: progress });
    }
  }

  // Extra connections to Telegram, used only for downloading. Many internet
  // lines give one connection little speed; several side by side add up
  // (measured: 0.15 MB/s on one, about 2 MB/s on eight).
  async _dlConnections(client, dc, want) {
    if (this._dlPool && this._dlPool.client !== client) this._dlClose();
    if (!this._dlPool) this._dlPool = { client, senders: [] };
    const pool = this._dlPool;
    clearTimeout(pool.timer);
    pool.senders = pool.senders.filter((x) => x && !x.userDisconnected);
    while (pool.senders.length < want) {
      try {
        const x = await withTimeout(client._connectSender(client._createExportedSender(dc), dc), 12000);
        client._initRequest.query = new Api.help.GetConfig();
        await withTimeout(x.send(new Api.InvokeWithLayer({ layer: LAYER, query: client._initRequest })), 12000);
        pool.senders.push(x);
      } catch (err) {
        break; // use the ones that did open
      }
    }
    return pool.senders.slice(0, want);
  }

  // The extra connections are kept for a short while, so the next file or the
  // next piece starts at once, then closed.
  _dlIdle() {
    const pool = this._dlPool;
    if (!pool) return;
    clearTimeout(pool.timer);
    pool.timer = setTimeout(() => this._dlClose(), 20000);
    if (pool.timer.unref) pool.timer.unref();
  }

  _dlClose() {
    const pool = this._dlPool;
    this._dlPool = null;
    if (!pool) return;
    clearTimeout(pool.timer);
    for (const x of pool.senders) Promise.resolve().then(() => x.disconnect()).catch(() => {});
  }

  async _fetchParallel(msg, outFile, job, progress) {
    const client = this.client;
    const doc = msg.document;
    const size = Number(doc.size);
    if (typeof client.invokeWithSender !== 'function' || !doc.id || !size) throw new Error('NO_PARALLEL');
    const location = new Api.InputDocumentFileLocation({ id: doc.id, accessHash: doc.accessHash, fileReference: doc.fileReference, thumbSize: '' });
    const total = Math.ceil(size / DL_PART);
    let dc = doc.dcId;
    const home = !!client.session && dc === client.session.dcId;
    // A lane is one connection; each lane asks for one part at a time.
    let lanes = [];
    if (home && size >= DL_MANY_FROM && typeof client._createExportedSender === 'function' && !process.env.SKYSTASH_DL_SINGLE) {
      const extra = await this._dlConnections(client, dc, Math.min(DL_CONNS, total));
      lanes = extra.map((x) => async () => x);
      if (lanes.length) lanes.push(async () => client._sender); // the main connection helps too
      if (DL_DEBUG) console.log('[download] using ' + lanes.length + ' connections');
    }
    if (!lanes.length) {
      if (typeof client.getSender !== 'function') throw new Error('NO_PARALLEL');
      // Asking for the connection every time also tells the library it is
      // still in use, so it does not reset it in the middle of the file.
      const lane = async () => (home && client._sender ? client._sender : client.getSender(dc));
      lanes = Array.from({ length: Math.min(DL_WORKERS, total) }, () => lane);
    }
    const part = async (i, lane) => {
      for (let tries = 0; ; tries++) {
        if (job.cancelled) throw new Error('CANCELLED');
        if (this.client !== client) throw new Error('INTERRUPTED');
        try {
          const sender = await lane();
          const res = await withTimeout(
            client.invokeWithSender(new Api.upload.GetFile({ location, offset: bigInt(i).multiply(DL_PART), limit: DL_PART, precise: true }), sender),
            60000
          );
          if (!res || !res.bytes) throw new Error('NO_BYTES');
          return res.bytes;
        } catch (err) {
          if (DL_DEBUG) console.log('[download] part ' + i + ' failed: ' + ((err && (err.errorMessage || err.message)) || err) + (err && err.seconds ? ' wait ' + err.seconds + ' s' : ''));
          if (err && err.newDc) { dc = err.newDc; continue; } // the file lives in another data centre
          if (err && err.seconds) { await sleep(err.seconds * 1000 + 500); if (tries < 30) continue; } // Telegram asked us to slow down
          if (isRefusal(err) || tries >= 8) throw err;
          await sleep(1500);
        }
      }
    };
    const fh = await fs.promises.open(outFile, 'w');
    try {
      let next = 0;
      let got = 0;
      const worker = async (lane) => {
        while (next < total) {
          const i = next++;
          const bytes = await part(i, lane);
          if (bytes.length !== Math.min(DL_PART, size - i * DL_PART)) throw new Error('SHORT_PART');
          await fh.write(bytes, 0, bytes.length, i * DL_PART);
          got += bytes.length;
          await progress(got, size);
        }
      };
      await Promise.all(lanes.slice(0, total).map(worker));
    } finally {
      await fh.close();
      this._dlIdle();
    }
  }

  async _download(job) {
    if (job.parts) return this._downloadSplit(job);
    const [msg] = await this.client.getMessages(this.peer, { ids: [job.id] });
    if (!msg || !msg.document) throw new Error('That file no longer exists.');
    fs.mkdirSync(job.dest, { recursive: true });
    const target = uniquePath(path.join(job.dest, safeName(job.name)));
    const tick = this._throttled(job);
    const dec = this._decipherFor(msg);
    // An encrypted file is fetched to a temporary name, then decrypted into place.
    const fetched = dec ? target + '.part' : target;
    try {
      await this._fetch(msg, fetched, job, this._paced(job, (got, total) => tick(Number(got) / Math.max(1, Number(total)))));
      if (dec) {
        await pipeline(fs.createReadStream(fetched), dec, fs.createWriteStream(target));
        fs.rmSync(fetched, { force: true });
      }
    } catch (err) {
      fs.rmSync(fetched, { force: true });
      fs.rmSync(target, { force: true });
      throw err;
    }
    job.saved = target;
  }

  // The stream that turns a downloaded file back into the original, or null
  // if it was not encrypted. Refuses early when this computer lacks the key.
  _decipherFor(msg) {
    const e = this._entry(msg);
    if (!e || !e.enc) return null;
    const key = this._encKeyFor(e.enc);
    if (!key) throw new Error('This file is encrypted. Enter your encryption passphrase in Settings to open it.');
    return crypto.createDecipheriv('aes-256-ctr', key, Buffer.from(e.enc.v, 'base64'));
  }

  // Downloads every piece of a split file and joins them, in order, into one
  // file that is byte-for-byte the original. The user never sees the pieces.
  async _downloadSplit(job) {
    if (job.incomplete) throw new Error('This file did not finish uploading, so it cannot be downloaded yet.');
    fs.mkdirSync(job.dest, { recursive: true });
    const target = uniquePath(path.join(job.dest, safeName(job.name)));
    const tmp = target + '.part';
    const tick = this._throttled(job);
    let doneBytes = 0;
    const out = fs.createWriteStream(tmp);
    try {
      for (const id of job.parts) {
        const [msg] = await this.client.getMessages(this.peer, { ids: [id] });
        if (!msg || !msg.document) throw new Error('A piece of this file is missing in Telegram.');
        const dec = this._decipherFor(msg); // each piece has its own counter
        const piece = path.join(os.tmpdir(), `td-dl-${crypto.randomBytes(8).toString('hex')}`);
        try {
          await this._fetch(msg, piece, job, this._paced(job, (got) => tick((doneBytes + Number(got)) / Math.max(1, job.size))));
          await new Promise((res, rej) => {
            const rs = fs.createReadStream(piece);
            const src = dec ? rs.pipe(dec) : rs;
            rs.on('error', rej);
            src.on('error', rej);
            src.on('end', res);
            src.pipe(out, { end: false });
          });
          doneBytes += Number(msg.document.size);
        } finally {
          fs.rmSync(piece, { force: true });
        }
      }
      await new Promise((res) => out.end(res));
      fs.renameSync(tmp, target);
    } catch (err) {
      out.destroy();
      fs.rmSync(tmp, { force: true });
      throw err;
    }
    job.saved = target;
  }
}

function safeName(name) {
  return name.replace(/[<>:"/\\|?*\x00-\x1f]/g, '_').replace(/[. ]+$/, '') || 'file';
}

function uniquePath(p) {
  if (!fs.existsSync(p)) return p;
  const { dir, name, ext } = path.parse(p);
  for (let i = 1; ; i++) {
    const candidate = path.join(dir, `${name} (${i})${ext}`);
    if (!fs.existsSync(candidate)) return candidate;
  }
}

module.exports = { HISTORY_DIR, TelegramDrive, friendly, channelGone, _project: { gitignoreRules, projectIgnore }, _enc: { encKeyFrom, encCheck, ctrAt, cryptPart, PART_SIZE } };
