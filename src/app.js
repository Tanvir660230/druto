'use strict';
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const dialog = window.__TAURI__.dialog;
const { t, tb, setLang } = window.I18N;

// Where Druto lives online. Fill in the store links once the extension is published.
const LINKS = {
  site: 'https://github.com/Tanvir660230/druto',
  issues: 'https://github.com/Tanvir660230/druto/issues/new',
  extHelp: 'https://github.com/Tanvir660230/druto#browser-extension',
  chrome: '',
  edge: '',
  firefox: '',
};

const $ = (s) => document.querySelector(s);
const state = {
  list: [],
  settings: null,
  queueRunning: false,
  live: new Map(), // id -> { speed, conns, downloaded, segments, phase, files }
  filter: 'all',
  selected: new Set(),
  anchor: null,
  focus: null,
  search: '',
  sort: JSON.parse(localStorage.getItem('sort') || 'null') || { key: 'added', dir: -1 },
  pendingAdd: null, // extra data from the browser (cookies, referer…) for the open add dialog
  requests: [], // more browser downloads waiting for the add dialog
  info: null,
  spark: [],
};

const FILTERS = [
  { group: 'Downloads' },
  { id: 'all', label: 'All', icon: 'i-list' },
  { id: 'active', label: 'Downloading', icon: 'i-down' },
  { id: 'queue', label: 'Queue', icon: 'i-clock' },
  { id: 'done', label: 'Finished', icon: 'i-check' },
  { id: 'failed', label: 'Failed', icon: 'i-alert' },
  { group: 'File types' },
  { id: 'Video', label: 'Video', icon: 'i-video' },
  { id: 'Music', label: 'Music', icon: 'i-music' },
  { id: 'Compressed', label: 'Compressed', icon: 'i-zip' },
  { id: 'Programs', label: 'Programs', icon: 'i-app' },
  { id: 'Documents', label: 'Documents', icon: 'i-doc' },
  { id: 'Images', label: 'Images', icon: 'i-image' },
  { id: 'Torrents', label: 'Torrents', icon: 'i-magnet' },
  { id: 'Other', label: 'Other', icon: 'i-file' },
];
const CAT_ICON = { Video: 'i-video', Music: 'i-music', Compressed: 'i-zip', Programs: 'i-app', Documents: 'i-doc', Images: 'i-image', Torrents: 'i-magnet', Other: 'i-file' };

/* ---------- formatting ---------- */
function fmtBytes(n) {
  if (n == null) return '—';
  const u = ['B', 'KB', 'MB', 'GB', 'TB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n >= 100 || i === 0 ? Math.round(n) : n.toFixed(1)} ${u[i]}`;
}
const fmtSpeed = (b) => `${fmtBytes(b || 0)}/s`;
function fmtEta(sec) {
  if (!isFinite(sec) || sec <= 0) return '—';
  if (sec < 60) return t('{n} s', { n: Math.ceil(sec) });
  if (sec < 3600) return t('{m} min {s} s', { m: Math.floor(sec / 60), s: Math.round(sec % 60) });
  const h = Math.floor(sec / 3600);
  return h >= 48 ? t('{n} days', { n: Math.round(h / 24) }) : t('{h} h {m} min', { h, m: Math.round((sec % 3600) / 60) });
}
function host(url) { try { return new URL(url).hostname.replace(/^www\./, ''); } catch { return ''; } }
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

// The toast is a popover: showing it again puts it on top of any dialog opened since.
const toastOpen = () => $('#toast').matches(':popover-open');
function toast(msg, ms = 3200) {
  const el = $('#toast');
  el.textContent = msg;
  if (toastOpen()) el.hidePopover();
  el.showPopover();
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { if (toastOpen()) el.hidePopover(); }, ms);
}
async function call(cmd, args) {
  try { return await invoke(cmd, args); } catch (e) { toast(tb(String(e)), 6000); throw e; }
}
const openUrl = (url) => url && invoke('open_url', { url }).catch((e) => toast(String(e)));

/* ---------- language and theme ---------- */
function effectiveLang() {
  const l = state.settings?.language;
  if (l) return l;
  return /^bn/i.test(navigator.language || '') ? 'bn' : 'en';
}
function applyLang() {
  const lang = effectiveLang();
  setLang(lang);
  document.documentElement.lang = lang;
  for (const el of document.querySelectorAll('[data-i18n]')) {
    if (el.dataset.en == null) el.dataset.en = el.textContent.trim();
    el.textContent = t(el.dataset.en);
  }
  for (const el of document.querySelectorAll('[data-i18n-ph]')) el.placeholder = t(el.dataset.i18nPh);
  // Static labels and tooltips; rows and menus are rendered with t() already.
  for (const el of document.querySelectorAll('[aria-label], [title]')) {
    if (el.closest('#rows, #detail, #filters, #menu, #empty, #addProbe, #addNotice')) continue;
    for (const [attr, key] of [['aria-label', 'enLabel'], ['title', 'enTitle']]) {
      if (!el.hasAttribute(attr)) continue;
      if (el.dataset[key] == null) el.dataset[key] = el.getAttribute(attr);
      el.setAttribute(attr, t(el.dataset[key]));
    }
  }
  $('#sLang').options[0].textContent = t('Windows language');
  invoke('set_ui_language', { lang }).catch(() => {});
}
function applyTheme() {
  const th = state.settings?.theme || 'system';
  if (th === 'system') document.documentElement.removeAttribute('data-theme');
  else document.documentElement.dataset.theme = th;
}

/* ---------- derived ---------- */
function downloaded(d) { return state.live.get(d.id)?.downloaded ?? d.downloaded; }
function progressOf(d) {
  if (d.status === 'done') return 1;
  return d.size ? Math.min(1, downloaded(d) / d.size) : 0;
}
function matches(d, filter = state.filter, search = state.search) {
  const f = filter;
  if (f === 'active' && d.status !== 'running') return false;
  if (f === 'queue' && !(d.status === 'waiting' || (d.status === 'paused' && !d.immediate))) return false;
  if (f === 'done' && d.status !== 'done') return false;
  if (f === 'failed' && d.status !== 'failed') return false;
  if (CAT_ICON[f] && d.category !== f) return false;
  if (search) {
    const q = search.toLowerCase();
    if (!d.fileName.toLowerCase().includes(q) && !d.url.toLowerCase().includes(q)) return false;
  }
  return true;
}
const STATUS_ORDER = { running: 0, waiting: 1, paused: 2, failed: 3, done: 4 };
function visible() {
  const { key, dir } = state.sort;
  const cmp = {
    added: (a, b) => a.addedAt - b.addedAt,
    name: (a, b) => a.fileName.localeCompare(b.fileName, undefined, { numeric: true, sensitivity: 'base' }),
    size: (a, b) => (a.size || 0) - (b.size || 0),
    progress: (a, b) => progressOf(a) - progressOf(b),
    speed: (a, b) => (state.live.get(a.id)?.speed || 0) - (state.live.get(b.id)?.speed || 0),
    status: (a, b) => STATUS_ORDER[a.status] - STATUS_ORDER[b.status],
  }[key] || ((a, b) => a.addedAt - b.addedAt);
  return state.list.filter((d) => matches(d)).sort((a, b) => dir * cmp(a, b) || b.addedAt - a.addedAt);
}
const running = () => state.list.filter((d) => d.status === 'running').length;

/* ---------- sidebar ---------- */
function renderFilters() {
  $('#filters').innerHTML = FILTERS.map((f) => {
    if (f.group) return `<div class="nav-group">${esc(t(f.group))}</div>`;
    const n = state.list.filter((d) => matches(d, f.id, '')).length;
    return `<button class="nav-item" data-f="${f.id}" aria-current="${state.filter === f.id}" title="${esc(t(f.label))}">
      <svg><use href="#${f.icon}"/></svg><span class="lbl">${esc(t(f.label))}</span><span class="count">${n || ''}</span></button>`;
  }).join('');
}
$('#filters').addEventListener('click', (e) => {
  const b = e.target.closest('.nav-item');
  if (!b) return;
  state.filter = b.dataset.f;
  renderAll();
});

