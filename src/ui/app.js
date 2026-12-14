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

function render() {
  // breadcrumbs
  const crumbs = [h('button', { onclick: () => go('/') }, 'My Drive')];
  let acc = '';
  for (const part of view.cwd.split('/').filter(Boolean)) {
    acc += '/' + part;
    const target = acc;
    crumbs.push(h('span', {}, '›'), h('button', { onclick: () => go(target) }, part));
  }
  $('crumbs').replaceChildren(...crumbs);

  // folder tree
  const tree = [h('button', { class: view.cwd === '/' ? 'on' : '', onclick: () => go('/') }, 'My Drive')];
  for (const p of view.folders) {
    const depth = p.split('/').length - 1;
    const b = h('button', { class: view.cwd === p ? 'on' : '', title: p, onclick: () => go(p) }, baseName(p));
    b.style.paddingLeft = 8 + depth * 14 + 'px';
    tree.push(b);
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
      class: (grid ? 'tile' : 'item') + (view.selected.has(key) ? ' sel' : ''),
      onclick: (e) => {
        if (!e.ctrlKey && !e.metaKey) view.selected.clear();
        if (view.selected.has(key)) view.selected.delete(key);
        else view.selected.add(key);
        render();
      },
      ondblclick: open,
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
    rows.push(row('d:' + p, folderIcon(), baseName(p), view.query ? parentOf(p) : '', '', '', () => go(p)));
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

function renderTransfers() {
  const all = [...transfers.values()];
  $('transfers').hidden = all.length === 0;
  const running = (t) => t.status === 'active' || t.status === 'queued' || t.status === 'waiting';
  const active = all.filter(running).length;
  const offline = all.some((t) => t.status === 'waiting');
  $('transfers-title').textContent = offline ? 'Waiting for internet...'
    : active ? `${active} transfer${active === 1 ? '' : 's'} in progress` : 'Transfers finished';
  $('transfers-list').replaceChildren(
    ...all.reverse().map((t) => {
      const pct = Math.round(t.progress * 100) + '%';
      const speed = fmtSpeed(t.speed);
      const label =
        t.status === 'error' ? t.error
        : t.status === 'done' ? (t.kind === 'download' ? 'Downloaded' : 'Uploaded')
        : t.status === 'cancelled' ? 'Cancelled'
        : t.status === 'waiting' ? `No internet, continues from ${pct}`
        : t.status === 'queued' ? 'Waiting'
        : t.status === 'active' && speed ? `${pct} · ${speed}`
        : pct;
      const bar = h('i');
      bar.style.width = (t.status === 'done' || t.status === 'error' ? 100 : t.progress * 100) + '%';
      // Uploads can be cancelled at any point; downloads only while queued.
      const stoppable = t.status === 'queued' || (t.kind === 'upload' && running(t));
      const side = [h('span', { title: label }, label)];
      if (stoppable) {
        side.push(h('button', {
          class: 'tr-x', title: 'Cancel', 'aria-label': 'Cancel ' + t.name,
          onclick: () => run('transfer:cancel', t.tid),
        }, '✕'));
      }
      return h('div', { class: 'tr ' + t.status },
        h('div', { class: 'line' }, h('span', { title: t.name }, (t.kind === 'download' ? '↓ ' : '↑ ') + t.name), ...side),
        h('div', { class: 'bar' }, bar));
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
  rows.push(settingRow('Lock now', 'Hide your files until the password is entered again', () => { closeSettings(); lockNow(); }));
  if (acct.owner) {
    rows.push(settingRow('API keys (owner)', 'Replace this app’s Telegram developer keys', () => { closeSettings(); editKeys(); }));
  }
  rows.push(settingRow('Sign out of Telegram', 'Your files stay safe in your Telegram account', () => { closeSettings(); signOut(); }, true));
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
$('transfers-clear').onclick = () => {
  for (const [tid, t] of transfers) {
    if (t.status === 'done' || t.status === 'error' || t.status === 'cancelled') transfers.delete(tid);
  }
  renderTransfers();
};
$('list').addEventListener('keydown', (e) => {
  if (e.key === 'Delete' && view.selected.size) bulk('delete');
  if (e.key === 'a' && (e.ctrlKey || e.metaKey)) {
    e.preventDefault();
    const { folders, files } = visible();
    folders.forEach((p) => view.selected.add('d:' + p));
    files.forEach((f) => view.selected.add('f:' + f.id));
    render();
  }
});
document.addEventListener('keydown', (e) => {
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
