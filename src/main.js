const { app, BrowserWindow, ipcMain, dialog, shell } = require('electron');
const https = require('https');
const fs = require('fs');
const path = require('path');
const crypto = require('crypto');
const { Vault } = require('./vault');
const { TelegramDrive, friendly, channelGone } = require('./tg');
const config = require('./config');
const whatsNew = require('./whatsnew');

// The app was first called TeleDrive: bring its saved login over, once.
try {
  const oldVault = path.join(app.getPath('appData'), 'TeleDrive', 'vault.json');
  const newVault = path.join(app.getPath('userData'), 'vault.json');
  if (!fs.existsSync(newVault) && fs.existsSync(oldVault)) {
    fs.mkdirSync(path.dirname(newVault), { recursive: true });
    fs.copyFileSync(oldVault, newVault);
  }
} catch {}

// The owner is the one phone number the app was built for. Only that account
// sees the API-key editor. The number itself is not stored, only its hash.
function isOwner() {
  const want = config.OWNER_PHONE_HASH;
  const me = vault && vault.get('me');
  if (!want || !me || !me.phone) return false;
  const digits = String(me.phone).replace(/\D/g, '');
  return crypto.createHash('sha256').update(digits).digest('hex') === want;
}

let win = null;
let vault = null;
let drive = null;

function emit(channel, payload) {
  if (win && !win.isDestroyed()) win.webContents.send('event', channel, payload);
}

function stage() {
  if (!vault.exists()) return 'create';
  if (!vault.unlocked) return 'locked';
  if (!vault.get('apiId') || !vault.get('apiHash')) return 'keys';
  if (!drive.peer) return 'login';
  return 'drive';
}

async function state(extra) {
  const s = { stage: stage(), ...extra };
  // Owner info rides along at the login screen too, so a mistyped replacement
  // key can be corrected there instead of locking the owner out.
  s.owner = isOwner();
  s.apiId = (vault && vault.get('apiId')) || null;
  if (s.stage === 'drive') {
    s.drive = drive.snapshot(); // the saved list, shown while Telegram connects
    s.me = vault.get('me') || null;
    // Once per version: what changed, for the page to show.
    const version = app.getVersion();
    if (vault.get('seenVersion') !== version) {
      vault.set({ seenVersion: version });
      if (whatsNew[version]) s.news = { version, items: whatsNew[version] };
    }
    if (!s.me) {
      // First run only: afterwards the name comes from the vault instantly.
      drive.me().then((me) => { emit('me', me); emit('owner', { owner: isOwner() }); }).catch(() => {});
    }
  }
  return s;
}

function applyBakedKeys() {
  if (config.API_ID && config.API_HASH && !vault.get('apiId')) {
    vault.set({ apiId: config.API_ID, apiHash: config.API_HASH });
  }
}

// Fetch a small JSON file over https with a short timeout. Any failure (no
// internet, missing file, bad JSON) resolves to null so the app falls back to
// the key built in. Never throws.
function fetchText(url, timeoutMs) {
  return new Promise((resolve) => {
    let done = false;
    const finish = (v) => { if (!done) { done = true; resolve(v); } };
    try {
      const req = https.get(url, { timeout: timeoutMs, headers: { 'User-Agent': 'SkyStash' } }, (res) => {
        if (res.statusCode !== 200) { res.resume(); return finish(null); }
        let body = '';
        res.setEncoding('utf8');
        res.on('data', (c) => { body += c; if (body.length > 65536) req.destroy(); });
        res.on('end', () => finish(body.trim()));
      });
      req.on('timeout', () => { req.destroy(); finish(null); });
      req.on('error', () => finish(null));
    } catch { finish(null); }
  });
}

// Turn one scrambled line from the key file back into { apiId, apiHash }.
// Returns null on anything unexpected, so a bad or tampered line is ignored.
function unscrambleKey(line) {
  try {
    const mask = Buffer.from(config.KEY_SCRAMBLE || '', 'base64');
    if (!mask.length || !line) return null;
    const mixed = Buffer.from(line, 'base64');
    const plain = Buffer.from(mixed.map((b, i) => b ^ mask[i % mask.length] ^ ((i * 37 + 11) & 255)));
    return JSON.parse(plain.toString('utf8'));
  } catch { return null; }
}