/* ---------- table ---------- */
function statusText(d) {
  const live = state.live.get(d.id);
  switch (d.status) {
    case 'running':
      if (live?.phase) return tb(live.phase);
      if (d.kind === 'torrent') return live ? t('{n} sharing', { n: live.conns }) : t('Starting…');
      if (d.kind === 'media') return live ? t('Downloading') : t('Starting…');
      return live?.conns ? t('{n} connections', { n: live.conns }) : t('Connecting…');
    case 'waiting':
      if (!d.immediate) return t('In queue');
      return running() >= (state.settings?.maxParallel || 3) ? t('Waiting for a free slot') : t('Starting…');
    case 'paused': return t('Paused');
    case 'done': return d.verified ? t('Done, verified') : t('Done');
    case 'failed': return t('Failed');
  }
  return '';
}
const ST_ICON = { running: 'i-down', waiting: 'i-clock', paused: 'i-pause', done: 'i-check', failed: 'i-alert' };
function statusCell(d) {
  const txt = statusText(d);
  const tip = d.status === 'failed' ? tb(d.error || '') : txt;
  return `<span class="st ${d.status}" title="${esc(tip)}"><svg><use href="#${ST_ICON[d.status]}"/></svg>${esc(txt)}</span>`;
}
function quickActions(d) {
  const b = (a, icon, label) => `<button type="button" class="qa" data-qa="${a}" title="${esc(t(label))}" aria-label="${esc(t(label))}" tabindex="-1"><svg><use href="#${icon}"/></svg></button>`;
  let h = '';
  if (d.status === 'done') h += b('open', 'i-file', 'Open');
  else if (d.status === 'running' || d.status === 'waiting') h += b('pause', 'i-pause', 'Pause');
  else h += b('resume', 'i-play', 'Resume');
  h += b('folder', 'i-folder', 'Show in folder');
  h += b('delete', 'i-trash', 'Delete');
  return `<span class="quick">${h}</span>`;
}
function rowCells(d) {
  const got = downloaded(d);
  const live = state.live.get(d.id);
  const pct = progressOf(d) * 100;
  const speed = d.status === 'running' ? live?.speed || 0 : 0;
  const eta = d.size && speed > 0 ? (d.size - got) / speed : NaN;
  const barCls = d.status === 'paused' || d.status === 'waiting' ? 'paused' : d.status === 'failed' ? 'failed' : (!d.size && d.status === 'running' ? 'unknown' : '');
  return {
    size: d.size ? fmtBytes(d.size) : d.status === 'running' ? fmtBytes(got) : '—',
    pct, barCls,
    pctText: d.size || d.status === 'done' ? Math.floor(pct) + '%' : '',
    speed: d.status === 'running' ? fmtSpeed(speed) : '',
    eta: d.status === 'running' ? fmtEta(eta) : '',
    status: statusCell(d),
  };
}
function renderRows() {
  const rows = visible();
  if (!rows.some((d) => d.id === state.focus)) state.focus = rows.find((d) => state.selected.has(d.id))?.id || rows[0]?.id || null;
  $('#rows').innerHTML = rows.map((d) => {
    const c = rowCells(d);
    const sel = state.selected.has(d.id);
    return `<tr data-id="${d.id}" class="${sel ? 'sel' : ''}" role="option" aria-selected="${sel}" tabindex="${d.id === state.focus ? 0 : -1}">
      <td class="c-name"><div class="name"><span class="ico ${d.category}"><svg><use href="#${CAT_ICON[d.category] || 'i-file'}"/></svg></span>
        <span class="txt">${esc(d.fileName)}<span class="host">${esc(host(d.url) || (d.kind === 'torrent' ? t('Torrent') : ''))}</span></span></div></td>
      <td class="c-size">${c.size}</td>
      <td class="c-prog"><div class="prog"><div class="bar ${c.barCls}"><i style="width:${c.pct}%"></i></div><span class="pct">${c.pctText}</span></div></td>
      <td class="c-speed">${c.speed}</td><td class="c-eta">${c.eta}</td>
      <td class="c-status"><div class="st-wrap">${c.status}${quickActions(d)}</div></td></tr>`;
  }).join('');
  renderEmpty(rows.length);
  renderHeads();
}
function updateRow(d) {
  const tr = document.querySelector(`tr[data-id="${d.id}"]`);
  if (!tr) return;
  const c = rowCells(d);
  const cells = tr.children;
  cells[1].textContent = c.size;
  const bar = cells[2].querySelector('.bar');
  bar.className = `bar ${c.barCls}`;
  bar.firstElementChild.style.width = `${c.pct}%`;
  cells[2].querySelector('.pct').textContent = c.pctText;
  cells[3].textContent = c.speed;
  cells[4].textContent = c.eta;
  const st = cells[5].querySelector('.st');
  if (st && st.outerHTML !== c.status) st.outerHTML = c.status;
}
function renderHeads() {
  for (const th of document.querySelectorAll('#heads th[data-sort]')) {
    const on = th.dataset.sort === state.sort.key;
    th.setAttribute('aria-sort', on ? (state.sort.dir > 0 ? 'ascending' : 'descending') : 'none');
    th.querySelector('use').setAttribute('href', on ? (state.sort.dir > 0 ? '#i-up' : '#i-dn') : '#i-sort');
  }
}
$('#heads').addEventListener('click', (e) => {
  const th = e.target.closest('th[data-sort]');
  if (!th) return;
  const key = th.dataset.sort;
  // Third click goes back to "newest first".
  if (state.sort.key !== key) state.sort = { key, dir: key === 'name' ? 1 : -1 };
  else if (state.sort.dir === (key === 'name' ? 1 : -1)) state.sort.dir *= -1;
  else state.sort = { key: 'added', dir: -1 };
  localStorage.setItem('sort', JSON.stringify(state.sort));
  renderRows();
});

function renderEmpty(count) {
  const el = $('#empty');
  el.hidden = count > 0;
  if (count > 0) return;
  if (state.list.length && (state.filter !== 'all' || state.search)) {
    el.innerHTML = `<div class="empty-card"><h2>${esc(t('Nothing here'))}</h2><p>${esc(t('No downloads match this view.'))}</p>
      <button class="btn" data-act="show-all">${esc(t('Show all downloads'))}</button></div>`;
    return;
  }
  el.innerHTML = `<div class="empty-card">
    <h2>${esc(t('No downloads yet'))}</h2>
    <p>${esc(t('Druto splits each file into many parts and downloads them at the same time, so big files finish sooner and survive a dropped connection.'))}</p>
    <ol>
      <li>${t('Copy a link and press {k} in this window, or drag it here', { k: '<kbd>Ctrl</kbd> + <kbd>V</kbd>' })}</li>
      <li>${esc(t('Add the Druto extension to your browser: downloads you click there come here by themselves.'))}</li>
    </ol>
    <div class="btn-row"><button class="btn primary" data-act="add"><svg><use href="#i-plus"/></svg>${esc(t('Add a link'))}</button>
    <button class="btn" data-act="ext"><svg><use href="#i-globe"/></svg>${esc(t('Get the browser extension'))}</button></div></div>`;
}
$('#empty').addEventListener('click', (e) => {
  const a = e.target.closest('[data-act]')?.dataset.act;
  if (a === 'add') openAdd();
  if (a === 'ext') openSettings('browser');
  if (a === 'show-all') { state.filter = 'all'; state.search = ''; $('#search').value = ''; renderAll(); }
});

/* ---------- selection, mouse and keyboard ---------- */
function select(id, { extend = false, toggle = false } = {}) {
  const ids = visible().map((d) => d.id);
  if (extend && state.anchor && ids.includes(state.anchor)) {
    const [a, b] = [ids.indexOf(state.anchor), ids.indexOf(id)].sort((x, y) => x - y);
    state.selected = new Set(ids.slice(a, b + 1));
  } else if (toggle) {
    state.selected.has(id) ? state.selected.delete(id) : state.selected.add(id);
    state.anchor = id;
  } else {
    state.selected = new Set([id]);
    state.anchor = id;
  }
  state.focus = id;
  renderRows();
  renderDetail();
  renderToolbar();
  const tr = document.querySelector(`tr[data-id="${id}"]`);
  tr?.focus({ preventScroll: true });
  tr?.scrollIntoView({ block: 'nearest' });
}
$('#rows').addEventListener('click', (e) => {
  const tr = e.target.closest('tr');
  if (!tr) return;
  const qa = e.target.closest('[data-qa]')?.dataset.qa;
  if (qa) {
    e.stopPropagation();
    doAction(qa, [tr.dataset.id]);
    return;
  }
  select(tr.dataset.id, { extend: e.shiftKey, toggle: e.ctrlKey });
});
$('#rows').addEventListener('dblclick', (e) => {
  if (e.target.closest('[data-qa]')) return;
  const id = e.target.closest('tr')?.dataset.id;
  const d = state.list.find((x) => x.id === id);
  if (!d) return;
  if (d.status === 'done') call('open_file', { id });
  else if (d.status === 'paused' || d.status === 'failed') call('resume', { ids: [id] });
});
$('#rows').addEventListener('contextmenu', (e) => {
  const tr = e.target.closest('tr');
  if (!tr) return;
  e.preventDefault();
  if (!state.selected.has(tr.dataset.id)) select(tr.dataset.id);
  showMenu(e.clientX, e.clientY);
});
$('#rows').addEventListener('keydown', (e) => {
  const ids = visible().map((d) => d.id);
  if (!ids.length) return;
  const i = Math.max(0, ids.indexOf(state.focus));
  const go = (j) => { e.preventDefault(); select(ids[Math.max(0, Math.min(ids.length - 1, j))], { extend: e.shiftKey }); };
  switch (e.key) {
    case 'ArrowDown': return go(i + 1);
    case 'ArrowUp': return go(i - 1);
    case 'Home': return go(0);
    case 'End': return go(ids.length - 1);
    case 'PageDown': return go(i + 10);
    case 'PageUp': return go(i - 10);
    case 'Enter': {
      e.preventDefault();
      const d = state.list.find((x) => x.id === state.focus);
      if (d?.status === 'done') call('open_file', { id: d.id });
      else if (d) toggleRun([d]);
      return;
    }
    case 'ContextMenu': {
      e.preventDefault();
      return menuAtFocus();
    }
  }
  if (e.key === 'F10' && e.shiftKey) { e.preventDefault(); menuAtFocus(); }
});
function menuAtFocus() {
  const tr = document.querySelector(`tr[data-id="${state.focus}"]`);
  if (!tr) return;
  if (!state.selected.has(state.focus)) select(state.focus);
  const r = tr.getBoundingClientRect();
  showMenu(r.left + 40, r.bottom - 4, true);
}

