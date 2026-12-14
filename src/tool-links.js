// One-click links for AI tools that keep their MCP servers in a plain JSON
// file (Cursor, VS Code), and the "save when you finish" rule for Claude.
// Every change keeps a backup of the file as it was, and a file that cannot
// be read is left exactly as it is.
'use strict';

const fs = require('fs');
const os = require('os');
const path = require('path');

const NAME = 'skystash';
const roaming = () => process.env.APPDATA || path.join(os.homedir(), 'AppData', 'Roaming');

function readJson(file) {
  let text;
  try {
    text = fs.readFileSync(file, 'utf8');
  } catch (err) {
    if (err && err.code === 'ENOENT') return null;
    throw new Error('The settings file could not be read, so nothing was changed: ' + file);
  }
  if (!text.trim()) return {};
  try {
    const data = JSON.parse(text.replace(/^﻿/, ''));
    if (!data || typeof data !== 'object' || Array.isArray(data)) throw new Error('not an object');
    return data;
  } catch {
    throw new Error('The settings file has something SkyStash cannot read (comments, maybe), so nothing was changed: ' + file);
  }
}

function writeJson(file, data) {
  if (fs.existsSync(file)) fs.copyFileSync(file, file + '.skystash-backup');
  const tmp = file + '.skystash-tmp';
  fs.writeFileSync(tmp, JSON.stringify(data, null, 2) + '\n');
  fs.renameSync(tmp, file);
}

// A tool whose servers live under data[key][NAME] in `file()`; it counts as
// installed when the folder of that file exists.
function jsonTool(file, key, entry) {
  const get = () => {
    try {
      const d = readJson(file());
      return (d && d[key] && d[key][NAME]) || null;
    } catch {
      return null;
    }
  };
  return {
    installed: () => fs.existsSync(path.dirname(file())),
    linked: (url) => { const s = get(); return !!(s && s.url === url); },
    async link(url, token) {
      if (!fs.existsSync(path.dirname(file()))) throw new Error('That tool was not found on this computer. Install it, open it once, then try again.');
      const data = readJson(file()) || {};
      if (data[key] === undefined) data[key] = {};
      if (!data[key] || typeof data[key] !== 'object') throw new Error('The settings file has an unexpected shape, so nothing was changed: ' + file());
      data[key][NAME] = entry(url, token);
      writeJson(file(), data);
    },
    async unlink() {
      let data;
      try { data = readJson(file()); } catch { return; }
      if (!data || !data[key] || !data[key][NAME]) return;
      delete data[key][NAME];
      writeJson(file(), data);
    },
  };
}

const cursor = jsonTool(
  () => path.join(os.homedir(), '.cursor', 'mcp.json'),
  'mcpServers',
  (url, token) => ({ url, headers: { Authorization: 'Bearer ' + token } }),
);

const vscode = jsonTool(
  () => path.join(roaming(), 'Code', 'User', 'mcp.json'),
  'servers',
  (url, token) => ({ type: 'http', url, headers: { Authorization: 'Bearer ' + token } }),
);

// ---------- the "save when you finish" rule ----------

const RULE_TEXT =
  'When you finish a piece of work in a project, save the project to SkyStash with the save_project tool ' +
  '(give it the full path of the project folder). If SkyStash does not answer, say so in one line and carry on.';
const START = '<!-- skystash-rule:start -->';
const END = '<!-- skystash-rule:end -->';
const ruleFile = () => path.join(os.homedir(), '.claude', 'CLAUDE.md');

const rule = {
  text: RULE_TEXT,
  found: () => fs.existsSync(path.dirname(ruleFile())),
  on() {
    try {
      const t = fs.readFileSync(ruleFile(), 'utf8');
      return t.includes(START) && t.includes(END);
    } catch {
      return false;
    }
  },
  set(on) {
    const file = ruleFile();
    if (!fs.existsSync(path.dirname(file))) throw new Error('Claude Code was not found on this computer.');
    let text = '';
    try {
      text = fs.readFileSync(file, 'utf8');
    } catch (err) {
      if (!err || err.code !== 'ENOENT') throw new Error('Claude\'s instructions file could not be read, so nothing was changed.');
    }
    if (text) fs.copyFileSync(file, file + '.skystash-backup');
    // Take out any earlier copy of the rule, then add it back if wanted.
    const a = text.indexOf(START);
    const b = text.indexOf(END);
    if (a !== -1 && b > a) text = (text.slice(0, a).replace(/\s+$/, '') + '\n' + text.slice(b + END.length).replace(/^\s+/, '')).trim();
    if (on) text = (text.trim() ? text.trim() + '\n\n' : '') + `${START}\n## SkyStash backup\n${RULE_TEXT}\n${END}`;
    const tmp = file + '.skystash-tmp';
    fs.writeFileSync(tmp, text ? text.replace(/\s+$/, '') + '\n' : '');
    fs.renameSync(tmp, file);
  },
};

module.exports = { cursor, vscode, rule };