// Check the owner's online key file. It holds one scrambled line; unscramble it
// to the real key. If that key differs from the one stored, switch to it and
// clear the session so the next sign-in uses the new key. If the file is
// unreachable, unreadable, or matches, nothing changes.
async function syncRemoteKeys() {
  if (!config.KEY_URL) return;
  const raw = await fetchText(config.KEY_URL, 5000);
  const data = unscrambleKey(raw);
  if (!data || !data.apiId || !data.apiHash) return;
  const id = Number(data.apiId);
  const hash = String(data.apiHash);
  if (!id || !/^[a-f0-9]{32}$/i.test(hash)) return;
  if (id === Number(vault.get('apiId')) && hash === vault.get('apiHash')) return;
  await drive.disconnect();
  vault.set({ apiId: id, apiHash: hash, session: '' });
}

async function afterUnlock() {
  applyBakedKeys();
  await syncRemoteKeys();
  if (stage() !== 'login') return state();
  try {
    await drive.resume();
    return state();
  } catch (err) {
    await drive.disconnect();
    return state({ error: 'Could not reach Telegram: ' + friendly(err) });
  }
}

// Every handler answers { ok, ...result } or { ok: false, error }.
function handle(name, fn) {
  ipcMain.handle(name, async (_e, ...args) => {
    try {
      const result = await fn(...args);
      return { ok: true, ...(result || {}) };
    } catch (err) {
      return { ok: false, error: friendly(err) };
    }
  });
}