/* ---------- actions (toolbar, menu, quick buttons) ---------- */
function selectedDownloads() { return state.list.filter((d) => state.selected.has(d.id)); }
function toggleRun(list) {
  const ids = list.map((d) => d.id);
  if (list.some((d) => d.status === 'running' || d.status === 'waiting')) call('pause', { ids });
  else if (ids.length) call('resume', { ids });
}
async function doAction(a, ids) {
  const list = state.list.filter((d) => ids.includes(d.id));
  const d = list[0];
  if (!d) return;
  switch (a) {
    case 'open': return call('open_file', { id: d.id });
    case 'folder': return call('show_in_folder', { id: d.id });
    case 'pause': return call('pause', { ids });
    case 'resume': return call('resume', { ids });
    case 'now': return call('start_now', { ids });
    case 'queue': return call('enqueue', { ids });
    case 'restart': return call('restart', { id: d.id });
    case 'newlink': return askNewLink(d.id);
    case 'copy':
      await navigator.clipboard.writeText(list.map((x) => x.url).join('\n'));
      return toast(t(list.length > 1 ? 'Links copied' : 'Link copied'));
    case 'hash': {
      toast(t('Calculating SHA-256…'), 60000);
      const h = await call('file_hash', { id: d.id });
      await navigator.clipboard.writeText(h);
      return toast(t('SHA-256 copied: {h}…', { h: h.slice(0, 16) }), 5000);
    }
    case 'delete': return askDelete(ids, false);
    case 'delete-files': return askDelete(ids, true);
  }
}

/* ---------- context menu ---------- */
function menuItems(list) {
  const one = list.length === 1 ? list[0] : null;
  const any = (f) => list.some(f);
  const items = [];
  const add = (a, label, icon, on = true) => on && items.push({ a, label, icon });
  const sep = () => items.length && items[items.length - 1] !== '-' && items.push('-');
  add('open', 'Open', 'i-file', one?.status === 'done');
  add('folder', 'Show in folder', 'i-folder', !!one);
  sep();
  add('pause', 'Pause', 'i-pause', any((d) => d.status === 'running' || d.status === 'waiting'));
  add('resume', 'Resume', 'i-play', any((d) => d.status === 'paused' || d.status === 'failed'));
  add('now', 'Start now', 'i-bolt', any((d) => d.status === 'waiting' || d.status === 'paused' || d.status === 'failed'));
  add('queue', 'Move to queue', 'i-queue', any((d) => d.status !== 'running' && d.status !== 'done' && d.immediate));
  add('restart', 'Download again from the start', 'i-redo', !!one && one.kind !== 'torrent' && ['failed', 'paused', 'done'].includes(one.status));
  add('newlink', 'Continue with a new link…', 'i-link', !!one && (one.kind || 'file') === 'file' && ['failed', 'paused'].includes(one.status));
  sep();
  add('copy', list.length > 1 ? 'Copy links' : 'Copy link', 'i-copy');
  add('hash', 'Copy SHA-256', 'i-check', one?.status === 'done' && one.kind !== 'torrent');
  sep();
  add('delete', 'Delete from the list…', 'i-trash');
  add('delete-files', 'Delete with files…', 'i-trash', any((d) => d.status === 'done' || d.downloaded > 0 || d.partPath));
  while (items[items.length - 1] === '-') items.pop();
  return items;
}
function showMenu(x, y, keyboard = false) {
  const list = selectedDownloads();
  if (!list.length) return;
  const m = $('#menu');
  m.innerHTML = menuItems(list).map((it) => it === '-' ? '<div class="menu-sep" role="separator"></div>'
    : `<button type="button" role="menuitem" data-a="${it.a}" tabindex="-1" class="${it.a.startsWith('delete') ? 'danger' : ''}"><svg><use href="#${it.icon}"/></svg>${esc(t(it.label))}</button>`).join('');
  m.hidden = false;
  const w = m.offsetWidth, h = m.offsetHeight;
  m.style.left = `${Math.min(x, innerWidth - w - 8)}px`;
  m.style.top = `${y + h > innerHeight - 8 ? Math.max(8, y - h) : y}px`;
  const first = m.querySelector('[role=menuitem]');
  // Keyboard users land on the first item; mouse users get the menu focused so arrows still work.
  m.tabIndex = -1;
  (keyboard && first ? first : m).focus();
}
function hideMenu() {
  if ($('#menu').hidden) return;
  $('#menu').hidden = true;
  document.querySelector(`tr[data-id="${state.focus}"]`)?.focus({ preventScroll: true });
}
$('#menu').addEventListener('click', (e) => {
  const a = e.target.closest('[data-a]')?.dataset.a;
  if (!a) return;
  const ids = [...state.selected];
  hideMenu();
  doAction(a, ids);
});
$('#menu').addEventListener('keydown', (e) => {
  const items = [...$('#menu').querySelectorAll('[role=menuitem]')];
  const i = items.indexOf(document.activeElement);
  if (e.key === 'ArrowDown') { e.preventDefault(); items[(i + 1) % items.length].focus(); }
  if (e.key === 'ArrowUp') { e.preventDefault(); items[(i - 1 + items.length) % items.length].focus(); }
  if (e.key === 'Home') { e.preventDefault(); items[0].focus(); }
  if (e.key === 'End') { e.preventDefault(); items[items.length - 1].focus(); }
  if (e.key === 'Escape' || e.key === 'Tab') { e.preventDefault(); hideMenu(); }
});
document.addEventListener('mousedown', (e) => { if (!e.target.closest('#menu')) hideMenu(); });
window.addEventListener('blur', hideMenu);
$('#listWrap').addEventListener('scroll', hideMenu, { passive: true });

