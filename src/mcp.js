// The AI connector: lets an AI coding tool on this computer (Claude Code,
// Cursor, ...) save and fetch projects through SkyStash, using the Model
// Context Protocol (MCP) over local HTTP.
//
// Safety rules:
//  - it listens on 127.0.0.1 only, never on the network
//  - every request needs a secret token. A tool gets one either by the user
//    pasting it, or by asking (OAuth): SkyStash then shows an Allow / Deny box
//    in its own window, and only Allow hands a token over
//  - it runs only while the app is unlocked and signed in, and only if the
//    user switched it on
//  - the tools can save, list and fetch. Nothing here deletes a project.
'use strict';

const http = require('http');
const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const { HISTORY_DIR } = require('./tg');

const PORT = 47615;
const BASE = `http://127.0.0.1:${PORT}`;
const sha256 = (s) => crypto.createHash('sha256').update(s).digest();
const randomId = (n) => crypto.randomBytes(n).toString('base64url');

// Where a tool may be sent back to after the user answers: this computer
// only (a loopback address), or the tool's own app link such as cursor://.
function safeRedirect(uri) {
  try {
    const u = new URL(uri);
    if (u.protocol === 'http:') return ['127.0.0.1', 'localhost', '[::1]'].includes(u.hostname);
    return u.protocol !== 'https:' && u.protocol !== 'javascript:' && u.protocol !== 'data:' && u.protocol !== 'file:';
  } catch {
    return false;
  }
}
const VERSIONS = ['2025-06-18', '2025-03-26', '2024-11-05'];

const TOOLS = [
  {
    name: 'save_project',
    description:
      'Save a project folder from this computer into the user\'s SkyStash drive (their own Telegram storage). ' +
      'Files are uploaded as they are, keeping the folder structure. Saving the same project again only uploads new and changed files, ' +
      'and the old copies of changed files are kept as a version (the last 5 saves), see list_project_versions. ' +
      'Dependency folders (node_modules, .git, virtual environments), anything in the project\'s .gitignore and .env files are left out. ' +
      'Uploads continue in the background after this returns; use transfer_status to follow them.',
    inputSchema: {
      type: 'object',
      properties: {
        path: { type: 'string', description: 'Absolute path of the project folder on this computer.' },
        name: { type: 'string', description: 'Project name to store it under. Defaults to the folder\'s own name.' },
      },
      required: ['path'],
    },
  },
  {
    name: 'list_projects',
    description: 'List the projects saved in SkyStash by this AI tool, with file counts and sizes.',
    inputSchema: { type: 'object', properties: {} },
  },
  {
    name: 'list_project_files',
    description: 'List the files stored for one saved project.',
    inputSchema: {
      type: 'object',
      properties: { project: { type: 'string', description: 'Project name, as shown by list_projects.' } },
      required: ['project'],
    },
  },
  {
    name: 'list_project_versions',
    description: 'List the older versions kept for a saved project. Each one is the project as it was just before a save that changed files.',
    inputSchema: {
      type: 'object',
      properties: { project: { type: 'string', description: 'Project name, as shown by list_projects.' } },
      required: ['project'],
    },
  },
  {
    name: 'restore_project',
    description:
      'Download a saved project from SkyStash into a folder on this computer. It is written to <destination>/<project>, ' +
      'which must not already contain files, so nothing is overwritten. Downloads continue in the background; use transfer_status.',
    inputSchema: {
      type: 'object',
      properties: {
        project: { type: 'string', description: 'Project name, as shown by list_projects.' },
        destination: { type: 'string', description: 'Absolute path of an existing folder to restore into.' },
        version: { type: 'string', description: 'Optional: a version from list_project_versions, to get the project as it was before that save. Leave out for the latest.' },
      },
      required: ['project', 'destination'],
    },
  },
  {
    name: 'transfer_status',
    description: 'How many uploads and downloads SkyStash still has to do, and what it is working on now.',
    inputSchema: { type: 'object', properties: {} },
  },
];

