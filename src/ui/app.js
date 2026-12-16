'use strict';
const $ = (id) => document.getElementById(id);
const call = (channel, ...args) => window.api.call(channel, ...args);

function h(tag, props, ...kids) {
  const el = document.createElement(tag);
  for (const [k, v] of Object.entries(props || {})) {
    if (k === 'class') el.className = v;
    else if (k.startsWith('on')) el.addEventListener(k.slice(2), v);
    else if (v !== false && v != null) el.setAttribute(k, v === true ? '' : v);
  }
  for (const kid of kids.flat()) {
    if (kid != null) el.append(kid);
  }
  return el;
}

function svg(pathData, fill) {
  const el = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
  el.setAttribute('viewBox', '0 0 24 24');
  el.setAttribute('class', 'icon');
  const p = document.createElementNS('http://www.w3.org/2000/svg', 'path');
  p.setAttribute('d', pathData);
  p.setAttribute('fill', fill);
  el.append(p);
  return el;
}
const folderIcon = () => svg('M3 6.5A1.5 1.5 0 0 1 4.5 5h4.6l2 2.2h8.4A1.5 1.5 0 0 1 21 8.7v8.8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z', '#b7a4f5');
const fileIcon = () => svg('M6.5 3h7.2L19 8.3v11.2A1.5 1.5 0 0 1 17.5 21h-11A1.5 1.5 0 0 1 5 19.5v-15A1.5 1.5 0 0 1 6.5 3zm6.7 1.6V9h4.3z', '#6f6f80');

function fmtSize(n) {
  if (!n) return '';
  const units = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < units.length - 1) {
    n /= 1024;
    i++;
  }
  return (i === 0 ? n : n.toFixed(n < 10 ? 1 : 0)) + ' ' + units[i];
}
const fmtSpeed = (bps) => (bps > 0 ? fmtSize(bps) + '/s' : '');
const fmtDate = (ms) => new Date(ms).toLocaleDateString(undefined, { year: 'numeric', month: 'short', day: 'numeric' });
const baseName = (p) => p.slice(p.lastIndexOf('/') + 1);
const parentOf = (p) => p.slice(0, p.lastIndexOf('/')) || '/';
const join = (parent, name) => (parent === '/' ? '' : parent) + '/' + name;

let toastTimer;
function toast(text) {
  $('toast').textContent = text;
  $('toast').hidden = false;
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => ($('toast').hidden = true), 3500);
}

// ---------- modal ----------

// fields: [{name, label, type, value, options}] -> resolves to values or null.
// onSubmit may throw / return an error string to keep the dialog open.
function modal({ title, text, fields = [], ok = 'OK', danger = false, onSubmit }) {
  return new Promise((resolve) => {
    $('modal-title').textContent = title;
    $('modal-text').textContent = text || '';
    $('modal-error').textContent = '';
    $('modal-ok').textContent = ok;
    $('modal-ok').className = danger ? 'danger' : 'primary';
    const body = $('modal-body');
    body.replaceChildren();
    const inputs = {};
    for (const f of fields) {
      let input;
      if (f.type === 'select') {
        input = h('select', {}, f.options.map((o) => h('option', { value: o.value, selected: o.value === f.value }, o.label)));
      } else {
        input = h('input', { type: f.type || 'text', value: f.value || '' });
      }
      inputs[f.name] = input;
      body.append(h('label', {}, f.label, input));
    }
    const close = (result) => {
      $('modal').hidden = true;
      $('modal-form').onsubmit = null;
      resolve(result);
    };
    $('modal-cancel').onclick = () => close(null);
    $('modal-form').onsubmit = async (e) => {
      e.preventDefault();
      const values = Object.fromEntries(Object.entries(inputs).map(([k, el]) => [k, el.value]));
      $('modal-ok').disabled = true;
      let err = null;
      try {
        if (onSubmit) err = await onSubmit(values);
      } catch (ex) {
        err = ex.message;
      }
      $('modal-ok').disabled = false;
      if (err) $('modal-error').textContent = err;
      else close(values);
    };
    $('modal').hidden = false;
    const first = Object.values(inputs)[0];
    if (first) {
      first.focus();
      if (first.select) first.select();
    } else $('modal-ok').focus();
  });
}

// Runs a backend call from inside a modal; returns an error string or null.
async function run(channel, ...args) {
  const res = await call(channel, ...args);
  if (!res.ok) return res.error;
  if (res.drive) setDrive(res.drive);
  if (res.stage) setState(res);
  return null;
}

// ---------- auth screens ----------

let loginStep = 'phone';
let loginError = '';

function authScreen({ title, text, fields, button, onSubmit, foot }) {
  $('auth-title').textContent = title;
  $('auth-text').replaceChildren(...[].concat(text));
  $('auth-error').textContent = '';
  const form = $('auth-form');
  const inputs = {};
  form.replaceChildren();
  for (const f of fields) {
    const input = h('input', { type: f.type || 'text', placeholder: f.placeholder || '', inputmode: f.inputmode });
    inputs[f.name] = input;
    form.append(h('label', {}, f.label, input));
  }
  const btn = h('button', { class: 'primary', type: 'submit' }, button);
  form.append(btn);
  form.onsubmit = async (e) => {
    e.preventDefault();
    $('auth-error').textContent = '';
    btn.disabled = true;
    const values = Object.fromEntries(Object.entries(inputs).map(([k, el]) => [k, el.value]));
    const err = await onSubmit(values, btn);
    if (btn.isConnected) btn.disabled = false;
    if (err) $('auth-error').textContent = err;
  };
  $('auth-foot').replaceChildren(...(foot || []));
  const first = Object.values(inputs)[0];
  if (first) first.focus();
}

function showAuth(stage) {
  if (stage === 'create') {
    authScreen({
      title: 'Create your app password',
      text: 'This password locks SkyStash on this computer. You will need it every time you open the app.',
      fields: [
        { name: 'a', label: 'Password', type: 'password' },
        { name: 'b', label: 'Repeat password', type: 'password' },
      ],
      button: 'Continue',
      onSubmit: ({ a, b }) => (a !== b ? 'The two passwords do not match.' : run('vault:create', a)),
    });
  } else if (stage === 'locked') {
    authScreen({
      title: 'SkyStash is locked',
      text: 'Enter your app password to open your files.',
      fields: [{ name: 'p', label: 'Password', type: 'password' }],
      button: 'Unlock',
      onSubmit: ({ p }) => run('vault:unlock', p),
      foot: [
        h('button', {
          class: 'link',
          type: 'button',
          onclick: async () => {
            await modal({
              title: 'Reset this device?',
              text: 'This removes the password and signs SkyStash out on this computer. Your files stay safe in Telegram; sign in again to see them.',
              ok: 'Reset',
              danger: true,
              onSubmit: () => run('vault:reset'),
            });
          },
        }, 'Forgot password?'),
      ],
    });
  } else if (stage === 'keys') {
    authScreen({
      title: 'Connect to Telegram',
      text: [
        'One-time setup: SkyStash needs Telegram API keys. Get them free at ',
        h('a', { href: 'https://my.telegram.org', target: '_blank' }, 'my.telegram.org'),
        ' under "API development tools".',
      ],
      fields: [
        { name: 'id', label: 'API ID', inputmode: 'numeric' },
        { name: 'hash', label: 'API hash' },
      ],
      button: 'Save',
      onSubmit: ({ id, hash }) => run('keys:set', id, hash),
    });
  } else if (stage === 'login') {
    showLogin('phone');
  }
}