/* ---------- detail ---------- */
const QUALITY = { best: 'Best quality', mp3: 'MP3 audio', m4a: 'M4A audio' };
function errorActions(d) {
  const e = (d.error || '').toLowerCase();
  const b = (a, label, primary) => `<button type="button" class="btn ${primary ? 'primary' : ''}" data-a="${a}">${esc(t(label))}</button>`;
  let h = '';
  const file = (d.kind || 'file') === 'file';
  if (file && /expired|refused access|\(40[13]\b|\(410\b|not found on the server/.test(e)) h += b('newlink', 'Continue with a new link…', true);
  if (/free space|disk/.test(e)) h += b('settings-dl', 'Choose another folder', true);
  if (/changed since/.test(e)) h += b('restart', 'Download again from the start', true);
  h += b('resume', 'Try again');
  return `<div class="err-acts">${h}</div>`;
}
function renderDetail() {
  const el = $('#detail');
  const d = state.selected.size === 1 ? state.list.find((x) => state.selected.has(x.id)) : null;
  el.hidden = !d;
  if (!d) return;
  const live = state.live.get(d.id);
  const got = downloaded(d);
  const parts = (live?.segments || d.segments || []).length;
  const file = d.kind === 'file' || !d.kind;
  const torrent = d.kind === 'torrent';
  const realFiles = (d.torrentFiles || []).filter((f) => f.name);
  const stoppable = d.status === 'failed' || d.status === 'paused';
  let line2 = '';
  if (file && (d.probed || d.status === 'running')) line2 = `<span>${esc(t('Pause and resume'))}: <b>${esc(d.probed ? (d.resumable ? t('supported') : t('not supported by this server')) : t('checking…'))}</b></span>`;
  if (d.kind === 'media') line2 = `<span>${esc(t('Quality'))}: <b>${esc(t(QUALITY[d.mediaFormat] || '') || (d.mediaFormat ? d.mediaFormat + 'p' : t('Best quality')))}</b></span>`;
  if (torrent) line2 = `<span>${esc(t('Torrent'))}: <b>${esc(realFiles.length ? t(realFiles.length === 1 ? '{n} file' : '{n} files', { n: realFiles.length }) : t('details not in yet'))}</b></span>`;
  el.innerHTML = `
    <div class="d-main"><h3 title="${esc(d.fileName)}">${esc(d.fileName)}</h3>
      <div class="meta">
        <span>${d.size ? t('{got} of {size}', { got: `<b id="dGot">${fmtBytes(got)}</b>`, size: fmtBytes(d.size) }) : `<b id="dGot">${fmtBytes(got)}</b>`}</span>
        ${line2}
        ${d.status === 'running' && file ? `<span>${esc(t('Connections'))}: <b id="dConn">${live?.conns ?? 0}</b> / ${d.connections}</span>` : ''}
        ${d.status === 'running' && torrent ? `<span>${esc(t('People sharing'))}: <b id="dConn">${live?.conns ?? 0}</b></span>` : ''}
        <span>${esc(t('Folder'))}: <b>${esc(d.dir)}</b></span>
      </div></div>
    <div class="acts">
      ${d.status === 'done' ? `<button class="btn primary" data-a="open"><svg><use href="#i-file"/></svg>${esc(t('Open'))}</button>` : ''}
      <button class="btn" data-a="folder"><svg><use href="#i-folder"/></svg>${esc(t('Show in folder'))}</button>
      ${d.status !== 'running' && d.status !== 'done' && d.immediate ? `<button class="btn" data-a="queue"><svg><use href="#i-queue"/></svg>${esc(t('Move to queue'))}</button>` : ''}
      ${d.status === 'waiting' ? `<button class="btn" data-a="now"><svg><use href="#i-bolt"/></svg>${esc(t('Start now'))}</button>` : ''}
      <button class="btn icon" data-a="copy" title="${esc(t('Copy link'))}" aria-label="${esc(t('Copy link'))}"><svg><use href="#i-copy"/></svg></button>
    </div>
    <div class="url" title="${esc(d.url)}">${esc(d.url)}</div>
    ${d.error ? `<div class="err"><span>${esc(tb(d.error))}</span>${d.status === 'failed' ? errorActions(d) : ''}</div>` : ''}
    ${d.verified === true ? `<div class="ok">${esc(t('SHA-256 matched: the file is exactly the one the website published.'))}</div>` : ''}
    ${file && d.status !== 'done' && d.size ? `<div class="segmap"><canvas id="segCanvas" height="22"></canvas>
      <div class="legend">${esc(t(parts === 1 ? '{n} part. Each coloured block is a piece already on your disk; free connections take over the biggest remaining piece.' : '{n} parts. Each coloured block is a piece already on your disk; free connections take over the biggest remaining piece.', { n: '\u0000' })).replace('\u0000', `<span id="dParts">${parts}</span>`)}</div></div>` : ''}
    ${torrent && realFiles.length > 1 ? `<div class="tor-box"><div class="tor-head"><b>${esc(t('Files'))}</b><span class="muted">${esc(t('Untick files you do not want, then save.'))}</span><span class="grow"></span>
      <button type="button" class="btn" data-a="files">${esc(t('Save file choice'))}</button></div>
      <div class="tor-files" id="dFiles">${torrentRows(d.torrentFiles, true)}</div></div>` : ''}`;
  drawSegments(d);
}
function drawSegments(d) {
  const c = document.getElementById('segCanvas');
  if (!c || !d.size) return;
  const segs = state.live.get(d.id)?.segments || d.segments || [];
  const w = c.clientWidth, dpr = window.devicePixelRatio || 1;
  c.width = w * dpr; c.height = 22 * dpr;
  const g = c.getContext('2d');
  g.scale(dpr, dpr);
  const css = getComputedStyle(document.documentElement);
  g.fillStyle = css.getPropertyValue('--accent');
  for (const s of segs) {
    const x = (s.start / d.size) * w;
    const len = (s.done / d.size) * w;
    g.fillRect(x, 0, Math.max(len, s.done ? 1 : 0), 22);
  }
  g.fillStyle = css.getPropertyValue('--panel');
  for (const s of segs) g.fillRect((s.start / d.size) * w, 0, 1, 22);
}
$('#detail').addEventListener('click', async (e) => {
  const a = e.target.closest('[data-a]')?.dataset.a;
  const id = [...state.selected][0];
  const d = state.list.find((x) => x.id === id);
  if (!a || !d) return;
  if (a === 'settings-dl') return openSettings('downloads');
  if (a === 'files') {
    const c = checkedFiles($('#dFiles'));
    if (!c.on.length) { toast(t('Tick at least one file')); return; }
    await call('set_torrent_files', { id, files: c.on });
    toast(t('File choice saved'));
    return;
  }
  doAction(a, [id]);
});

function updateDetailLive(id) {
  const d = state.list.find((x) => x.id === id);
  const live = state.live.get(id);
  if (!d || !live || !document.getElementById('dGot')) return renderDetail();
  document.getElementById('dGot').textContent = fmtBytes(live.downloaded);
  const c = document.getElementById('dConn'); if (c) c.textContent = live.conns;
  const p = document.getElementById('dParts'); if (p) p.textContent = live.segments.length;
  if (live.files?.length) {
    for (const el of document.querySelectorAll('#dFiles [data-p]')) {
      const i = Number(el.dataset.p), f = d.torrentFiles?.[i];
      if (f) el.textContent = Math.floor(((live.files[i] || 0) / (f.size || 1)) * 100) + '%';
    }
  }
  drawSegments(d);
}

/* ---------- toolbar and footer ---------- */
function renderToolbar() {
  const sel = selectedDownloads();
  $('#btnResume').disabled = !sel.some((d) => d.status === 'paused' || d.status === 'failed');
  $('#btnPause').disabled = !sel.some((d) => d.status === 'running' || d.status === 'waiting');
  $('#btnDelete').disabled = sel.length === 0;
  $('#btnQueue').classList.toggle('on', state.queueRunning);
  $('#btnQueueTxt').textContent = t(state.queueRunning ? 'Stop queue' : 'Start queue');
  const waiting = state.list.filter((d) => d.status === 'waiting' && !d.immediate).length;
  const s = state.settings;
  $('#queueHint').innerHTML = `<span class="dot ${state.queueRunning ? 'on' : ''}"></span>${esc(t(state.queueRunning ? 'Queue running' : 'Queue stopped'))}${waiting ? esc(t(', {n} waiting', { n: waiting })) : ''}`
    + (s?.scheduleOn ? `<br>${esc(t('Starts daily at {time}', { time: s.scheduleStart }))}` : '');
}
function totalSpeed() {
  let total = 0;
  for (const d of state.list) if (d.status === 'running') total += state.live.get(d.id)?.speed || 0;
  return total;
}
function renderTotal() {
  const total = totalSpeed();
  $('#totalSpeed').textContent = fmtSpeed(total);
  document.title = total > 0 ? `${fmtSpeed(total)} · Druto` : 'Druto Download Manager';
}
// Total speed over the last minute, as a small line under the number.
setInterval(() => {
  state.spark.push(totalSpeed());
  if (state.spark.length > 60) state.spark.shift();
  drawSpark();
}, 1000);
function drawSpark() {
  const c = $('#spark');
  const w = c.clientWidth, h = 34, dpr = window.devicePixelRatio || 1;
  if (!w) return;
  c.width = w * dpr; c.height = h * dpr;
  const g = c.getContext('2d');
  g.scale(dpr, dpr);
  const data = state.spark;
  const max = Math.max(...data, 1);
  if (max <= 1) return;
  const css = getComputedStyle(document.documentElement);
  const step = w / 59;
  const pts = data.map((v, i) => [w - (data.length - 1 - i) * step, h - 2 - (v / max) * (h - 6)]);
  g.beginPath();
  pts.forEach(([x, y], i) => (i ? g.lineTo(x, y) : g.moveTo(x, y)));
  g.strokeStyle = css.getPropertyValue('--accent');
  g.lineWidth = 1.5;
  g.lineJoin = 'round';
  g.stroke();
  g.lineTo(pts[pts.length - 1][0], h);
  g.lineTo(pts[0][0], h);
  g.closePath();
  g.fillStyle = css.getPropertyValue('--accent-soft');
  g.globalAlpha = 0.7;
  g.fill();
}
function renderAll() { renderFilters(); renderRows(); renderDetail(); renderToolbar(); renderTotal(); }

$('#btnResume').onclick = () => call('resume', { ids: [...state.selected] });
$('#btnPause').onclick = () => call('pause', { ids: [...state.selected] });
$('#btnDelete').onclick = () => askDelete([...state.selected], false);
$('#btnQueue').onclick = () => call('set_queue', { on: !state.queueRunning });
$('#btnAdd').onclick = () => openAdd();
$('#btnSettings').onclick = () => openSettings();
$('#search').addEventListener('input', (e) => { state.search = e.target.value.trim(); renderRows(); });

function askDelete(ids, withFiles) {
  if (!ids.length) return;
  const dlg = $('#delDlg');
  $('#delTitle').textContent = ids.length === 1 ? t('Delete this download?') : t('Delete {n} downloads?', { n: ids.length });
  const list = state.list.filter((d) => ids.includes(d.id));
  const unfinished = list.filter((d) => d.status !== 'done').length;
  $('#delNote').textContent = unfinished ? t('Unfinished parts are always removed.') : '';
  $('#delFiles').checked = withFiles;
  dlg.returnValue = '';
  dlg.showModal();
  dlg.onclose = () => {
    if (dlg.returnValue !== 'ok') return;
    call('remove', { ids, deleteFiles: $('#delFiles').checked });
    state.selected.clear();
  };
}

/* ---------- add dialog ---------- */
let probeTimer = null, probeSeq = 0;
const add = { kind: 'file', media: null, torrent: null };
function openAdd(prefill = {}) {
  state.pendingAdd = prefill.extra || null;
  $('#addUrl').value = prefill.url || '';
  $('#addName').value = prefill.fileName || '';
  $('#addName').placeholder = t('Name from the server');
  $('#addDir').value = '';
  $('#addHash').value = '';
  $('#addConn').value = state.settings?.connections ?? 16;
  $('#addConnOut').textContent = $('#addConn').value;
  $('#addFileOpts').open = false;
  $('#addError').textContent = '';
  $('#addProbe').innerHTML = '';
  setKind('file');
  renderMore();
  const dlg = $('#addDlg');
  if (!dlg.open) dlg.showModal();
  (prefill.url ? $('#addStart') : $('#addUrl')).focus();
  if (prefill.url) runProbe();
}
// More browser downloads are waiting behind the one in the dialog.
function renderMore() {
  const n = state.requests.length;
  const more = $('#addMore');
  more.hidden = n === 0;
  $('#addSkipAll').hidden = n === 0;
  if (n) more.innerHTML = `${esc(t(n === 1 ? '1 more from the browser' : '{n} more from the browser', { n }))} <button type="button" class="link-btn" id="addAllNow">${esc(t('Start them all now'))}</button>`;
}
function openNextRequest() {
  if ($('#addDlg').open || !state.requests.length) return renderMore();
  const b = state.requests.shift();
  openAdd({ url: b.url, fileName: b.fileName, extra: { referer: b.referer, cookies: b.cookies, userAgent: b.userAgent, kind: b.kind, mime: b.mime, fileName: b.fileName } });
}
async function takeRequests() {
  const got = await invoke('take_requests').catch(() => []);
  if (!got.length) return;
  state.requests.push(...got);
  openNextRequest();
}
$('#addDlg').addEventListener('close', () => setTimeout(openNextRequest, 120));
$('#addSkipAll').onclick = () => { state.requests = []; renderMore(); };
$('#addMore').addEventListener('click', async (e) => {
  if (e.target.id !== 'addAllNow') return;
  const rest = state.requests.splice(0);
  await submitAdd(true);
  let n = 0;
  for (const b of rest) {
    try {
      await invoke('add', { req: { url: b.url, fileName: b.fileName ?? null, referer: b.referer ?? null, cookies: b.cookies ?? null, userAgent: b.userAgent ?? null, kind: b.kind ?? null, mime: b.mime ?? null, start: true } });
      n++;
    } catch (err) { toast(tb(String(err))); }
  }
  if (n) toast(t('Started {n} more downloads', { n }));
});

function urls() { return $('#addUrl').value.split(/\s+/).map((s) => s.trim()).filter(Boolean); }
function setKind(kind) {
  add.kind = kind;
  if (kind !== 'media') add.media = null;
  if (kind !== 'torrent') add.torrent = null;
  $('#addMedia').hidden = kind !== 'media' || !add.media;
  $('#addTorrent').hidden = kind !== 'torrent' || !add.torrent;
  $('#addFileOpts').hidden = kind !== 'file';
  $('#addNameField').hidden = kind !== 'file';
  $('#addNotice').hidden = true;
}
function notice(html) {
  const n = $('#addNotice');
  n.innerHTML = html;
  n.hidden = !html;
}
const isLink = (u) => /^(https?:\/\/|magnet:)/i.test(u) || /^[a-f0-9]{40}$/i.test(u) || /^[a-z]:\\.+\.torrent$/i.test(u);

// Already in the list? Or the same file as an unfinished download whose link expired?
function checkKnown(u) {
  const same = state.list.find((d) => d.url === u);
  if (same) {
    const when = same.finishedAt ? new Date(same.finishedAt).toLocaleDateString() : '';
    notice(same.status === 'done'
      ? `<span>${t('You downloaded this already{when}: {name}.', { when: when ? t(' on {d}', { d: esc(when) }) : '', name: `<b>${esc(same.fileName)}</b>` })}</span><button type="button" class="btn" data-n="open" data-id="${same.id}">${esc(t('Open it'))}</button><span class="muted">${esc(t('Start download gets a fresh copy.'))}</span>`
      : `<span>${t('This link is already in your list: {name}.', { name: `<b>${esc(same.fileName)}</b>` })}</span><button type="button" class="btn" data-n="show" data-id="${same.id}">${esc(t('Show it'))}</button>`);
    return;
  }
  const name = $('#addName').value.trim() || state.pendingAdd?.fileName;
  if (add.kind !== 'file' || !name) return;
  const stuck = state.list.find((d) => d.kind === 'file' && d.fileName === name && (d.status === 'failed' || d.status === 'paused') && d.downloaded > 0);
  if (stuck) {
    notice(`<span>${t('{name} stopped at {size}. Carry it on with this new link instead of starting over?', { name: `<b>${esc(stuck.fileName)}</b>`, size: fmtBytes(stuck.downloaded) })}</span><button type="button" class="btn primary" data-n="refresh" data-id="${stuck.id}">${esc(t('Continue it'))}</button>`);
  }
}
$('#addNotice').addEventListener('click', async (e) => {
  const b = e.target.closest('[data-n]');
  if (!b) return;
  const id = b.dataset.id;
  if (b.dataset.n === 'open') call('open_file', { id });
  if (b.dataset.n === 'show') { $('#addDlg').close(); state.filter = 'all'; renderAll(); select(id); }
  if (b.dataset.n === 'refresh') {
    const extra = state.pendingAdd || {};
    b.disabled = true;
    try {
      await invoke('refresh_link', { id, url: urls()[0], referer: extra.referer ?? null, cookies: extra.cookies ?? null, userAgent: extra.userAgent ?? null });
      $('#addDlg').close();
      toast(t('Carrying on where it stopped'));
    } catch (err) { $('#addError').textContent = tb(String(err)); b.disabled = false; }
  }
});

const tag = (html, cls = '') => `<span class="tag ${cls}">${html}</span>`;
async function runProbe() {
  const list = urls();
  const box = $('#addProbe');
  $('#addError').textContent = '';
  if (list.length !== 1 || !isLink(list[0])) {
    setKind('file');
    box.innerHTML = list.length > 1 ? tag(esc(t('{n} links. Each goes to the right place: files, videos and torrents.', { n: list.length }))) : '';
    return;
  }
  const u = list[0];
  const seq = ++probeSeq;
  let kind = await invoke('link_kind', { url: u }).catch(() => 'file');
  if (state.pendingAdd?.kind === 'media' && kind === 'file') kind = 'media';
  if (state.pendingAdd?.mime === 'application/x-bittorrent') kind = 'torrent';
  if (seq !== probeSeq) return;
  setKind(kind === 'protected' ? 'file' : kind);
  checkKnown(u);
  if (kind === 'protected') {
    box.innerHTML = tag(`<svg><use href="#i-alert"/></svg>${esc(t('This site locks its videos (DRM). Druto does not download from it.'))}`, 'warn');
    return;
  }
  const extra = state.pendingAdd || {};
  try {
    if (kind === 'media') {
      box.innerHTML = `<span class="tag busy" id="toolsMsg">${esc(t('Reading the video page…'))}</span>`;
      const p = await invoke('media_probe', { url: u, playlist: false });
      if (seq !== probeSeq) return;
      add.media = p;
      showMedia(p);
      box.innerHTML = '';
    } else if (kind === 'torrent') {
      box.innerHTML = tag(esc(t(/^magnet:|^[a-f0-9]{40}$/i.test(u) ? 'Asking other people for this torrent’s file list…' : 'Reading the torrent…')), 'busy');
      const tr = await invoke('torrent_info', { src: u, referer: extra.referer ?? null, cookies: extra.cookies ?? null });
      if (seq !== probeSeq) return;
      add.torrent = tr;
      showTorrent(tr);
      box.innerHTML = '';
    } else {
      box.innerHTML = tag(esc(t('Checking the link…')), 'busy');
      const p = await invoke('probe', { url: u, referer: extra.referer ?? null, cookies: extra.cookies ?? null, userAgent: extra.userAgent ?? null });
      if (seq !== probeSeq) return;
      if (!$('#addName').value) $('#addName').placeholder = p.fileName || t('Name from the server');
      box.innerHTML = tag(`<b>${esc(p.fileName)}</b>`) + tag(p.size ? fmtBytes(p.size) : esc(t('Size unknown')))
        + (p.ranges ? tag(`<svg><use href="#i-check"/></svg>${esc(t('Resume and multi-connection supported'))}`, 'good')
          : tag(`<svg><use href="#i-alert"/></svg>${esc(t('This server allows only one connection and no resume'))}`, 'warn'));
      if (/^text\/html/.test(p.mime || '')) {
        box.innerHTML += tag(`${esc(t('This is a web page.'))} <button type="button" class="link-btn" id="tryVideo">${esc(t('Look for a video on it'))}</button>`);
      }
      checkKnown(u);
    }
  } catch (e) {
    if (seq !== probeSeq) return;
    box.innerHTML = tag(`<svg><use href="#i-alert"/></svg>${esc(tb(String(e)))}`, 'warn')
      + (kind === 'torrent' ? tag(esc(t('Start download still works: Druto keeps looking.'))) : '');
  }
}
$('#addProbe').addEventListener('click', (e) => {
  if (e.target.id !== 'tryVideo') return;
  state.pendingAdd = { ...(state.pendingAdd || {}), kind: 'media' };
  runProbe();
});

function showMedia(p) {
  $('#addMedia').hidden = false;
  $('#mThumb').src = p.thumbnail || '';
  $('#addMedia').classList.toggle('no-thumb', !p.thumbnail);
  $('#mTitle').textContent = p.playlist ? `${p.playlist}` : p.title;
  const bits = [];
  if (p.playlist) bits.push(t('Playlist, {n} videos', { n: p.entries.length }));
  if (p.uploader) bits.push(p.uploader);
  if (p.duration) bits.push(fmtDuration(p.duration));
  if (p.site) bits.push(p.site);
  $('#mMeta').textContent = bits.join(' · ');
  const want = state.settings?.videoQuality || '1080';
  const opts = p.options || [];
  // The preferred quality, or the closest one below it.
  let pick = opts.find((o) => o.id === want)?.id;
  if (!pick && /^\d+$/.test(want)) pick = opts.find((o) => /^\d+$/.test(o.id) && Number(o.id) <= Number(want))?.id;
  pick = pick || opts[0]?.id;
  $('#mFormat').innerHTML = opts.map((o) => `<option value="${o.id}" ${o.id === pick ? 'selected' : ''}>${esc(t(o.label))}${o.size ? ' · ' + fmtBytes(o.size) : ''}</option>`).join('');
  const row = $('#mListRow');
  if (p.playlist) {
    row.hidden = false; $('#mList').checked = true;
    $('#mListLabel').textContent = t('All {n} videos, together in a folder named after the playlist. A few download at a time.', { n: p.entries.length });
  } else if (p.inPlaylist) {
    row.hidden = false; $('#mList').checked = false;
    $('#mListLabel').textContent = t('Download the whole playlist this video is in, in its own folder');
  } else row.hidden = true;
}
function fmtDuration(s) {
  s = Math.round(s);
  const h = Math.floor(s / 3600), m = Math.floor((s % 3600) / 60), x = s % 60;
  return h ? `${h}:${String(m).padStart(2, '0')}:${String(x).padStart(2, '0')}` : `${m}:${String(x).padStart(2, '0')}`;
}

function torrentRows(files, withProgress) {
  return files.map((f, i) => f.name ? `<label class="tor-file"><input type="checkbox" data-i="${i}" ${f.selected ? 'checked' : ''} />
      <span class="n" title="${esc(f.name)}">${esc(f.name)}</span><span class="s">${fmtBytes(f.size)}</span>
      <span class="p" data-p="${i}">${withProgress ? Math.floor((f.done / (f.size || 1)) * 100) + '%' : ''}</span></label>` : '').join('');
}
function showTorrent(tr) {
  $('#addTorrent').hidden = false;
  $('#tName').textContent = tr.name;
  const real = tr.files.filter((f) => f.name);
  $('#tSize').textContent = `${fmtBytes(tr.size)}, ${t(real.length === 1 ? '{n} file' : '{n} files', { n: real.length })}${real.length > 1 ? t(', saved in its own folder') : ''}`;
  $('#tFiles').innerHTML = torrentRows(tr.files, false);
  $('#tAll').hidden = $('#tNone').hidden = real.length < 2;
}
$('#tAll').onclick = () => $('#tFiles').querySelectorAll('input').forEach((x) => { x.checked = true; });
$('#tNone').onclick = () => $('#tFiles').querySelectorAll('input').forEach((x) => { x.checked = false; });
function checkedFiles(root) {
  const boxes = [...root.querySelectorAll('input[data-i]')];
  const on = boxes.filter((x) => x.checked).map((x) => Number(x.dataset.i));
  return { on, all: on.length === boxes.length };
}

$('#addUrl').addEventListener('input', () => { clearTimeout(probeTimer); probeTimer = setTimeout(runProbe, 450); });
$('#addConn').addEventListener('input', (e) => { $('#addConnOut').textContent = e.target.value; });
$('#addCancel').onclick = () => $('#addDlg').close();
$('#addBrowse').onclick = async () => {
  const dir = await dialog.open({ directory: true, defaultPath: $('#addDir').value || state.settings?.dir });
  if (dir) $('#addDir').value = dir;
};
$('#addTorrentFile').onclick = async () => {
  const f = await dialog.open({ multiple: false, filters: [{ name: t('Torrent files'), extensions: ['torrent'] }] });
  if (f) { $('#addUrl').value = f; runProbe(); }
};
async function submitAdd(start) {
  const list = urls();
  const err = $('#addError');
  if (!list.length) { err.textContent = t('Paste a link first.'); return; }
  const bad = list.find((u) => !isLink(u));
  if (bad) { err.textContent = t('This is not a link Druto can download: {u}', { u: bad }); return; }
  const extra = state.pendingAdd || {};
  const dir = $('#addDir').value.trim() || null;
  const one = list.length === 1;
  $('#addStart').disabled = true;
  try {
    if (one && add.kind === 'media') {
      const format = $('#mFormat').value || state.settings?.videoQuality || 'best';
      if (!$('#mListRow').hidden && $('#mList').checked) {
        const n = await invoke('add_playlist', { url: list[0], format, dir, start });
        $('#addDlg').close();
        toast(t('Added {n} videos from the playlist', { n }));
        return;
      }
      await invoke('add', { req: { url: list[0], kind: 'media', mediaFormat: format, title: add.media?.title ?? null, dir, start, referer: extra.referer ?? null } });
    } else if (one && add.kind === 'torrent') {
      let onlyFiles = null;
      if (add.torrent) {
        const c = checkedFiles($('#tFiles'));
        if (!c.on.length) { err.textContent = t('Tick at least one file.'); return; }
        if (!c.all) onlyFiles = c.on;
      }
      await invoke('add', { req: { url: list[0], kind: 'torrent', onlyFiles, dir, start, referer: extra.referer ?? null, cookies: extra.cookies ?? null, mime: extra.mime ?? null } });
    } else {
      for (const url of list) {
        await invoke('add', { req: {
          url,
          fileName: one ? ($('#addName').value.trim() || null) : null,
          dir,
          connections: Number($('#addConn').value),
          checksum: one ? ($('#addHash').value.trim() || null) : null,
          start,
          referer: extra.referer ?? null,
          cookies: extra.cookies ?? null,
          userAgent: extra.userAgent ?? null,
          mime: extra.mime ?? null,
          kind: one && add.kind === 'file' && extra.kind !== 'media' ? 'file' : null,
        } });
      }
    }
    $('#addDlg').close();
    toast(start ? (list.length > 1 ? t('Started {n} downloads', { n: list.length }) : t('Download started')) : t('Added to the queue'));
  } catch (e) { err.textContent = tb(String(e)); } finally { $('#addStart').disabled = false; }
}
$('#addForm').addEventListener('submit', (e) => { e.preventDefault(); submitAdd(true); });
$('#addLater').onclick = () => submitAdd(false);

/* ---------- new link for an expired download ---------- */
function askNewLink(id) {
  $('#linkUrl').value = '';
  $('#linkError').textContent = '';
  const dlg = $('#linkDlg');
  dlg.dataset.id = id;
  dlg.showModal();
}
$('#linkCancel').onclick = () => $('#linkDlg').close();
$('#linkForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const ok = $('#linkOk');
  ok.disabled = true;
  $('#linkError').textContent = t('Checking the new link…');
  try {
    await invoke('refresh_link', { id: $('#linkDlg').dataset.id, url: $('#linkUrl').value.trim(), referer: null, cookies: null, userAgent: null });
    $('#linkDlg').close();
    toast(t('Carrying on where it stopped'));
  } catch (err) { $('#linkError').textContent = tb(String(err)); } finally { ok.disabled = false; }
});

/* ---------- browser extension buttons ---------- */
/* ---------- browser extension ---------- */
// Each browser shows as connected once its extension has talked to Druto. Until the
// extension is in the stores, "Add" saves Druto's built-in copy and opens the
// browser's extensions page for Load unpacked; with a store link it opens the store.
let extFor = null; // the browser whose steps are showing
async function loadBrowsers() {
  state.browsers = await invoke('browser_status').catch(() => state.browsers || []);
  renderBrowsers();
  updateExtBanner();
}
function renderBrowsers() {
  const all = state.browsers || [];
  const shown = all.filter((b) => b.installed || b.seen);
  $('#extRow').innerHTML = (shown.length ? shown : all).map((b) => {
    let right;
    if (b.seen) right = `<span class="ext-ok"><svg><use href="#i-check"/></svg>${esc(t('Connected'))}</span>`;
    else if (LINKS[b.id] || b.byHand) right = `<button type="button" class="btn" data-ext="${b.id}"><svg><use href="#i-plus"/></svg>${esc(t('Add to {b}', { b: b.name }))}</button>`;
    else right = `<span class="muted small">${esc(t('Coming soon on Firefox Add-ons'))}</span>`;
    return `<div class="ext-item"><span class="ext-name"><svg><use href="#i-globe"/></svg>${esc(b.name)}</span>${right}</div>`;
  }).join('') + `<p class="muted small">${esc(t('Brave, Opera and Vivaldi use the Chrome one.'))}</p>`;
}
function updateExtBanner() {
  const s = state.settings;
  const none = Array.isArray(state.browsers) && state.browsers.length > 0 && !state.browsers.some((b) => b.seen);
  $('#extBanner').hidden = !(s?.onboarded && s.intercept && none && !localStorage.getItem('extBannerOff'));
}
$('#extConnect').onclick = () => openSettings('browser');
$('#extBannerClose').onclick = () => { localStorage.setItem('extBannerOff', '1'); updateExtBanner(); };
document.addEventListener('click', async (e) => {
  const btn = e.target.closest('[data-ext]');
  if (!btn) return;
  const id = btn.dataset.ext;
  if (LINKS[id]) return openUrl(LINKS[id]);
  btn.disabled = true;
  try {
    // Copied first, while this window still has the focus: the browser takes it next.
    const dir = await invoke('extension_folder');
    await navigator.clipboard.writeText(dir).catch(() => {});
    await invoke('add_extension', { browser: id });
    extFor = id;
    const name = (state.browsers || []).find((b) => b.id === id)?.name || id;
    $('#extStepsTitle').textContent = t('{b} is open on its extensions page. Three steps there:', { b: name });
    $('#extPath').textContent = dir;
    $('#extSteps').hidden = false;
  } catch (err) { toast(tb(String(err))); }
  btn.disabled = false;
});
$('#extCopy').onclick = async () => {
  await navigator.clipboard.writeText($('#extPath').textContent).then(() => toast(t('Folder copied')), () => {});
};
$('#extFolder').onclick = () => call('open_extension_folder');
listen('browsers-changed', async () => {
  const before = new Set((state.browsers || []).filter((b) => b.seen).map((b) => b.id));
  await loadBrowsers();
  const fresh = (state.browsers || []).filter((b) => b.seen && !before.has(b.id));
  for (const b of fresh) toast(t('{b} is connected to Druto', { b: b.name }));
  if (extFor && fresh.some((b) => b.id === extFor)) { $('#extSteps').hidden = true; extFor = null; }
});

/* ---------- settings ---------- */
function showTab(name) {
  for (const b of document.querySelectorAll('#setDlg [role=tab]')) b.setAttribute('aria-selected', String(b.dataset.tab === name));
  for (const p of document.querySelectorAll('#setDlg [role=tabpanel]')) p.hidden = p.dataset.panel !== name;
}
$('#setDlg .tabs').addEventListener('click', (e) => {
  const b = e.target.closest('[role=tab]');
  if (b) showTab(b.dataset.tab);
});
$('#setDlg .tabs').addEventListener('keydown', (e) => {
  const tabs = [...document.querySelectorAll('#setDlg [role=tab]')];
  const i = tabs.indexOf(document.activeElement);
  if (i < 0 || !['ArrowDown', 'ArrowUp', 'ArrowLeft', 'ArrowRight'].includes(e.key)) return;
  e.preventDefault();
  const n = tabs[(i + (e.key === 'ArrowDown' || e.key === 'ArrowRight' ? 1 : -1) + tabs.length) % tabs.length];
  n.focus();
  showTab(n.dataset.tab);
});
async function openSettings(tab = 'general') {
  const s = state.settings;
  state.info = await invoke('app_info').catch(() => state.info);
  $('#sLang').value = s.language || ''; $('#sTheme').value = s.theme || 'system';
  $('#sAuto').checked = !!state.info?.autostart; $('#sTray').checked = s.closeToTray; $('#sUpdate').checked = s.autoUpdate;
  $('#sDir').value = s.dir; $('#sCat').checked = s.categorize;
  $('#sConn').value = s.connections; $('#sPar').value = s.maxParallel; $('#sLimit').value = s.speedLimitKb;
  $('#sSched').checked = s.scheduleOn; $('#sStart').value = s.scheduleStart; $('#sStop').value = s.scheduleStop;
  $('#sIntercept').checked = s.intercept; $('#sAsk').checked = s.askBefore; $('#sClip').checked = s.clipboardWatch;
  $('#sQuality').value = s.videoQuality || '1080'; $('#sSeed').checked = s.seed;
  $('#sNotify').checked = s.notify; $('#sRetry').checked = s.autoRetry; $('#sAfter').value = s.afterQueue || 'nothing';
  const port = state.info?.port || s.port;
  $('#sPortNote').textContent = t('The extension talks to Druto on this PC only (127.0.0.1, port {p}).', { p: port })
    + (state.info && port && port !== state.info.defaultPort ? ' ' + t('The usual port was taken, so the extension finds Druto on the next one by itself.') : '');
  $('#toolsNote').textContent = t(state.info?.toolsReady ? 'The video tools are ready.' : 'The first video needs yt-dlp, ffmpeg and Deno (about 160 MB, once). Druto gets them from their official pages and checks each one.');
  $('#sTools').hidden = !!state.info?.toolsReady;
  $('#aboutVer').textContent = ` ${t('Version {v}', { v: state.info?.version || '' })}`;
  $('#aUpdateMsg').textContent = '';
  if (!extFor) $('#extSteps').hidden = true;
  loadBrowsers();
  showTab(tab);
  $('#setDlg').showModal();
}
$('#setCancel').onclick = () => $('#setDlg').close();
$('#sHandler').onclick = async () => {
  await call('set_file_handler', { on: true });
  toast(t('Magnet links and .torrent files now open in Druto'));
};
$('#sTools').onclick = () => getTools($('#sTools'));
$('#sBrowse').onclick = async () => { const d = await dialog.open({ directory: true, defaultPath: $('#sDir').value }); if (d) $('#sDir').value = d; };
$('#aLogs').onclick = () => call('open_logs');
$('#aSite').onclick = () => openUrl(LINKS.site);
$('#aReport').onclick = () => { call('open_logs'); openUrl(LINKS.issues); };
$('#aUpdate').onclick = async () => {
  const msg = $('#aUpdateMsg');
  msg.textContent = t('Checking…');
  try {
    const u = await invoke('check_update');
    if (u) { msg.textContent = t('Druto {v} is available.', { v: u.version }); showUpdate(u); }
    else msg.textContent = t('You have the newest version.');
  } catch (e) { msg.textContent = tb(String(e)); }
};
$('#setForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const s = { ...state.settings,
    language: $('#sLang').value, theme: $('#sTheme').value, closeToTray: $('#sTray').checked, autoUpdate: $('#sUpdate').checked,
    dir: $('#sDir').value.trim(), categorize: $('#sCat').checked,
    connections: Number($('#sConn').value) || 16, maxParallel: Number($('#sPar').value) || 3, speedLimitKb: Math.max(0, Number($('#sLimit').value) || 0),
    scheduleOn: $('#sSched').checked, scheduleStart: $('#sStart').value || '02:00', scheduleStop: $('#sStop').value || '08:00',
    intercept: $('#sIntercept').checked, askBefore: $('#sAsk').checked, clipboardWatch: $('#sClip').checked,
    videoQuality: $('#sQuality').value, seed: $('#sSeed').checked, notify: $('#sNotify').checked,
    autoRetry: $('#sRetry').checked, afterQueue: $('#sAfter').value };
  if ($('#sAuto').checked !== !!state.info?.autostart) await call('set_autostart', { on: $('#sAuto').checked });
  await call('set_settings', { settings: s });
  $('#setDlg').close();
  toast(t('Settings saved'));
});