// "claude-code" -> "Claude": the top folder a tool's projects are kept in.
function folderForClient(name) {
  const n = String(name || '').toLowerCase();
  if (n.includes('claude')) return 'Claude';
  if (n.includes('cursor')) return 'Cursor';
  if (n.includes('codex') || n.includes('openai') || n.includes('chatgpt')) return 'ChatGPT';
  if (n.includes('gemini')) return 'Gemini';
  if (n.includes('vscode') || n.includes('vs code') || n.includes('visual studio')) return 'VS Code';
  if (n.includes('copilot')) return 'Copilot';
  if (n.includes('windsurf')) return 'Windsurf';
  const clean = String(name || '').replace(/[^A-Za-z0-9 _-]/g, ' ').trim().split(/\s+/)[0] || '';
  return clean ? clean[0].toUpperCase() + clean.slice(1, 24) : 'AI';
}

function cleanName(name) {
  return String(name || '').replace(/[\\/<>:"|?*\x00-\x1f]/g, ' ').replace(/\s+/g, ' ').trim().replace(/^\.+$/, '');
}

function fmtSize(n) {
  if (n < 1024) return n + ' B';
  const units = ['KB', 'MB', 'GB', 'TB'];
  let i = -1;
  do { n /= 1024; i++; } while (n >= 1024 && i < units.length - 1);
  return n.toFixed(n < 10 ? 1 : 0) + ' ' + units[i];
}

class McpBridge {
  constructor({ drive, vault, version, confirm }) {
    this.drive = drive;
    this.vault = vault;
    this.confirm = confirm || (async () => false); // asks the user: Allow this tool?
    this.codes = new Map(); // one-time codes waiting to be swapped for a token
    this.asking = false;
    this.version = version || '0.0.0';
    this.server = null;
    this.error = '';
    this.sessions = new Map(); // session id -> top folder name
  }

  _saved() {
    return (this.vault.unlocked && this.vault.get('mcp')) || {};
  }

  // What the Settings screen shows.
  info() {
    const m = this._saved();
    const url = `http://127.0.0.1:${PORT}/mcp`;
    return {
      on: !!m.on,
      running: !!this.server,
      error: this.error,
      url,
      token: m.token || '',
      command: `claude mcp add --transport http skystash ${url}`,
      tokenCommand: m.token ? `claude mcp add --transport http skystash ${url} --header "Authorization: Bearer ${m.token}"` : '',
      linked: (m.grants || []).map((g) => ({ name: g.name, at: g.at })),
    };
  }

  setOn(on) {
    const m = this._saved();
    const token = m.token || crypto.randomBytes(24).toString('base64url');
    this.vault.set({ mcp: { ...m, on: !!on, token } });
  }

  // The user linked a tool from inside the app: make its token directly.
  // An older link under the same name is replaced.
  grant(name) {
    const token = randomId(32);
    const m = this._saved();
    const grants = [...(m.grants || []).filter((g) => g.name !== name), { hash: sha256(token).toString('hex'), name, at: Date.now() }].slice(-20);
    this.vault.set({ mcp: { ...m, grants } });
    return token;
  }

  // Forgets one linked tool (by its name, or by when it was linked).
  revoke(nameOrAt) {
    const m = this._saved();
    const gone = (m.grants || []).filter((g) => g.name === nameOrAt || g.at === nameOrAt);
    this.vault.set({ mcp: { ...m, grants: (m.grants || []).filter((g) => !gone.includes(g)) } });
    this.sessions.clear();
    return gone.map((g) => g.name);
  }

  // Unlinks everything: a new token, and every tool that was allowed is
  // forgotten. Each one has to be linked again.
  newToken() {
    const m = this._saved();
    this.vault.set({ mcp: { ...m, token: crypto.randomBytes(24).toString('base64url'), grants: [], clients: [] } });
    this.sessions.clear();
    this.codes.clear();
  }

  // Starts or stops the listener to match the app: `ready` means unlocked and signed in.
  sync(ready) {
    const want = !!(ready && this._saved().on && this._saved().token);
    if (want && !this.server) this._start();
    else if (!want && this.server) this.stop();
  }

  _start() {
    this.error = '';
    const server = http.createServer((req, res) => {
      this._http(req, res).catch(() => {
        if (!res.headersSent) res.writeHead(500);
        res.end();
      });
    });
    server.on('error', (err) => {
      this.error = err && err.code === 'EADDRINUSE'
        ? `Port ${PORT} is already used by another program on this computer.`
        : String((err && err.message) || err);
      if (this.server === server) this.server = null;
    });
    server.listen(PORT, '127.0.0.1');
    this.server = server;
  }

  stop() {
    const server = this.server;
    this.server = null;
    this.sessions.clear();
    if (server) {
      try { server.close(); } catch {}
      if (server.closeAllConnections) server.closeAllConnections();
    }
  }

  // Returns who is calling ({ name }) or null. Tokens are compared by their
  // hashes, which are all the same length, so timing tells nothing.
  _authorized(req) {
    const m = this._saved();
    const header = String(req.headers.authorization || '');
    if (!m.token || !header.startsWith('Bearer ')) return null;
    const got = sha256(header.slice(7));
    if (crypto.timingSafeEqual(got, sha256(m.token))) return { name: '' };
    for (const g of m.grants || []) {
      if (crypto.timingSafeEqual(got, Buffer.from(g.hash, 'hex'))) return { name: g.name };
    }
    return null;
  }

  async _body(req, limit) {
    let raw = '';
    for await (const chunk of req) {
      raw += chunk;
      if (raw.length > limit) return null;
    }
    return raw;
  }

  // The sign-in endpoints a tool uses to ask for access. Returns true when
  // it answered the request.
  async _oauth(req, res, url, send) {
    const p = url.pathname;
    if (req.method === 'GET' && p.startsWith('/.well-known/oauth-protected-resource')) {
      send(200, { resource: BASE + '/mcp', authorization_servers: [BASE], bearer_methods_supported: ['header'] });
      return true;
    }
    if (req.method === 'GET' && (p.startsWith('/.well-known/oauth-authorization-server') || p.startsWith('/.well-known/openid-configuration'))) {
      send(200, {
        issuer: BASE,
        authorization_endpoint: BASE + '/authorize',
        token_endpoint: BASE + '/token',
        registration_endpoint: BASE + '/register',
        response_types_supported: ['code'],
        grant_types_supported: ['authorization_code'],
        code_challenge_methods_supported: ['S256'],
        token_endpoint_auth_methods_supported: ['none'],
      });
      return true;
    }

    // A tool introduces itself: its name and where to send the user back.
    if (req.method === 'POST' && p === '/register') {
      let body;
      try { body = JSON.parse((await this._body(req, 65536)) || ''); } catch { body = null; }
      const uris = body && Array.isArray(body.redirect_uris) ? body.redirect_uris.map(String) : [];
      if (!uris.length || uris.length > 10 || !uris.every(safeRedirect)) {
        send(400, { error: 'invalid_redirect_uri', error_description: 'Redirect addresses must be on this computer.' });
        return true;
      }
      const client = { id: randomId(16), name: String(body.client_name || 'AI tool').replace(/[^\x20-\x7e]/g, '').slice(0, 60) || 'AI tool', uris };
      const m = this._saved();
      this.vault.set({ mcp: { ...m, clients: [...(m.clients || []), client].slice(-30) } });
      send(201, {
        client_id: client.id, client_name: client.name, redirect_uris: uris,
        token_endpoint_auth_method: 'none', grant_types: ['authorization_code'], response_types: ['code'],
      });
      return true;
    }

    // The tool sends the user's browser here. SkyStash asks Allow / Deny in
    // its own window, then sends the browser back to the tool with the answer.
    if (req.method === 'GET' && p === '/authorize') {
      const q = url.searchParams;
      const page = (code, text) => {
        res.writeHead(code, { 'Content-Type': 'text/html; charset=utf-8' });
        res.end(`<!doctype html><meta charset="utf-8"><title>SkyStash</title><body style="font:16px system-ui;background:#121216;color:#eee;padding:48px"><h2>SkyStash</h2><p>${text}</p>`);
      };
      const client = (this._saved().clients || []).find((c) => c.id === q.get('client_id'));
      const redirect = q.get('redirect_uri') || '';
      if (!client || !client.uris.includes(redirect)) { page(400, 'This link request is not valid. Start linking again from your AI tool.'); return true; }
      const back = (params) => {
        const to = new URL(redirect);
        for (const [k, v] of Object.entries(params)) to.searchParams.set(k, v);
        if (q.get('state')) to.searchParams.set('state', q.get('state'));
        res.writeHead(302, { Location: to.toString() });
        res.end();
      };
      const challenge = q.get('code_challenge') || '';
      if (q.get('response_type') !== 'code' || q.get('code_challenge_method') !== 'S256' || !/^[A-Za-z0-9_-]{43,128}$/.test(challenge)) {
        back({ error: 'invalid_request' });
        return true;
      }
      if (this.asking) { page(409, 'SkyStash is already asking about another link. Answer that one first, then try again.'); return true; }
      this.asking = true;
      let allowed = false;
      try { allowed = !!(await this.confirm({ name: client.name })); } catch {} finally { this.asking = false; }
      if (!allowed) { back({ error: 'access_denied' }); return true; }
      const code = randomId(24);
      this.codes.set(code, { client: client.id, name: client.name, redirect, challenge, until: Date.now() + 120000 });
      back({ code });
      return true;
    }

    // The tool swaps the one-time code for its token, proving it is the same
    // tool that asked (PKCE).
    if (req.method === 'POST' && p === '/token') {
      const raw = (await this._body(req, 65536)) || '';
      let f;
      try { f = raw.trim().startsWith('{') ? new Map(Object.entries(JSON.parse(raw))) : new URLSearchParams(raw); } catch { f = new URLSearchParams(); }
      const code = String(f.get('code') || '');
      const c = this.codes.get(code);
      this.codes.delete(code); // a code works once, right or wrong
      const verifier = String(f.get('code_verifier') || '');
      const good = c && c.until > Date.now() && f.get('grant_type') === 'authorization_code' &&
        f.get('client_id') === c.client && f.get('redirect_uri') === c.redirect &&
        sha256(verifier).toString('base64url') === c.challenge;
      if (!good) { send(400, { error: 'invalid_grant' }); return true; }
      const token = randomId(32);
      const m = this._saved();
      const grants = [...(m.grants || []), { hash: sha256(token).toString('hex'), name: c.name, at: Date.now() }].slice(-20);
      this.vault.set({ mcp: { ...m, grants } });
      send(200, { access_token: token, token_type: 'Bearer' }, { 'Cache-Control': 'no-store' });
      return true;
    }
    return false;
  }

  async _http(req, res) {
    const send = (code, body, headers) => {
      const text = body === undefined ? '' : JSON.stringify(body);
      res.writeHead(code, { ...(text ? { 'Content-Type': 'application/json' } : {}), ...headers });
      res.end(text);
    };
    // A web page must never reach this: real tools send no Origin, or a local one.
    const origin = req.headers.origin;
    if (origin && !/^https?:\/\/(localhost|127\.0\.0\.1)(:\d+)?$/i.test(origin)) return send(403, { error: 'Forbidden origin' });
    // Only requests addressed to this computer by its own name (stops a web
    // site that points its own name at 127.0.0.1).
    if (!new RegExp(`^(127\\.0\\.0\\.1|localhost):${PORT}$`).test(String(req.headers.host || ''))) return send(403, { error: 'Forbidden host' });
    const url = new URL(req.url || '/', BASE);
    if (await this._oauth(req, res, url, send)) return;
    if (url.pathname !== '/mcp') return send(404, { error: 'Not found' });
    const who = this._authorized(req);
    if (!who) {
      return send(401, { error: 'Missing or wrong SkyStash token' },
        { 'WWW-Authenticate': `Bearer resource_metadata="${BASE}/.well-known/oauth-protected-resource"` });
    }
    if (req.method === 'DELETE') {
      this.sessions.delete(String(req.headers['mcp-session-id'] || ''));
      return send(200);
    }
    if (req.method !== 'POST') return send(405, { error: 'Use POST' }, { Allow: 'POST, DELETE' });

    const raw = await this._body(req, 1024 * 1024);
    if (raw === null) return send(413, { error: 'Request too large' });
    let msg;
    try {
      msg = JSON.parse(raw);
    } catch {
      return send(400, { jsonrpc: '2.0', id: null, error: { code: -32700, message: 'Parse error' } });
    }
    const ctx = { session: String(req.headers['mcp-session-id'] || ''), newSession: '', who: who.name };
    const list = Array.isArray(msg) ? msg : [msg];
    const out = [];
    for (const m of list) {
      const r = await this._message(m, ctx);
      if (r) out.push(r);
    }
    if (!out.length) return send(202);
    send(200, Array.isArray(msg) ? out : out[0], ctx.newSession ? { 'Mcp-Session-Id': ctx.newSession } : undefined);
  }

  async _message(m, ctx) {
    if (!m || m.jsonrpc !== '2.0' || typeof m.method !== 'string') {
      return m && m.id !== undefined && m.method === undefined ? null // a reply to us: nothing to do
        : { jsonrpc: '2.0', id: (m && m.id) ?? null, error: { code: -32600, message: 'Invalid request' } };
    }
    if (m.id === undefined || m.id === null) return null; // a notification needs no answer
    const ok = (result) => ({ jsonrpc: '2.0', id: m.id, result });
    const p = m.params || {};
    switch (m.method) {
      case 'initialize': {
        const folder = folderForClient((p.clientInfo && p.clientInfo.name) || ctx.who);
        ctx.newSession = crypto.randomBytes(16).toString('hex');
        this.sessions.set(ctx.newSession, folder);
        this.vault.set({ mcp: { ...this._saved(), client: folder } });
        return ok({
          protocolVersion: VERSIONS.includes(p.protocolVersion) ? p.protocolVersion : VERSIONS[0],
          capabilities: { tools: {} },
          serverInfo: { name: 'skystash', title: 'SkyStash', version: this.version },
          instructions:
            'SkyStash stores files in the user\'s own Telegram account. Use save_project to back up a project folder and ' +
            'restore_project to bring one back. Projects are kept in a folder named after this AI tool. Nothing can be deleted from here; ' +
            'the user deletes files in the SkyStash app.',
        });
      }
      case 'ping':
        return ok({});
      case 'tools/list':
        return ok({ tools: TOOLS });
      case 'tools/call': {
        const top = this.sessions.get(ctx.session) || (ctx.who && folderForClient(ctx.who)) || this._saved().client || 'AI';
        try {
          const text = await this._tool(String(p.name), p.arguments || {}, top);
          return ok({ content: [{ type: 'text', text }] });
        } catch (err) {
          return ok({ content: [{ type: 'text', text: String((err && err.message) || err) }], isError: true });
        }
      }
      default:
        return { jsonrpc: '2.0', id: m.id, error: { code: -32601, message: 'Method not found: ' + m.method } };
    }
  }

  _projectFolder(top, project) {
    const name = cleanName(project);
    if (!name) throw new Error('Give the project a name.');
    if (name === HISTORY_DIR) throw new Error('That name is used by SkyStash itself. Choose another project name.');
    return { name, folder: `/${top}/${name}`, history: `/${top}/${HISTORY_DIR}/${name}` };
  }

  _filesIn(folder) {
    return this.drive.snapshot().files.filter((f) => f.folder === folder || f.folder.startsWith(folder + '/'));
  }

  async _tool(name, args, top) {
    const drive = this.drive;
    if (!drive.peer && !drive._connect) throw new Error('SkyStash is locked or signed out. Ask the user to open and unlock it.');

    if (name === 'save_project') {
      const src = String(args.path || '');
      if (!path.isAbsolute(src)) throw new Error('Give the full path of the project folder.');
      const root = path.resolve(src);
      let st;
      try { st = fs.statSync(root); } catch { throw new Error('That folder does not exist: ' + root); }
      if (!st.isDirectory()) throw new Error('That is a file, not a folder: ' + root);
      if (path.parse(root).root === root) throw new Error('A whole drive cannot be saved as a project. Give a project folder.');
      const { name: project, folder, history } = this._projectFolder(top, args.name || path.basename(root));
      const r = drive.saveProject(root, folder, { history });
      const lines = [`Project "${project}" is being saved to SkyStash in ${folder}.`];
      lines.push(`${r.queued} file${r.queued === 1 ? '' : 's'} to upload (${fmtSize(r.bytes)}), ${r.unchanged} already up to date.`);
      if (r.replaced) lines.push(`${r.replaced} changed file${r.replaced === 1 ? '' : 's'}: the old cop${r.replaced === 1 ? 'y is' : 'ies are'} kept as version "${r.stamp}".`);
      if (r.ignored) lines.push(`${r.ignored} ignored item${r.ignored === 1 ? '' : 's'} left out (dependency folders, .gitignore entries, .env files).`);
      if (r.empty) lines.push(`${r.empty} empty file${r.empty === 1 ? ' was' : 's were'} skipped: Telegram cannot store empty files.`);
      if (r.queued) lines.push('Uploads run in the background while SkyStash stays open. Use transfer_status to check progress.');
      return lines.join('\n');
    }

    if (name === 'list_projects') {
      const snap = drive.snapshot();
      const base = `/${top}`;
      const projects = snap.folders.filter((f) => f.startsWith(base + '/') && !f.slice(base.length + 1).includes('/') && f !== `${base}/${HISTORY_DIR}`);
      if (!projects.length) return `No projects are saved in ${base} yet.`;
      return projects
        .map((f) => {
          const files = this._filesIn(f);
          const latest = files.reduce((d, x) => Math.max(d, x.date || 0), 0);
          return `${f.slice(base.length + 1)} - ${files.length} file${files.length === 1 ? '' : 's'}, ${fmtSize(files.reduce((s, x) => s + x.size, 0))}` +
            (latest ? `, last saved ${new Date(latest).toISOString().slice(0, 10)}` : '');
        })
        .join('\n');
    }

    if (name === 'list_project_files') {
      const { name: project, folder } = this._projectFolder(top, args.project);
      const files = this._filesIn(folder);
      if (!files.length) throw new Error(`No saved project called "${project}". Use list_projects to see the names.`);
      const rows = files
        .map((f) => `${(f.folder + '/' + f.name).slice(folder.length + 1)} (${fmtSize(f.size)})`)
        .sort();
      const shown = rows.slice(0, 500);
      if (rows.length > shown.length) shown.push(`... and ${rows.length - shown.length} more`);
      return shown.join('\n');
    }

    if (name === 'list_project_versions') {
      const { name: project, folder, history } = this._projectFolder(top, args.project);
      if (!this._filesIn(folder).length) throw new Error(`No saved project called "${project}". Use list_projects to see the names.`);
      const versions = drive.projectVersions(history);
      if (!versions.length) return `"${project}" has no older versions yet. One is kept each time a save changes files.`;
      return versions.map((v) => `${v.stamp} - the project as it was before that save (${v.files} changed file${v.files === 1 ? '' : 's'})`).join('\n');
    }

    if (name === 'restore_project') {
      const { name: project, folder, history } = this._projectFolder(top, args.project);
      const dest = String(args.destination || '');
      if (!path.isAbsolute(dest)) throw new Error('Give the full path of the folder to restore into.');
      let st;
      try { st = fs.statSync(dest); } catch { throw new Error('That destination folder does not exist: ' + dest); }
      if (!st.isDirectory()) throw new Error('The destination is not a folder: ' + dest);
      if (!this._filesIn(folder).length) throw new Error(`No saved project called "${project}". Use list_projects to see the names.`);
      const version = args.version ? String(args.version) : null;
      if (version && !drive.projectVersions(history).some((v) => v.stamp === version)) {
        throw new Error(`"${project}" has no version "${version}". Use list_project_versions to see them.`);
      }
      const target = path.join(dest, project);
      if (fs.existsSync(target) && fs.readdirSync(target).length) {
        throw new Error(`${target} already has files in it. Choose another destination so nothing is overwritten.`);
      }
      const r = drive.restoreProject(folder, history, version, target);
      return `Restoring "${project}"${version ? ' as it was before the save of ' + version : ''} (${r.files} file${r.files === 1 ? '' : 's'}, ${fmtSize(r.bytes)}) into ${target}. ` +
        'Downloads run in the background. Use transfer_status to check progress.';
    }

    if (name === 'transfer_status') {
      const jobs = [drive.current, ...drive.queue].filter(Boolean);
      if (!jobs.length) return 'Nothing is uploading or downloading. Everything is finished.';
      const up = jobs.filter((j) => j.kind === 'upload').length;
      const down = jobs.filter((j) => j.kind === 'download').length;
      return `${up} upload${up === 1 ? '' : 's'} and ${down} download${down === 1 ? '' : 's'} still to do.` +
        (drive.current ? ` Working on: ${drive.current.name}.` : '');
    }

    throw new Error('Unknown tool: ' + name);
  }
}

module.exports = { McpBridge, folderForClient, PORT };