function showLogin(step) {
  loginStep = step;
  const cancel = h('button', {
    class: 'link',
    type: 'button',
    onclick: () => run('login:cancel').then(() => showLogin('phone')),
  }, 'Use a different number');

  if (step === 'phone') {
    authScreen({
      title: 'Sign in with your phone',
      text: 'Enter your Telegram phone number. Telegram will send you a login code. Your files are stored in your own account, in a private channel only you can see.',
      fields: [{ name: 'phone', label: 'Phone number', type: 'tel', placeholder: '+1 555 123 4567' }],
      button: 'Send code',
      onSubmit: async ({ phone }) => {
        if (!/^\+?[\d\s()-]{7,}$/.test(phone.trim())) return 'Enter the number with its country code, e.g. +1 555 123 4567.';
        // Resolves only when the whole sign-in finishes; the code and
        // password steps arrive as 'login' events in between.
        const err = await run('login:start', phone);
        if (err) {
          showLogin('phone');
          return err;
        }
        return null;
      },
      // Owner escape hatch: fix the developer keys if a replacement was mistyped.
      foot: acct.owner ? [h('button', { class: 'link', type: 'button', onclick: () => editKeys() }, 'Change API keys')] : [],
    });
  } else if (step === 'code') {
    authScreen({
      title: 'Enter the code',
      text: 'Telegram sent a login code to your Telegram app (or by SMS). Type it here.',
      fields: [{ name: 'code', label: 'Login code', inputmode: 'numeric' }],
      button: 'Continue',
      onSubmit: async ({ code }, btn) => {
        if (!code.trim()) return 'Enter the code.';
        await call('login:provide', code);
        btn.textContent = 'Checking...';
        return new Promise(() => {}); // the next screen replaces this form
      },
      foot: [cancel],
    });
  } else if (step === 'password') {
    authScreen({
      title: 'Two-step verification',
      text: 'Your Telegram account has an extra password. Enter it to finish signing in.',
      fields: [{ name: 'pw', label: 'Telegram password', type: 'password' }],
      button: 'Sign in',
      onSubmit: async ({ pw }, btn) => {
        if (!pw) return 'Enter the password.';
        await call('login:provide', pw);
        btn.textContent = 'Checking...';
        return new Promise(() => {});
      },
      foot: [cancel],
    });
  }
}

// ---------- drive ----------

const view = {
  files: [], folders: [], used: 0, cwd: '/', query: '', selected: new Set(),
  mode: localStorage.getItem('view') === 'list' ? 'list' : 'grid',
};

// Small previews of pictures and videos, fetched once per file and kept in
// memory. id -> data URL, null (none), or a pending Promise.
const thumbs = new Map();

function preview(f) {
  const box = h('div', { class: 'thumb' });
  const isVideo = f.mime.startsWith('video/');
  const show = (url) => {
    if (!url) return box.replaceChildren(fileIcon());
    const img = h('img', { src: url, alt: '', draggable: 'false' });
    box.replaceChildren(img);
    if (isVideo) box.append(h('span', { class: 'play' }, '▶'));
  };
  if (!f.thumb) {
    show(null);
    return box;
  }
  const have = thumbs.get(f.id);
  if (typeof have === 'string' || have === null) {
    show(have);
    return box;
  }
  box.replaceChildren(fileIcon());
  const pending = have || call('drive:thumb', f.id).then((res) => {
    const url = res.ok ? res.data : null;
    thumbs.set(f.id, url);
    return url;
  });
  if (!have) thumbs.set(f.id, pending);
  pending.then((url) => box.isConnected && show(url));
  return box;
}

const acct = { me: null, owner: false, apiId: null };

function setState(s) {
  if ('owner' in s) acct.owner = s.owner;
  if ('apiId' in s) acct.apiId = s.apiId;
  const inDrive = s.stage === 'drive';
  $('auth').hidden = inDrive;
  $('drive').hidden = !inDrive;
  // Small window for the lock and sign-in screens, big one for the files.
  document.body.classList.toggle('compact', !inDrive);
  call('window:mode', inDrive ? 'big' : 'small');
  if (inDrive) {
    acct.me = s.me || null;
    $('account-name').textContent = acct.me ? acct.me.name : 'Settings';
    view.cwd = '/';
    view.selected.clear();
    if (s.drive) setDrive(s.drive); // saved list first, fresh one right after
    refresh();
    if (s.news) showNews(s.news);
  } else {
    showAuth(s.stage);
    if (s.error) $('auth-error').textContent = s.error;
  }
}

function setDrive(d) {
  view.files = d.files;
  view.folders = d.folders;
  view.used = d.used;
  view.enc = d.enc || { on: false, ready: false, used: false };
  if (view.cwd !== '/' && !view.folders.includes(view.cwd)) view.cwd = '/';
  for (const key of [...view.selected]) {
    const alive = key[0] === 'f' ? view.files.some((f) => 'f:' + f.id === key) : view.folders.includes(key.slice(2));
    if (!alive) view.selected.delete(key);
  }
  render();
}

async function refresh() {
  $('btn-refresh').disabled = true;
  $('btn-refresh').textContent = 'Syncing...';
  const res = await call('drive:refresh');
  $('btn-refresh').disabled = false;
  $('btn-refresh').textContent = 'Refresh';
  if (res.ok && res.stage) setState(res); // signed out elsewhere
  else if (res.ok) setDrive(res.drive);
  else toast(res.error);
}

function go(folder) {
  view.cwd = folder;
  view.query = '';
  $('search').value = '';
  view.selected.clear();
  render();
}

function visible() {
  const q = view.query.toLowerCase();
  if (q) {
    return {
      folders: view.folders.filter((p) => baseName(p).toLowerCase().includes(q)),
      files: view.files.filter((f) => f.name.toLowerCase().includes(q)),
    };
  }
  return {
    folders: view.folders.filter((p) => parentOf(p) === view.cwd),
    files: view.files.filter((f) => f.folder === view.cwd),
  };
}

// Which folders are open in the side list. Remembered between runs.
const treeOpen = new Set();
try {
  for (const p of JSON.parse(localStorage.getItem('treeOpen') || '[]')) treeOpen.add(p);
} catch {}
function setTreeOpen(p, open) {
  if (open) treeOpen.add(p);
  else treeOpen.delete(p);
  try {
    localStorage.setItem('treeOpen', JSON.stringify([...treeOpen]));
  } catch {}
}

// ---------- drag and drop inside the drive ----------

let dragKeys = null; // the rows being dragged