/* ---------- video tools ---------- */
async function getTools(btn) {
  if (btn) btn.disabled = true;
  toast(t('Getting the video tools…'), 600000);
  try {
    await invoke('prepare_tools');
    toast(t('The video tools are ready.'));
    if (btn) btn.hidden = true;
    $('#toolsNote').textContent = t('The video tools are ready.');
  } catch (e) {
    toast(tb(String(e)), 8000);
  } finally { if (btn) btn.disabled = false; }
}

/* ---------- first run ---------- */
function openWelcome() {
  const s = state.settings;
  $('#wLang').value = effectiveLang();
  $('#wDir').value = s.dir;
  $('#wCat').checked = s.categorize;
  extButtons($('#wExt'));
  $('#welcomeDlg').showModal();
}
$('#wLang').addEventListener('change', () => {
  state.settings = { ...state.settings, language: $('#wLang').value };
  applyLang();
  renderAll();
  extButtons($('#wExt'));
});
$('#wBrowse').onclick = async () => { const d = await dialog.open({ directory: true, defaultPath: $('#wDir').value }); if (d) $('#wDir').value = d; };
$('#welcomeDlg').addEventListener('cancel', (e) => e.preventDefault());
$('#welcomeForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const s = { ...state.settings, onboarded: true, language: $('#wLang').value, dir: $('#wDir').value.trim() || state.settings.dir, categorize: $('#wCat').checked };
  await invoke('set_autostart', { on: $('#wAuto').checked }).catch((err) => toast(tb(String(err))));
  await call('set_settings', { settings: s });
  $('#welcomeDlg').close();
  if ($('#wTools').checked) getTools(null);
  takeRequests();
});