function registerIpc() {
  handle('state', () => state());

  handle('vault:create', async (password) => {
    if (vault.exists()) throw new Error('A password is already set.');
    if (typeof password !== 'string' || password.length < 6) {
      throw new Error('Use at least 6 characters.');
    }
    vault.create(password);
    return afterUnlock();
  });

  handle('vault:unlock', async (password) => {
    if (!vault.unlock(String(password))) throw new Error('Wrong password.');
    return afterUnlock();
  });

  handle('vault:change', async (oldPassword, newPassword) => {
    if (typeof newPassword !== 'string' || newPassword.length < 6) {
      throw new Error('Use at least 6 characters.');
    }
    if (!vault.changePassword(String(oldPassword), newPassword)) throw new Error('Wrong current password.');
  });

  handle('vault:lock', async () => {
    drive.saveProgress();
    await drive.disconnect();
    vault.lock();
    return state();
  });

  // Forgotten password: wipe this device. Files stay safe in Telegram.
  handle('vault:reset', async () => {
    await drive.disconnect();
    vault.destroy();
    return state();
  });

  handle('keys:set', async (apiId, apiHash) => {
    const id = Number(String(apiId).trim());
    const hash = String(apiHash).trim();
    if (!Number.isInteger(id) || id <= 0) throw new Error('The API ID is a number.');
    if (!/^[0-9a-f]{32}$/i.test(hash)) throw new Error('The API hash is 32 letters and digits.');
    vault.set({ apiId: id, apiHash: hash });
    return state();
  });

  // Owner only: swap in a different API key. Needs a fresh sign-in, so the
  // saved session is cleared and the app returns to the phone screen.
  handle('keys:replace', async (apiId, apiHash) => {
    if (!isOwner()) throw new Error('Only the app owner can change the API keys.');
    const id = Number(String(apiId).trim());
    const hash = String(apiHash).trim();
    if (!Number.isInteger(id) || id <= 0) throw new Error('The API ID is a number.');
    if (!/^[0-9a-f]{32}$/i.test(hash)) throw new Error('The API hash is 32 letters and digits.');
    // Keep `me` (so the owner stays recognised) and the channel; only the
    // session must go, because it belongs to the old key.
    await drive.disconnect();
    vault.set({ apiId: id, apiHash: hash, session: '' });
    return state();
  });

  handle('login:start', async (phone) => {
    const res = await drive.login(String(phone).trim());
    if (!res.ok && res.error) throw new Error(res.error);
    return state();
  });
  handle('login:provide', async (value) => drive.provide(value));
  handle('login:cancel', async () => {
    await drive.disconnect();
    return state();
  });
  handle('logout', async () => {
    await drive.logout();
    return state();
  });

  // If the storage channel was deleted in Telegram, make a new one and retry.
  const healing = (fn) => async (...args) => {
    try {
      await drive._up(); // the connection comes up in the background after unlock
      const res = await fn(...args);
      drive.persist();
      return res;
    } catch (err) {
      const code = (err && (err.errorMessage || err.message)) || '';
      if (/AUTH_KEY_UNREGISTERED|SESSION_REVOKED|USER_DEACTIVATED/.test(code)) {
        // Signed out from another device: back to the sign-in screen.
        vault.set({ session: '', me: null, index: null });
        await drive.disconnect();
        return state({ error: 'You were signed out of Telegram. Sign in again.' });
      }
      if (!channelGone(err)) throw err;
      await drive.recover();
      const res = await fn(...args);
      drive.persist();
      return res;
    }
  };
  // Optional encryption of files before upload (see tg.js).
  handle('enc:set', async (passphrase) => {
    drive.setEncPassphrase(passphrase);
    return { drive: drive.snapshot() };
  });
  handle('enc:on', async (on) => {
    drive.setEncOn(on);
    return { drive: drive.snapshot() };
  });

  handle('drive:refresh', healing(async () => ({ drive: await drive.refresh() })));
  handle('drive:mkdir', healing(async (parent, name) => ({ drive: await drive.createFolder(parent, name) })));
  handle('drive:moveFolder', healing(async (from, to) => ({ drive: await drive.moveFolder(from, to) })));
  handle('drive:deleteFolder', healing(async (folder) => ({ drive: await drive.deleteFolder(folder) })));
  handle('drive:deleteFiles', healing(async (ids) => ({ drive: await drive.deleteFiles(ids) })));
  handle('drive:updateFile', healing(async (id, change) => ({ drive: await drive.updateFile(id, change) })));

  handle('drive:thumb', async (id) => ({ data: await drive.thumbnail(Number(id)) }));

  handle('upload:pick', async (folder) => {
    const res = await dialog.showOpenDialog(win, {
      title: 'Upload to SkyStash',
      properties: ['openFile', 'multiSelections'],
    });
    if (!res.canceled) drive.enqueueUploads(res.filePaths, folder);
  });
  handle('upload:paths', async (paths, folder) => {
    drive.enqueueUploads(paths.filter((p) => typeof p === 'string' && p), folder);
  });

  handle('transfer:cancel', async (tid) => {
    drive.cancelTransfer(Number(tid));
  });

  const pickDir = async () => {
    const res = await dialog.showOpenDialog(win, {
      title: 'Save to',
      defaultPath: app.getPath('downloads'),
      properties: ['openDirectory', 'createDirectory'],
    });
    return res.canceled ? null : res.filePaths[0];
  };
  handle('download:files', async (ids) => {
    const dir = await pickDir();
    if (dir) drive.enqueueDownloads(ids, dir);
    return { dir };
  });
  handle('download:folder', async (folder) => {
    const dir = await pickDir();
    if (dir) drive.enqueueFolderDownload(folder, dir);
    return { dir };
  });
}

// The lock and sign-in screens get a small fixed window; the drive gets the
// big resizable one. The page says which it is showing ('window:mode').
const SMALL = { width: 420, height: 540 };
const BIG = { width: 1120, height: 720, minWidth: 760, minHeight: 520 };
let windowMode = 'small';
let bigSize = null; // the size the user last gave the big window