async function moveKeys(keys, dest) {
  const ids = keys.filter((k) => k[0] === 'f').map((k) => Number(k.slice(2)));
  const folders = keys.filter((k) => k[0] === 'd').map((k) => k.slice(2));
  if (folders.some((f) => dest === f || dest.startsWith(f + '/'))) return toast('A folder cannot be put inside itself.');
  let err = null;
  let moved = 0;
  for (const id of ids) {
    const file = view.files.find((f) => f.id === id);
    if (!file || file.folder === dest) continue;
    err = await run('drive:updateFile', id, { folder: dest });
    if (err) break;
    moved++;
  }
  for (const f of err ? [] : folders) {
    const to = join(dest, baseName(f));
    if (to === f || !view.folders.includes(f)) continue;
    if (view.folders.includes(to)) { err = '"' + baseName(f) + '" already exists there.'; break; }
    err = await run('drive:moveFolder', f, to);
    if (err) break;
    moved++;
  }
  view.selected.clear();
  render();
  if (err) toast(err);
  else if (moved) toast('Moved ' + moved + ' item' + (moved === 1 ? '' : 's') + ' to ' + (dest === '/' ? 'My Drive' : baseName(dest)));
}

// Makes `el` a place where dragged rows can be dropped to move them into `folder`.
function dropTarget(el, folder) {
  const fits = () => dragKeys && !dragKeys.includes('d:' + folder);
  el.addEventListener('dragover', (e) => {
    if (!fits()) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'move';
    el.classList.add('drop-into');
  });
  el.addEventListener('dragleave', () => el.classList.remove('drop-into'));
  el.addEventListener('drop', (e) => {
    el.classList.remove('drop-into');
    if (!fits()) return;
    e.preventDefault();
    e.stopPropagation();
    const keys = dragKeys;
    dragKeys = null;
    moveKeys(keys, folder);
  });
  return el;
}

function render() {
  // breadcrumbs
  const crumbs = [dropTarget(h('button', { onclick: () => go('/') }, 'My Drive'), '/')];
  let acc = '';
  for (const part of view.cwd.split('/').filter(Boolean)) {
    acc += '/' + part;
    const target = acc;
    crumbs.push(h('span', {}, '›'), dropTarget(h('button', { onclick: () => go(target) }, part), target));
  }
  $('crumbs').replaceChildren(...crumbs);

  // folder tree
  const tree = [dropTarget(h('button', { class: view.cwd === '/' ? 'on' : '', onclick: () => go('/') }, 'My Drive'), '/')];
  // Like Windows Explorer: a folder with folders inside has an arrow. The
  // arrow opens and closes it; the name goes into it. Closed by default.
  const parents = new Set(view.folders.map(parentOf));
  for (let up = parentOf(view.cwd); view.cwd !== '/' && up !== '/'; up = parentOf(up)) treeOpen.add(up); // keep the current folder in sight
  for (const p of view.folders) {
    let shown = true;
    for (let up = parentOf(p); up !== '/'; up = parentOf(up)) if (!treeOpen.has(up)) shown = false;
    if (!shown) continue;
    const depth = p.split('/').length - 1;
    const open = treeOpen.has(p);
    const arrow = h('span', {
      class: 'chev' + (parents.has(p) ? (open ? ' open' : '') : ' none'),
      title: open ? 'Close' : 'Open',
      onclick: (e) => {
        e.stopPropagation();
        setTreeOpen(p, !open);
        // closing a folder you are inside of steps out to it
        if (open && view.cwd.startsWith(p + '/')) go(p);
        else render();
      },
    }, '\u203A');
    const b = h('button', { class: view.cwd === p ? 'on' : '', title: p, onclick: () => go(p), ondblclick: () => { if (parents.has(p)) { setTreeOpen(p, !treeOpen.has(p)); render(); } } },
      arrow, h('span', { class: 'tree-name' }, baseName(p)));
    b.style.paddingLeft = 4 + (depth - 1) * 14 + 'px';
    tree.push(dropTarget(b, p));
  }
  $('tree').replaceChildren(...tree);

  $('usage').textContent = `${view.files.length} file${view.files.length === 1 ? '' : 's'} · ${fmtSize(view.used) || '0 B'} stored`;

  // list
  const { folders, files } = visible();
  const grid = view.mode === 'grid';
  $('btn-view').textContent = grid ? 'List view' : 'Grid view';
  const rows = [];
  const row = (key, icon, name, hint, size, date, open) => {
    const box = h('input', { type: 'checkbox', 'aria-label': 'Select ' + name });
    box.checked = view.selected.has(key);
    box.addEventListener('click', (e) => e.stopPropagation());
    box.addEventListener('change', () => {
      if (box.checked) view.selected.add(key);
      else view.selected.delete(key);
      render();
    });
    const props = {
      'data-key': key,
      class: (grid ? 'tile' : 'item') + (view.selected.has(key) ? ' sel' : '') + (clip && clip.mode === 'cut' && clip.keys.includes(key) ? ' cut' : ''),
      onclick: (e) => {
        if (!e.ctrlKey && !e.metaKey) view.selected.clear();
        if (view.selected.has(key)) view.selected.delete(key);
        else view.selected.add(key);
        render();
      },
      ondblclick: open,
      // drag a row (or everything selected) onto a folder to move it there
      draggable: 'true',
      ondragstart: (e) => {
        dragKeys = view.selected.has(key) ? [...view.selected] : [key];
        e.dataTransfer.effectAllowed = 'move';
        e.dataTransfer.setData('text/plain', name);
      },
      ondragend: () => { dragKeys = null; },
    };
    if (grid) {
      return h('div', props,
        h('div', { class: 'pic' }, icon, box),
        h('div', { class: 'name', title: name }, name),
        h('div', { class: 'num' }, hint || size || ' '));
    }
    return h('div', props,
      box,
      icon,
      h('div', { class: 'name', title: name }, name, hint ? h('small', {}, hint) : null),
      h('div', { class: 'num' }, size),
      h('div', { class: 'num' }, date));
  };
  for (const p of folders) {
    rows.push(dropTarget(row('d:' + p, folderIcon(), baseName(p), view.query ? parentOf(p) : '', '', '', () => go(p)), p));
  }
  files
    .slice()
    .sort((a, b) => a.name.localeCompare(b.name))
    .forEach((f) => {
      rows.push(
        row('f:' + f.id, preview(f), f.name, [f.enc ? 'Encrypted' : '', view.query ? f.folder : ''].filter(Boolean).join(' · '), fmtSize(f.size), fmtDate(f.date), () => download([f.id], []))
      );
    });

  const list = $('list');
  if (!rows.length) {
    list.replaceChildren(
      h('div', { class: 'empty' },
        h('b', {}, view.query ? 'Nothing matches your search' : 'This folder is empty'),
        view.query ? '' : 'Drop files here or use "Upload files".')
    );
  } else if (grid) {
    list.replaceChildren(h('div', { class: 'grid' }, rows));
  } else {
    list.replaceChildren(
      h('div', { class: 'item head' }, h('span'), h('span'), h('div', {}, 'Name'), h('div', {}, 'Size'), h('div', {}, 'Added')),
      ...rows
    );
  }

  const n = view.selected.size;
  $('bulk').hidden = n === 0;
  $('bulk-count').textContent = `${n} selected`;
  $('bulk').querySelector('[data-act=rename]').hidden = n !== 1;
}