/* ---------- updates ---------- */
function showUpdate(u) {
  $('#updText').textContent = t('Druto {v} is ready to install. Your downloads carry on after the restart.', { v: u.version });
  $('#updInstall').disabled = false;
  $('#updBanner').hidden = false;
}
async function autoCheckUpdate() {
  if (!state.settings?.autoUpdate) return;
  const last = Number(localStorage.getItem('updChecked') || 0);
  if (Date.now() - last < 20 * 3600 * 1000) return;
  localStorage.setItem('updChecked', String(Date.now()));
  const u = await invoke('check_update').catch(() => null);
  if (u && localStorage.getItem('updSkip') !== u.version) showUpdate(u);
}
$('#updInstall').onclick = async () => {
  $('#updInstall').disabled = true;
  $('#updText').textContent = t('Downloading the update…');
  try { await invoke('install_update'); } catch (e) { $('#updText').textContent = tb(String(e)); $('#updInstall').disabled = false; }
};
$('#updLater').onclick = () => { $('#updBanner').hidden = true; };
listen('update-progress', (e) => { $('#updText').textContent = t('Downloading the update… {n}%', { n: e.payload }); });

/* ---------- crash report ---------- */
$('#crashCopy').onclick = async () => {
  await navigator.clipboard.writeText(state.info?.crash || '');
  toast(t('Report copied. Paste it into the problem report that just opened.'), 6000);
  openUrl(LINKS.issues);
  $('#crashBanner').hidden = true;
};
$('#crashClose').onclick = () => { $('#crashBanner').hidden = true; };