function setWindowMode(mode) {
  if (!win || win.isDestroyed() || mode === windowMode) return;
  if (mode !== 'small' && mode !== 'big') return;
  windowMode = mode;
  win.setResizable(true); // a fixed window ignores setSize on Windows
  if (mode === 'big') {
    const [w, h] = bigSize || [BIG.width, BIG.height];
    win.setSize(w, h);
    win.setMinimumSize(BIG.minWidth, BIG.minHeight);
    win.setMaximizable(true);
  } else {
    if (win.isFullScreen()) win.setFullScreen(false);
    if (win.isMaximized()) win.unmaximize();
    else bigSize = win.getSize();
    win.setMinimumSize(SMALL.width, SMALL.height);
    win.setSize(SMALL.width, SMALL.height);
    win.setMaximizable(false);
    win.setResizable(false);
  }
  win.center();
}

function createWindow() {
  windowMode = 'small';
  win = new BrowserWindow({
    width: SMALL.width,
    height: SMALL.height,
    resizable: false,
    maximizable: false,
    backgroundColor: '#121216',
    autoHideMenuBar: true,
    title: `SkyStash ${app.getVersion()}`,
    icon: path.join(__dirname, 'icon.png'),
    webPreferences: {
      preload: path.join(__dirname, 'preload.js'),
      contextIsolation: true,
      nodeIntegration: false,
    },
  });
  win.setMenu(null);
  // Keep the version in the title bar instead of the page's own title.
  win.on('page-title-updated', (e) => e.preventDefault());
  win.loadFile(path.join(__dirname, 'ui', 'index.html'));
  win.webContents.setWindowOpenHandler(({ url }) => {
    if (url.startsWith('https://')) shell.openExternal(url);
    return { action: 'deny' };
  });
  win.webContents.on('will-navigate', (e) => e.preventDefault());
}

// Look for a newer release (see "publish" in package.json) when the app
// starts. If there is one, the window shows a progress bar while it downloads,
// then the app installs it silently and reopens: nothing to click. Only an
// installed copy updates, and any failure (offline, no release yet) just lets
// the app carry on as it is.
function checkForUpdates() {
  if (!app.isPackaged) {
    // Development only: SKYSTASH_FAKE_UPDATE=1 plays the progress bar without updating.
    if (process.env.SKYSTASH_FAKE_UPDATE) {
      let percent = 0;
      const t = setInterval(() => {
        percent += 4;
        if (percent < 100) return emit('update', { state: 'downloading', version: '9.9.9', percent });
        clearInterval(t);
        emit('update', { state: 'installing', version: '9.9.9', percent: 100 });
        setTimeout(() => emit('update', { state: 'none' }), 2500);
      }, 200);
    }
    return;
  }
  try {
    const { autoUpdater } = require('electron-updater');
    let version = '';
    autoUpdater.on('error', () => emit('update', { state: 'none' }));
    autoUpdater.on('update-available', (info) => {
      version = info.version;
      emit('update', { state: 'downloading', version, percent: 0 });
    });
    autoUpdater.on('download-progress', (p) => {
      emit('update', { state: 'downloading', version, percent: Math.floor(p.percent) });
    });
    autoUpdater.on('update-downloaded', (info) => {
      emit('update', { state: 'installing', version: info.version, percent: 100 });
      // Silent install, then reopen the app. The short wait lets the bar reach the end.
      setTimeout(() => autoUpdater.quitAndInstall(true, true), 900);
    });
    autoUpdater.checkForUpdates().catch(() => {});
  } catch { /* updater unavailable: carry on without it */ }
}

app.whenReady().then(() => {
  ipcMain.handle('window:mode', (_e, mode) => setWindowMode(mode));
  vault = new Vault(path.join(app.getPath('userData'), 'vault.json'));
  drive = new TelegramDrive({ vault, emit });
  registerIpc();
  createWindow();
  // Wait for the page, so it is there to show the progress bar.
  win.webContents.once('did-finish-load', checkForUpdates);
});

app.on('window-all-closed', async () => {
  if (drive) {
    drive.saveProgress();
    await drive.disconnect();
  }
  app.quit();
});