// ---------- copy, cut, paste and the right-click menu ----------

// What was copied or cut inside the drive: { mode: 'copy' | 'cut', keys }.
let clip = null;

function setClip(mode) {
  if (!view.selected.size) return;
  clip = { mode, keys: [...view.selected] };
  const n = clip.keys.length;
  toast((mode === 'cut' ? 'Cut ' : 'Copied ') + n + ' item' + (n === 1 ? '' : 's') + '. Open a folder and paste.');
  render();
}

async function paste() {
  if (!clip) return;
  const ids = clip.keys.filter((k) => k[0] === 'f').map((k) => Number(k.slice(2))).filter((id) => view.files.some((f) => f.id === id));
  const folders = clip.keys.filter((k) => k[0] === 'd').map((k) => k.slice(2)).filter((p) => view.folders.includes(p));
  const dest = view.cwd;
  if (folders.some((f) => dest === f || dest.startsWith(f + '/'))) return toast('A folder cannot be put inside itself.');
  let err = null;
  if (clip.mode === 'copy') {
    toast('Copying...');
    err = await run('drive:copy', ids, folders, dest);
  } else {
    for (const id of ids) {
      err = await run('drive:updateFile', id, { folder: dest });
      if (err) break;
    }
    for (const f of err ? [] : folders) {
      const to = join(dest, baseName(f));
      if (to === f) continue;
      if (view.folders.includes(to)) { err = '"' + baseName(f) + '" already exists here.'; break; }
      err = await run('drive:moveFolder', f, to);
      if (err) break;
    }
    if (!err) clip = null; // a cut is used up once it is pasted
  }
  view.selected.clear();
  render();
  toast(err || 'Pasted');
}

function selectAll() {
  const { folders, files } = visible();
  folders.forEach((p) => view.selected.add('d:' + p));
  files.forEach((f) => view.selected.add('f:' + f.id));
  render();
}

function hideMenu() {
  $('ctx').hidden = true;
}

// items: [label, action, { danger, disabled }] or null for a line.
function showMenu(x, y, items) {
  const menu = $('ctx');
  menu.replaceChildren(...items.map((it) => {
    if (!it) return h('div', { class: 'ctx-line' });
    const [label, action, opt = {}] = it;
    const b = h('button', { type: 'button', role: 'menuitem', class: opt.danger ? 'danger' : '' }, label);
    if (opt.disabled) b.disabled = true;
    b.onclick = () => { hideMenu(); action(); };
    return b;
  }));
  menu.hidden = false;
  // keep it inside the window
  const r = menu.getBoundingClientRect();
  menu.style.left = Math.max(4, Math.min(x, window.innerWidth - r.width - 6)) + 'px';
  menu.style.top = Math.max(4, Math.min(y, window.innerHeight - r.height - 6)) + 'px';
}

function openMenu(e) {
  if ($('drive').hidden || !$('modal').hidden) return;
  e.preventDefault();
  const rowEl = e.target.closest('[data-key]');
  const n = clip ? clip.keys.length : 0;
  const pasteItem = ['Paste' + (n ? ' (' + n + ')' : ''), paste, { disabled: !clip }];
  if (rowEl) {
    const key = rowEl.getAttribute('data-key');
    if (!view.selected.has(key)) {
      view.selected.clear();
      view.selected.add(key);
      render();
    }
    const one = view.selected.size === 1;
    const folder = one && key[0] === 'd';
    showMenu(e.clientX, e.clientY, [
      folder ? ['Open', () => go(key.slice(2))] : null,
      ['Download', () => bulk('download')],
      null,
      ['Copy', () => setClip('copy')],
      ['Cut', () => setClip('cut')],
      folder ? ['Paste into this folder' + (n ? ' (' + n + ')' : ''), () => { go(key.slice(2)); paste(); }, { disabled: !clip }] : null,
      null,
      ['Rename', () => bulk('rename'), { disabled: !one }],
      ['Move to...', () => bulk('move')],
      null,
      ['Delete', () => bulk('delete'), { danger: true }],
    ].filter((it, i, a) => it || (i > 0 && a[i - 1])));
  } else {
    showMenu(e.clientX, e.clientY, [
      ['New folder', () => $('btn-mkdir').click()],
      ['Upload files', () => $('btn-upload').click()],
      null,
      pasteItem,
      ['Select all', selectAll],
      null,
      ['Refresh', () => $('btn-refresh').click()],
    ]);
  }
}
document.querySelector('.main').addEventListener('contextmenu', openMenu);
document.addEventListener('click', hideMenu);
document.addEventListener('scroll', hideMenu, true);
window.addEventListener('blur', hideMenu);
window.addEventListener('resize', hideMenu);

// Speed limits (Settings).
function fmtLimit(kb) {
  return kb ? (kb >= 1024 ? (kb / 1024).toFixed(kb % 1024 ? 1 : 0) + ' MB/s' : kb + ' KB/s') : 'no limit';
}
async function speedLimits() {
  const res = await call('limits:get');
  if (!res.ok) return toast(res.error);
  await modal({
    title: 'Speed limit',
    text: 'In KB per second. 1024 is 1 MB/s. Type 0 for no limit.',
    fields: [
      { name: 'up', label: 'Upload limit (KB/s)', value: String(res.limits.up) },
      { name: 'down', label: 'Download limit (KB/s)', value: String(res.limits.down) },
    ],
    ok: 'Save',
    onSubmit: async ({ up, down }) => {
      const r = await call('limits:set', { up: up.trim() || 0, down: down.trim() || 0 });
      if (!r.ok) return r.error;
      toast('Upload: ' + fmtLimit(r.limits.up) + '. Download: ' + fmtLimit(r.limits.down) + '.');
      return null;
    },
  });
}

function selection() {
  const ids = [];
  const folders = [];
  for (const key of view.selected) {
    if (key[0] === 'f') ids.push(Number(key.slice(2)));
    else folders.push(key.slice(2));
  }
  return { ids, folders };
}

async function download(ids, folders) {
  if (ids.length) {
    const res = await call('download:files', ids);
    if (!res.ok) return toast(res.error);
    if (!res.dir) return;
  }
  for (const f of folders) {
    const res = await call('download:folder', f);
    if (!res.ok) return toast(res.error);
  }
}