/* ---------- drag and drop: links and .torrent files ---------- */
let dragDepth = 0;
const draggable = (e) => [...(e.dataTransfer?.types || [])].some((x) => x === 'Files' || x === 'text/uri-list' || x === 'text/plain');
document.addEventListener('dragenter', (e) => {
  if (!draggable(e) || document.querySelector('dialog[open]')) return;
  e.preventDefault();
  dragDepth++;
  $('#drop').hidden = false;
});
document.addEventListener('dragover', (e) => { if (draggable(e)) e.preventDefault(); });
document.addEventListener('dragleave', () => { dragDepth = Math.max(0, dragDepth - 1); if (!dragDepth) $('#drop').hidden = true; });
document.addEventListener('drop', async (e) => {
  e.preventDefault();
  dragDepth = 0;
  $('#drop').hidden = true;
  if (document.querySelector('dialog[open]')) return;
  const found = [];
  for (const f of e.dataTransfer.files || []) {
    if (!/\.torrent$/i.test(f.name)) continue;
    try {
      const bytes = [...new Uint8Array(await f.arrayBuffer())];
      found.push(await invoke('save_dropped_torrent', { name: f.name, bytes }));
    } catch (err) { toast(tb(String(err))); }
  }
  const text = e.dataTransfer.getData('text/uri-list') || e.dataTransfer.getData('text/plain') || '';
  for (const line of text.split(/\r?\n/)) {
    const u = line.trim();
    if (u && !u.startsWith('#') && isLink(u)) found.push(u);
  }
  if (found.length) openAdd({ url: [...new Set(found)].join('\n') });
  else if ((e.dataTransfer.files || []).length) toast(t('Only links and .torrent files can be dropped here.'));
});

