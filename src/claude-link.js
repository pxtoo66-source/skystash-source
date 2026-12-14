// "Connect Claude": puts SkyStash into Claude Code's own settings, so the
// user never has to type a command. Claude Code (the terminal tool and the
// Code tab of the Claude desktop app) reads its MCP servers from
// ~/.claude.json. We let Claude's own program make the change when we can
// find it, and otherwise edit that file ourselves, keeping a backup.
'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');
const { execFile } = require('child_process');

const NAME = 'skystash';

function settingsFile() {
  return path.join(os.homedir(), '.claude.json');
}

// Looks for Claude Code's program in the usual places. Returns its path or null.
function findClaude() {
  const home = os.homedir();
  const local = process.env.LOCALAPPDATA || path.join(home, 'AppData', 'Local');
  const roaming = process.env.APPDATA || path.join(home, 'AppData', 'Roaming');
  const found = [];
  const add = (p) => {
    try {
      const st = fs.statSync(p);
      if (st.isFile()) found.push({ p, t: st.mtimeMs });
    } catch {}
  };
  for (const dir of String(process.env.PATH || '').split(path.delimiter)) if (dir) add(path.join(dir, 'claude.exe'));
  add(path.join(home, '.local', 'bin', 'claude.exe'));
  add(path.join(home, '.claude', 'local', 'claude.exe'));
  if (found.length) return found[0].p;
  // The desktop app keeps its own copy: <data>/.../claude-code/<version>/.../claude.exe
  const walk = (dir, depth, inside) => {
    if (depth < 0) return;
    let ents;
    try { ents = fs.readdirSync(dir, { withFileTypes: true }); } catch { return; }
    for (const e of ents) {
      const p = path.join(dir, e.name);
      if (e.isDirectory()) {
        if (inside || e.name === 'claude-code' || depth > 2) walk(p, depth - 1, inside || e.name === 'claude-code');
      } else if (inside && e.name.toLowerCase() === 'claude.exe') add(p);
    }
  };
  for (const base of [path.join(local, 'Claude-Data'), path.join(local, 'AnthropicClaude'), path.join(roaming, 'Claude')]) walk(base, 4, false);
  found.sort((a, b) => b.t - a.t); // the newest copy
  return found.length ? found[0].p : null;
}

function run(exe, args) {
  return new Promise((resolve) => {
    execFile(exe, args, { timeout: 30000, windowsHide: true }, (err) => resolve(!err));
  });
}

function readSettings() {
  return JSON.parse(fs.readFileSync(settingsFile(), 'utf8'));
}

// Changes Claude's settings file directly. A backup of the file as it was is
// kept beside it, and the new file is written whole, then swapped in.
function editSettings(change) {
  const file = settingsFile();
  let data;
  try {
    data = readSettings();
  } catch (err) {
    if (err && err.code === 'ENOENT') throw new Error('Claude Code was not found on this computer. Install Claude Code or the Claude desktop app, open it once, then try again.');
    throw new Error('Claude\'s settings file could not be read, so nothing was changed.');
  }
  fs.copyFileSync(file, file + '.skystash-backup');
  change(data);
  const tmp = file + '.skystash-tmp';
  fs.writeFileSync(tmp, JSON.stringify(data, null, 2));
  fs.renameSync(tmp, file);
}

// Is there anything of Claude Code on this computer to connect to?
function installed() {
  return fs.existsSync(settingsFile()) || !!findClaude();
}

// Is SkyStash in Claude's settings, pointing at `url`?
function linked(url) {
  try {
    const s = (readSettings().mcpServers || {})[NAME];
    return !!(s && s.url === url);
  } catch {
    return false;
  }
}

function hasToken(url, token) {
  try {
    const s = (readSettings().mcpServers || {})[NAME];
    return !!(s && s.url === url && s.headers && s.headers.Authorization === 'Bearer ' + token);
  } catch {
    return false;
  }
}

async function link(url, token) {
  const exe = findClaude();
  if (exe) {
    await run(exe, ['mcp', 'remove', NAME, '-s', 'user']);
    await run(exe, ['mcp', 'add', '--transport', 'http', '--scope', 'user', NAME, url, '--header', 'Authorization: Bearer ' + token]);
  }
  if (!hasToken(url, token)) {
    editSettings((data) => {
      data.mcpServers = data.mcpServers || {};
      data.mcpServers[NAME] = { type: 'http', url, headers: { Authorization: 'Bearer ' + token } };
    });
  }
  if (!hasToken(url, token)) throw new Error('Claude\'s settings could not be changed.');
}

async function unlink() {
  const exe = findClaude();
  if (exe) await run(exe, ['mcp', 'remove', NAME, '-s', 'user']);
  let still = false;
  try { still = !!(readSettings().mcpServers || {})[NAME]; } catch {}
  if (still) editSettings((data) => { delete data.mcpServers[NAME]; });
}

module.exports = { installed, linked, link, unlink, findClaude, settingsFile };