async function bulk(act) {
  const { ids, folders } = selection();
  if (act === 'clear') {
    view.selected.clear();
    return render();
  }
  if (act === 'download') return download(ids, folders);

  if (act === 'rename') {
    if (ids.length === 1) {
      const file = view.files.find((f) => f.id === ids[0]);
      await modal({
        title: 'Rename file',
        fields: [{ name: 'name', label: 'Name', value: file.name }],
        ok: 'Rename',
        onSubmit: ({ name }) => run('drive:updateFile', file.id, { name }),
      });
    } else if (folders.length === 1) {
      const from = folders[0];
      await modal({
        title: 'Rename folder',
        fields: [{ name: 'name', label: 'Name', value: baseName(from) }],
        ok: 'Rename',
        onSubmit: ({ name }) => {
          const clean = name.replace(/[\\/]/g, ' ').trim();
          if (!clean) return 'Give the folder a name.';
          const to = join(parentOf(from), clean);
          if (to !== from && view.folders.includes(to)) return 'A folder with that name already exists.';
          return run('drive:moveFolder', from, to);
        },
      });
    }
    return;
  }

  if (act === 'move') {
    const blocked = (p) => folders.some((f) => p === f || p.startsWith(f + '/'));
    const options = ['/', ...view.folders].filter((p) => !blocked(p)).map((p) => ({ value: p, label: p === '/' ? 'My Drive' : 'My Drive' + p.replace(/\//g, ' / ') }));
    await modal({
      title: `Move ${view.selected.size} item${view.selected.size === 1 ? '' : 's'}`,
      fields: [{ name: 'dest', label: 'Move to', type: 'select', options, value: '/' }],
      ok: 'Move',
      onSubmit: async ({ dest }) => {
        for (const id of ids) {
          const err = await run('drive:updateFile', id, { folder: dest });
          if (err) return err;
        }
        for (const f of folders) {
          const to = join(dest, baseName(f));
          if (to === f) continue;
          if (view.folders.includes(to)) return `"${baseName(f)}" already exists there.`;
          const err = await run('drive:moveFolder', f, to);
          if (err) return err;
        }
        return null;
      },
    });
    view.selected.clear();
    return render();
  }

  if (act === 'delete') {
    const inside = view.files.filter((f) => folders.some((d) => f.folder === d || f.folder.startsWith(d + '/'))).length;
    const total = ids.length + inside;
    await modal({
      title: 'Delete permanently?',
      text: `${total} file${total === 1 ? '' : 's'}${folders.length ? ` and ${folders.length} folder${folders.length === 1 ? '' : 's'}` : ''} will be removed from Telegram. This cannot be undone.`,
      ok: 'Delete',
      danger: true,
      onSubmit: async () => {
        if (ids.length) {
          const err = await run('drive:deleteFiles', ids);
          if (err) return err;
        }
        for (const f of folders) {
          const err = await run('drive:deleteFolder', f);
          if (err) return err;
        }
        return null;
      },
    });
  }
}

// ---------- transfers ----------

const transfers = new Map();
// The round button at the bottom right shows and hides the list. The choice is remembered.
let transfersShown = true;
try {
  transfersShown = localStorage.getItem('transfersShown') !== '0';
} catch {}

function renderTransfers() {
  const all = [...transfers.values()];
  $('transfers').hidden = !transfersShown;
  const running = (t) => t.status === 'active' || t.status === 'queued' || t.status === 'waiting';
  const active = all.filter(running).length;
  const pausedCount = all.filter((t) => t.status === 'paused').length;
  const offline = all.some((t) => t.status === 'waiting');
  $('transfers-toggle').classList.toggle('on', transfersShown);
  $('transfers-toggle').classList.toggle('busy', active > 0);
  $('transfers-badge').hidden = active === 0;
  $('transfers-badge').textContent = active > 99 ? '99+' : String(active);
  $('transfers-title').textContent = offline ? 'Waiting for internet...'
    : !all.length ? 'No uploads or downloads'
    : active ? `${active} transfer${active === 1 ? '' : 's'} in progress`
    : pausedCount ? `${pausedCount} transfer${pausedCount === 1 ? '' : 's'} paused` : 'Transfers finished';
  $('transfers-list').replaceChildren(
    ...all.reverse().map((t) => {
      const pct = Math.round(t.progress * 100) + '%';
      const speed = fmtSpeed(t.speed);
      const label =
        t.status === 'error' ? t.error
        : t.status === 'done' ? (t.kind === 'download' ? 'Downloaded' : 'Uploaded')
        : t.status === 'cancelled' ? 'Cancelled'
        : t.status === 'paused' ? (t.progress > 0 ? `Paused at ${pct}` : 'Paused')
        : t.status === 'waiting' ? `No internet, continues from ${pct}`
        : t.status === 'queued' ? 'Waiting'
        : t.status === 'active' && speed ? `${pct} · ${speed}`
        : pct;
      // The size under the bar: how much is done out of the whole file.
      const part = t.progress > 0 && t.progress < 1 && (t.status === 'active' || t.status === 'paused' || t.status === 'waiting');
      const sizeText = !t.size ? '' : part ? fmtSize(t.progress * t.size) + ' of ' + fmtSize(t.size) : fmtSize(t.size);
      const bar = h('i');
      bar.style.width = (t.status === 'done' || t.status === 'error' ? 100 : t.progress * 100) + '%';
      // Uploads can be cancelled at any point; downloads only while queued.
      const stoppable = t.status === 'queued' || t.status === 'paused' || running(t);
      const side = [h('span', { title: label }, label)];
      // Pause: any transfer still waiting, and an upload at any point. Resume: a paused one.
      if (t.status === 'paused') {
        side.push(h('button', { class: 'tr-x tr-go', title: 'Resume', 'aria-label': 'Resume ' + t.name, onclick: () => run('transfer:resume', t.tid) }, '\u25B6'));
      } else if (t.status === 'queued' || (t.kind === 'upload' && running(t))) {
        side.push(h('button', { class: 'tr-x tr-go', title: 'Pause', 'aria-label': 'Pause ' + t.name, onclick: () => run('transfer:pause', t.tid) }, '\u23F8'));
      }
      if (stoppable) {
        side.push(h('button', {
          class: 'tr-x', title: 'Cancel', 'aria-label': 'Cancel ' + t.name,
          onclick: () => run('transfer:cancel', t.tid),
        }, '✕'));
      }
      return h('div', { class: 'tr ' + t.status },
        h('div', { class: 'line' }, h('span', { title: t.name }, (t.kind === 'download' ? '↓ ' : '↑ ') + t.name), ...side),
        h('div', { class: 'bar' }, bar),
        sizeText ? h('div', { class: 'tr-size' }, sizeText) : '');
    })
  );
}

// An update found at startup: cover the window with a progress bar until the
// app restarts itself into the new version.
function showUpdate(u) {
  if (u.state === 'none') { $('update').hidden = true; return; }
  const pct = Math.max(0, Math.min(100, u.percent | 0));
  $('update-title').textContent = u.version ? `Updating to SkyStash ${u.version}` : 'Updating SkyStash';
  $('update-text').textContent = u.state === 'installing' ? 'Installing. The app will reopen by itself.' : `Downloading… ${pct}%`;
  $('update-fill').style.width = pct + '%';
  $('update').hidden = false;
}

window.api.on((channel, payload) => {
  if (channel === 'update') {
    showUpdate(payload);
  } else if (channel === 'transfer') {
    transfers.set(payload.tid, payload);
    renderTransfers();
  } else if (channel === 'changed') {
    setDrive(payload);
  } else if (channel === 'me') {
    acct.me = payload;
    $('account-name').textContent = payload.name || 'Settings';
  } else if (channel === 'owner') {
    acct.owner = payload.owner;
  } else if (channel === 'notice') {
    thumbs.clear();
    toast(payload);
  } else if (channel === 'login') {
    // A wrong code arrives as an error followed by a fresh prompt: keep the
    // message visible on the new prompt.
    if (payload.error) loginError = payload.error;
    if (payload.step) showLogin(payload.step);
    $('auth-error').textContent = loginError;
    if (payload.step) loginError = '';
  }
});

// ---------- wiring ----------

$('btn-upload').onclick = () => call('upload:pick', view.cwd);
$('btn-refresh').onclick = refresh;
$('btn-view').onclick = () => {
  view.mode = view.mode === 'grid' ? 'list' : 'grid';
  localStorage.setItem('view', view.mode);
  render();
};
$('btn-mkdir').onclick = () =>
  modal({
    title: 'New folder',
    fields: [{ name: 'name', label: 'Folder name', value: 'New folder' }],
    ok: 'Create',
    onSubmit: ({ name }) => run('drive:mkdir', view.cwd, name),
  });
// ---------- settings ----------

const lockNow = () => run('vault:lock');
const signOut = () =>
  modal({
    title: 'Sign out of Telegram?',
    text: 'Your files stay in Telegram. Sign in again with your phone number to get back to them.',
    ok: 'Sign out',
    onSubmit: () => run('logout'),
  });
const uninstallApp = () =>
  modal({
    title: 'Uninstall SkyStash?',
    text: 'SkyStash and its shortcuts will be removed from this PC. Your files stay safe in your Telegram account.',
    fields: [{
      name: 'keep', label: 'Your sign-in and password on this PC', type: 'select', value: 'keep',
      options: [
        { value: 'keep', label: 'Keep them, for when I install SkyStash again' },
        { value: 'remove', label: 'Remove them too' },
      ],
    }],
    ok: 'Uninstall',
    danger: true,
    onSubmit: async ({ keep }) => {
      const r = await call('app:uninstall', keep === 'keep');
      if (!r.ok) return r.error;
      toast('SkyStash is being removed. Goodbye!');
      return null;
    },
  });
const changePassword = () =>
  modal({
    title: 'Change app password',
    fields: [
      { name: 'old', label: 'Current password', type: 'password' },
      { name: 'a', label: 'New password', type: 'password' },
      { name: 'b', label: 'Repeat new password', type: 'password' },
    ],
    ok: 'Change',
    onSubmit: ({ old, a, b }) => (a !== b ? 'The two new passwords do not match.' : run('vault:change', old, a)),
  }).then((v) => v && toast('Password changed.'));

// Owner only: swap in different Telegram developer keys (e.g. after the old
// one is disabled). Signs out so the new key takes effect at next sign-in.
const editKeys = () =>
  modal({
    title: 'Replace API keys',
    text: 'Enter a different Telegram API ID and hash. You will sign in again after saving. This changes only this copy of the app, not other people’s.',
    fields: [
      { name: 'id', label: 'API ID', value: acct.apiId || '' },
      { name: 'hash', label: 'API hash', value: '' },
    ],
    ok: 'Save and sign in again',
    onSubmit: ({ id, hash }) => run('keys:replace', id, hash),
  });

// Shown once after an update: the short list of what changed.
function showNews(news) {
  $('modal-title').textContent = `What's new in SkyStash ${news.version}`;
  $('modal-text').textContent = '';
  $('modal-error').textContent = '';
  $('modal-ok').hidden = true;
  $('modal-cancel').textContent = 'Got it';
  $('modal-body').replaceChildren(h('ul', { class: 'news' }, news.items.map((t) => h('li', {}, t))));
  $('modal-cancel').onclick = closeSettings;
  $('modal-form').onsubmit = (e) => { e.preventDefault(); closeSettings(); };
  $('modal').hidden = false;
}

// Encryption before upload. The first time it asks for a passphrase; after
// that the row just switches it on and off.
const ENC_WARNING = 'Files you upload from now on are scrambled on this computer first, so only someone with this passphrase can read them. '
  + 'If you forget the passphrase, those files cannot be recovered by anyone. File names and sizes are not hidden, and encrypted files have no preview picture.';

async function encryptionSetting() {
  const enc = view.enc || {};
  if (enc.ready) {
    const err = await run('enc:on', !enc.on);
    toast(err || (enc.on ? 'Encryption is off. New uploads are not encrypted.' : 'Encryption is on for new uploads.'));
    return;
  }
  if (enc.used) {
    await modal({
      title: 'Encryption passphrase',
      text: 'This drive has encrypted files. Enter the passphrase they were made with to open them and to encrypt new uploads.',
      fields: [{ name: 'pass', label: 'Passphrase', type: 'password' }],
      ok: 'Unlock encrypted files',
      onSubmit: ({ pass }) => run('enc:set', pass),
    });
    return;
  }
  await modal({
    title: 'Encrypt uploads',
    text: ENC_WARNING,
    fields: [
      { name: 'pass', label: 'New passphrase (8 characters or more)', type: 'password' },
      { name: 'again', label: 'Type it again', type: 'password' },
    ],
    ok: 'Turn on encryption',
    onSubmit: ({ pass, again }) => (pass !== again ? 'The two passphrases do not match.' : run('enc:set', pass)),
  });
}

// Settings -> Connect an AI tool. Claude gets a one-click button; every
// linked tool is listed with a Remove button; other tools get the address.
async function openConnect() {
  const res = await call('mcp:info');
  if (!res.ok) return toast(res.error);
  const draw = (m) => {
    $('modal-title').textContent = 'Connect an AI tool';
    $('modal-text').textContent = '';
    $('modal-error').textContent = m.error || '';
    $('modal-ok').hidden = true;
    $('modal-cancel').textContent = 'Close';
    const change = async (channel, done, ...args) => {
      $('modal-error').textContent = '';
      const r = await call(channel, ...args);
      if (!r.ok) return ($('modal-error').textContent = r.error);
      draw(r.mcp);
      if (done) toast(done);
    };
    const title = (text) => h('div', { class: 'set-head' }, text);
    const rows = [];
    rows.push(h('div', { class: 'set-note' },
      'Let an AI coding tool on this computer save your projects to SkyStash. It can save, list and restore projects. It cannot delete anything, and it only works while SkyStash is open and unlocked.'));

    // One click for each tool SkyStash knows.
    rows.push(title('Connect with one click'));
    for (const t of m.tools) {
      if (t.linked) {
        rows.push(h('div', { class: 'linked-row' },
          h('div', {}, h('div', { class: 'set-label ok' }, t.label + ' is connected'),
            h('div', { class: 'set-desc' }, 'Start a new session in ' + t.label + ', then say: save this project to SkyStash')),
          h('button', { type: 'button', onclick: () => change('mcp:unlink', t.label + ' is disconnected', (m.linked.find((g) => g.name === t.grant) || {}).at) }, 'Disconnect')));
      } else if (t.found) {
        rows.push(settingRow('Connect ' + t.label, t.desc,
          () => change('mcp:connectTool', t.label + ' is connected. Start a new session in it to use it.', t.id)));
      } else {
        rows.push(h('div', { class: 'linked-row off' },
          h('div', {}, h('div', { class: 'set-label' }, t.label), h('div', { class: 'set-desc' }, 'Not found on this computer'))));
      }
    }

    // Saving by itself.
    rows.push(title('Save by itself'));
    if (m.rule.found) {
      rows.push(settingRow(
        m.rule.on ? 'Claude saves when it finishes: On' : 'Claude saves when it finishes: Off',
        m.rule.on ? 'Claude backs up the project to SkyStash after each piece of work. Click to turn off.' : 'Adds one rule to Claude\'s own instructions. Click to turn on.',
        () => change('mcp:rule', m.rule.on ? 'Claude no longer saves by itself' : 'Claude will save when it finishes', !m.rule.on)));
    }
    {
      const area = h('textarea', { class: 'copy-box', readonly: true, rows: 3, spellcheck: 'false' });
      area.value = m.rule.text;
      const copy = h('button', { type: 'button', class: 'copy-btn', onclick: async () => {
        try {
          await navigator.clipboard.writeText(m.rule.text);
        } catch {
          area.select();
          document.execCommand('copy');
        }
        toast('Copied');
      } }, 'Copy');
      rows.push(h('div', { class: 'copy-wrap' }, h('div', { class: 'set-desc' }, 'For other tools: paste this into the tool\'s rules or custom instructions'), area, copy));
    }

    // Everything that is linked right now.
    rows.push(title('Linked tools'));
    if (m.linked.length) {
      for (const g of m.linked) {
        rows.push(h('div', { class: 'linked-row' },
          h('div', {}, h('div', { class: 'set-label' }, g.name), h('div', { class: 'set-desc' }, 'Linked ' + fmtDate(g.at))),
          h('button', { type: 'button', onclick: () => change('mcp:unlink', g.name + ' was removed', g.at) }, 'Remove')));
      }
    } else {
      rows.push(h('div', { class: 'set-note' }, 'No tool is linked yet.'));
    }

    // Other tools: the address, and Allow / Deny when they ask.
    rows.push(title('Other AI tools'));
    rows.push(settingRow(
      m.on ? 'AI connector: On' : 'AI connector: Off',
      m.on ? (m.running ? 'Listening on this computer only. Click to turn off.' : 'Could not start. See the message below.') : 'Click to turn on',
      () => change('mcp:set', '', !m.on)));
    if (m.on) {
      const box = (label, value) => {
        const area = h('textarea', { class: 'copy-box', readonly: true, rows: value.length > 60 ? 2 : 1, spellcheck: 'false' });
        area.value = value;
        const copy = h('button', { type: 'button', class: 'copy-btn', onclick: async () => {
          try {
            await navigator.clipboard.writeText(value);
          } catch {
            area.select();
            document.execCommand('copy');
          }
          toast('Copied');
        } }, 'Copy');
        return h('div', { class: 'copy-wrap' }, h('div', { class: 'set-desc' }, label), area, copy);
      };
      rows.push(box('Add this address in the tool as an MCP server (HTTP)', m.url));
      rows.push(h('div', { class: 'set-note' }, 'When the tool asks to sign in, SkyStash shows an Allow / Deny box. Click Allow and it appears under Linked tools.'));
      rows.push(box('For a tool that cannot ask: send this header instead', 'Authorization: Bearer ' + m.token));
    }
    rows.push(h('div', { class: 'set-note' },
      'Projects are stored as they are, in a folder named after the AI tool. Dependency folders, .gitignore entries and .env files are left out. Keep other secrets out of projects you save.'));
    if (m.linked.length) rows.push(settingRow('Unlink all tools', 'Every linked tool stops working until you link it again', () => change('mcp:newToken', 'All tools were unlinked')));
    $('modal-body').replaceChildren(...rows);
    $('modal-cancel').onclick = closeSettings;
    $('modal-form').onsubmit = (e) => { e.preventDefault(); closeSettings(); };
    $('modal').hidden = false;
  };
  draw(res.mcp);
}

// The Projects page: every project an AI tool saved, with Restore, and the
// older versions kept for it.
function fmtStamp(stamp) {
  const m = /^(\d{4})-(\d\d)-(\d\d) (\d\d)\.(\d\d)\.(\d\d)$/.exec(stamp);
  if (!m) return stamp;
  return new Date(+m[1], +m[2] - 1, +m[3], +m[4], +m[5], +m[6]).toLocaleString(undefined, { year: 'numeric', month: 'short', day: 'numeric', hour: '2-digit', minute: '2-digit' });
}
async function openProjects() {
  const res = await call('projects:list');
  if (!res.ok) return toast(res.error);
  const shown = new Set(); // projects whose history is open
  const restore = async (p, stamp) => {
    $('modal-error').textContent = '';
    const r = await call('projects:restore', p.folder, stamp || null);
    if (!r.ok) return ($('modal-error').textContent = r.error);
    if (r.dir) toast('Restoring ' + r.files + ' file' + (r.files === 1 ? '' : 's') + ' into ' + r.dir);
  };
  const draw = () => {
    $('modal-title').textContent = 'Projects';
    $('modal-text').textContent = '';
    $('modal-error').textContent = '';
    $('modal-ok').hidden = true;
    $('modal-cancel').textContent = 'Close';
    const rows = [];
    if (!res.projects.length) {
      rows.push(h('div', { class: 'set-note' }, 'No projects yet. Connect an AI tool in Settings, then tell it: save this project to SkyStash.'));
    }
    for (const p of res.projects) {
      const n = p.versions.length;
      rows.push(h('div', { class: 'project' },
        h('div', { class: 'project-top' },
          h('div', { class: 'project-info' },
            h('div', { class: 'set-label' }, p.name),
            h('div', { class: 'set-desc' }, p.top + ' \u00B7 ' + p.files + ' file' + (p.files === 1 ? '' : 's') + ' \u00B7 ' + fmtSize(p.size) + ' \u00B7 saved ' + fmtDate(p.last))),
          h('button', { type: 'button', onclick: () => { closeSettings(); go(p.folder); } }, 'Open'),
          h('button', { type: 'button', class: 'primary', onclick: () => restore(p) }, 'Restore')),
        n ? h('button', { type: 'button', class: 'link', onclick: () => { if (shown.has(p.folder)) shown.delete(p.folder); else shown.add(p.folder); draw(); } },
          (shown.has(p.folder) ? 'Hide' : 'Show') + ' older versions (' + n + ')') : h('div', { class: 'set-desc' }, 'No older versions yet'),
        ...(shown.has(p.folder) ? p.versions.map((v) => h('div', { class: 'version' },
          h('div', {}, h('div', {}, 'Before the save of ' + fmtStamp(v.stamp)), h('div', { class: 'set-desc' }, v.files + ' file' + (v.files === 1 ? '' : 's') + ' changed in that save')),
          h('button', { type: 'button', onclick: () => restore(p, v.stamp) }, 'Restore'))) : [])));
    }
    if (res.projects.length) rows.push(h('div', { class: 'set-note' }, 'Restore asks where to put the project and never overwrites a folder that has files. The last 5 versions of each project are kept.'));
    $('modal-body').replaceChildren(...rows);
    $('modal-cancel').onclick = closeSettings;
    $('modal-form').onsubmit = (e) => { e.preventDefault(); closeSettings(); };
    $('modal').hidden = false;
  };
  draw();
}
$('btn-projects').onclick = openProjects;

function closeSettings() {
  $('modal').hidden = true;
  $('modal-ok').hidden = false;
  $('modal-cancel').textContent = 'Cancel';
  $('modal-form').onsubmit = null;
}

function settingRow(label, desc, onClick, danger) {
  return h('button', { type: 'button', class: 'set-row' + (danger ? ' danger' : ''), onclick: onClick },
    h('span', { class: 'set-label' }, label),
    desc ? h('span', { class: 'set-desc' }, desc) : null);
}

function openSettings() {
  $('modal-title').textContent = 'Settings';
  $('modal-text').textContent = '';
  $('modal-error').textContent = '';
  $('modal-ok').hidden = true;
  $('modal-cancel').textContent = 'Close';
  const rows = [];
  if (acct.me) {
    rows.push(h('div', { class: 'set-account' },
      h('div', { class: 'set-label' }, acct.me.name),
      h('div', { class: 'set-desc' }, acct.me.phone)));
  }
  rows.push(h('div', { class: 'set-note' },
    `${view.files.length} file${view.files.length === 1 ? '' : 's'} · ${fmtSize(view.used) || '0 B'} stored in Telegram`));
  rows.push(settingRow('Change app password', 'The password that unlocks this app', () => { closeSettings(); changePassword(); }));
  const enc = view.enc || {};
  rows.push(settingRow(
    enc.on ? 'Encrypt uploads: On' : 'Encrypt uploads: Off',
    enc.ready
      ? (enc.on ? 'New uploads are encrypted with your passphrase. Click to turn off.' : 'Click to encrypt new uploads again.')
      : (enc.used ? 'Enter your passphrase to open your encrypted files' : 'Scramble files on this computer before they are uploaded'),
    () => { closeSettings(); encryptionSetting(); }));
  const limitRow = settingRow('Speed limit', 'Limit how fast uploads and downloads go', () => { closeSettings(); speedLimits(); });
  rows.push(limitRow);
  call('limits:get').then((r) => {
    if (r.ok) limitRow.querySelector('.set-desc').textContent = 'Upload: ' + fmtLimit(r.limits.up) + ' \u00B7 Download: ' + fmtLimit(r.limits.down);
  });
  const aiRow = settingRow('Connect an AI tool', 'Let Claude Code and other AI tools save your projects here', () => { closeSettings(); openConnect(); });
  rows.push(aiRow);
  // Say on the row itself which tools are linked.
  call('mcp:info').then((r) => {
    if (!r.ok) return;
    const names = r.mcp.linked.map((g) => g.name);
    aiRow.querySelector('.set-desc').textContent = names.length ? 'Linked: ' + names.join(', ') : 'Nothing linked yet. Let Claude and other AI tools save your projects here.';
  });
  rows.push(settingRow('Lock now', 'Hide your files until the password is entered again', () => { closeSettings(); lockNow(); }));
  if (acct.owner) {
    rows.push(settingRow('API keys (owner)', 'Replace this app’s Telegram developer keys', () => { closeSettings(); editKeys(); }));
  }
  rows.push(settingRow('Sign out of Telegram', 'Your files stay safe in your Telegram account', () => { closeSettings(); signOut(); }, true));
  // Only the Rust version installs itself, so only it can uninstall.
  if (window.api.native) {
    call('app:info').then((r) => {
      if (!r.ok || !r.installed || $('modal').hidden) return;
      $('modal-body').append(settingRow('Uninstall SkyStash', 'Remove the app and its shortcuts from this PC', () => { closeSettings(); uninstallApp(); }, true));
    });
  }
  $('modal-body').replaceChildren(...rows);
  $('modal-cancel').onclick = closeSettings;
  $('modal-form').onsubmit = (e) => { e.preventDefault(); closeSettings(); };
  $('modal').hidden = false;
}

$('btn-settings').onclick = openSettings;

$('bulk').addEventListener('click', (e) => {
  const act = e.target.dataset && e.target.dataset.act;
  if (act) bulk(act);
});
$('search').addEventListener('input', (e) => {
  view.query = e.target.value.trim();
  view.selected.clear();
  render();
});
$('transfers-toggle').onclick = () => {
  transfersShown = !transfersShown;
  try {
    localStorage.setItem('transfersShown', transfersShown ? '1' : '0');
  } catch {}
  renderTransfers();
};
renderTransfers();
$('transfers-clear').onclick = () => {
  for (const [tid, t] of transfers) {
    if (t.status === 'done' || t.status === 'error' || t.status === 'cancelled') transfers.delete(tid);
  }
  renderTransfers();
};
$('list').addEventListener('keydown', (e) => {
  if (e.key === 'Delete' && view.selected.size) bulk('delete');
  const mod = e.ctrlKey || e.metaKey;
  if (e.key === 'a' && mod) {
    e.preventDefault();
    selectAll();
  }
  if (e.key === 'c' && mod) setClip('copy');
  if (e.key === 'x' && mod) setClip('cut');
  if (e.key === 'v' && mod) paste();
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') hideMenu();
  if (e.key === 'Escape' && !$('modal').hidden) $('modal-cancel').click();
});

// drag and drop from the desktop
let dragDepth = 0;
const hasFiles = (e) => e.dataTransfer && [...e.dataTransfer.types].includes('Files');
window.addEventListener('dragenter', (e) => {
  if (!hasFiles(e) || $('drive').hidden) return;
  dragDepth++;
  $('drop').hidden = false;
});
window.addEventListener('dragleave', () => {
  dragDepth = Math.max(0, dragDepth - 1);
  if (!dragDepth) $('drop').hidden = true;
});
window.addEventListener('dragover', (e) => e.preventDefault());
window.addEventListener('drop', (e) => {
  e.preventDefault();
  dragDepth = 0;
  $('drop').hidden = true;
  if ($('drive').hidden || !e.dataTransfer) return;
  const paths = [...e.dataTransfer.files].map((f) => window.api.pathFor(f)).filter(Boolean);
  if (paths.length) call('upload:paths', paths, view.cwd);
});

call('state').then(setState);