/* ---------- keyboard and paste ---------- */
document.addEventListener('keydown', (e) => {
  if (document.querySelector('dialog[open]') || !$('#menu').hidden) return;
  if (e.target.matches('input, textarea, select')) return;
  const k = e.key.toLowerCase();
  if (e.key === 'Delete') askDelete([...state.selected], e.shiftKey);
  if (e.key === ' ' && !e.target.closest('button')) { e.preventDefault(); toggleRun(selectedDownloads()); }
  if (e.ctrlKey && k === 'a') { e.preventDefault(); state.selected = new Set(visible().map((d) => d.id)); renderRows(); renderToolbar(); renderDetail(); }
  if (e.ctrlKey && k === 'n') { e.preventDefault(); openAdd(); }
  if (e.ctrlKey && k === 'f') { e.preventDefault(); $('#search').focus(); }
  if (e.ctrlKey && e.key === ',') { e.preventDefault(); openSettings(); }
  if ((e.key === 'ArrowDown' || e.key === 'ArrowUp') && !e.target.closest('#rows')) {
    const first = visible()[0];
    if (first) { e.preventDefault(); select(state.focus || first.id); }
  }
});
document.addEventListener('paste', (e) => {
  if (document.querySelector('dialog[open]') || e.target.matches('input, textarea')) return;
  const text = e.clipboardData.getData('text').trim();
  if (text.split(/\s+/).some((u) => isLink(u))) { e.preventDefault(); openAdd({ url: text }); }
});
window.addEventListener('resize', () => { renderDetail(); hideMenu(); });

/* ---------- backend events ---------- */
function applySnapshot(s) {
  const langChanged = !state.settings || state.settings.language !== s.settings.language;
  const themeChanged = !state.settings || state.settings.theme !== s.settings.theme;
  state.list = s.downloads;
  state.settings = s.settings;
  state.queueRunning = s.queueRunning;
  if (langChanged) applyLang();
  if (themeChanged) applyTheme();
  const ids = new Set(s.downloads.map((d) => d.id));
  for (const id of [...state.selected]) if (!ids.has(id)) state.selected.delete(id);
  for (const id of [...state.live.keys()]) {
    const d = s.downloads.find((x) => x.id === id);
    if (!d || d.status !== 'running') state.live.delete(id);
  }
  renderAll();
  updateExtBanner();
}
listen('downloads', (e) => applySnapshot(e.payload));
listen('progress', (e) => {
  for (const p of e.payload) {
    state.live.set(p.id, p);
    const d = state.list.find((x) => x.id === p.id);
    if (d) { d.size = p.size; updateRow(d); }
  }
  renderTotal();
  const one = state.selected.size === 1 && [...state.selected][0];
  if (one && state.live.has(one)) updateDetailLive(one);
});
listen('add-request', () => { if (state.settings?.onboarded) takeRequests(); });
// First-time download of the video tools: show how far it got.
listen('tools', (e) => {
  const msg = `${tb(e.payload)} ${t('(one time only)')}`;
  const el = document.getElementById('toolsMsg');
  if (el) el.textContent = msg;
  else if (toastOpen()) toast(msg, 600000);
});
let shutTimer = null;
listen('shutdown-soon', (e) => {
  let left = Number(e.payload) || 120;
  $('#shutBanner').hidden = false;
  clearInterval(shutTimer);
  const show = () => { $('#shutLeft').textContent = `${Math.floor(left / 60)}:${String(left % 60).padStart(2, '0')}`; };
  show();
  shutTimer = setInterval(() => { left -= 1; show(); if (left <= 0) clearInterval(shutTimer); }, 1000);
});
$('#shutCancel').onclick = async () => {
  await call('cancel_shutdown');
  clearInterval(shutTimer);
  $('#shutBanner').hidden = true;
  toast(t('Shutdown cancelled'));
};

(async () => {
  const s = await invoke('snapshot');
  applySnapshot(s);
  state.info = await invoke('app_info').catch(() => null);
  if (state.info?.crash) $('#crashBanner').hidden = false;
  loadBrowsers();
  if (!s.settings.onboarded) openWelcome();
  else takeRequests();
  setTimeout(autoCheckUpdate, 4000);
})();
