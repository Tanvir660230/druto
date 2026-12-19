'use strict';
const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const dialog = window.__TAURI__.dialog;

const $ = (s) => document.querySelector(s);
const state = {
  list: [],
  settings: null,
  queueRunning: false,
  live: new Map(), // id -> { speed, conns, downloaded, segments }
  filter: 'all',
  selected: new Set(),
  anchor: null,
  search: '',
  pendingAdd: null, // extra request data from the browser (cookies, referer…)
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
  if (sec < 60) return `${Math.ceil(sec)} s`;
  if (sec < 3600) return `${Math.floor(sec / 60)} min ${Math.round(sec % 60)} s`;
  const h = Math.floor(sec / 3600);
  return h >= 48 ? `${Math.round(h / 24)} days` : `${h} h ${Math.round((sec % 3600) / 60)} min`;
}
function host(url) { try { return new URL(url).hostname.replace(/^www\./, ''); } catch { return ''; } }
const esc = (s) => String(s ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));

function toast(msg, ms = 3200) {
  const t = $('#toast');
  t.textContent = msg;
  t.hidden = false;
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => { t.hidden = true; }, ms);
}
async function call(cmd, args) {
  try { return await invoke(cmd, args); } catch (e) { toast(String(e), 5000); throw e; }
}

/* ---------- derived ---------- */
function downloaded(d) { return state.live.get(d.id)?.downloaded ?? d.downloaded; }
function matches(d) {
  const f = state.filter;
  if (f === 'active' && d.status !== 'running') return false;
  if (f === 'queue' && !(d.status === 'waiting' || (d.status === 'paused' && !d.immediate))) return false;
  if (f === 'done' && d.status !== 'done') return false;
  if (f === 'failed' && d.status !== 'failed') return false;
  if (CAT_ICON[f] && d.category !== f) return false;
  if (state.search) {
    const q = state.search.toLowerCase();
    if (!d.fileName.toLowerCase().includes(q) && !d.url.toLowerCase().includes(q)) return false;
  }
  return true;
}
function visible() {
  return state.list.filter(matches).sort((a, b) => b.addedAt - a.addedAt);
}

/* ---------- sidebar ---------- */
function renderFilters() {
  const counts = {};
  for (const f of FILTERS) if (f.id) {
    const saved = state.filter; state.filter = f.id;
    const s = state.search; state.search = '';
    counts[f.id] = state.list.filter(matches).length;
    state.filter = saved; state.search = s;
  }
  $('#filters').innerHTML = FILTERS.map((f) => f.group
    ? `<div class="nav-group">${f.group}</div>`
    : `<button class="nav-item" data-f="${f.id}" aria-current="${state.filter === f.id}" title="${f.label}">
         <svg><use href="#${f.icon}"/></svg><span class="lbl">${f.label}</span><span class="count">${counts[f.id] || ''}</span></button>`).join('');
}
$('#filters').addEventListener('click', (e) => {
  const b = e.target.closest('.nav-item');
  if (!b) return;
  state.filter = b.dataset.f;
  renderAll();
});

/* ---------- table ---------- */
function statusCell(d) {
  const live = state.live.get(d.id);
  switch (d.status) {
    case 'running': {
      const what = live?.phase || (d.kind === 'torrent' ? (live ? `${live.conns} sharing` : 'Starting…')
        : d.kind === 'media' ? (live ? 'Downloading' : 'Starting…') : (live?.conns ? `${live.conns} connections` : 'Connecting…'));
      return `<span class="st running" title="${esc(what)}"><svg><use href="#i-down"/></svg>${esc(what)}</span>`;
    }
    case 'waiting': return `<span class="st waiting"><svg><use href="#i-clock"/></svg>${d.immediate ? 'Starting…' : 'In queue'}</span>`;
    case 'paused': return `<span class="st"><svg><use href="#i-pause"/></svg>Paused</span>`;
    case 'done': return `<span class="st done"><svg><use href="#i-check"/></svg>${d.verified ? 'Done, verified' : 'Done'}</span>`;
    case 'failed': return `<span class="st failed" title="${esc(d.error)}"><svg><use href="#i-alert"/></svg>Failed</span>`;
  }
  return '';
}
function rowCells(d) {
  const got = downloaded(d);
  const live = state.live.get(d.id);
  const pct = d.status === 'done' ? 100 : d.size ? Math.min(100, (got / d.size) * 100) : 0;
  const speed = d.status === 'running' ? live?.speed || 0 : 0;
  const eta = d.size && speed > 0 ? (d.size - got) / speed : NaN;
  const barCls = d.status === 'paused' || d.status === 'waiting' ? 'paused' : d.status === 'failed' ? 'failed' : (!d.size && d.status === 'running' ? 'unknown' : '');
  return {
    size: d.size ? fmtBytes(d.size) : d.status === 'running' ? fmtBytes(got) : '—',
    prog: `<div class="prog"><div class="bar ${barCls}"><i style="width:${pct}%"></i></div><span class="pct">${d.size || d.status === 'done' ? Math.floor(pct) + '%' : ''}</span></div>`,
    speed: d.status === 'running' ? fmtSpeed(speed) : '',
    eta: d.status === 'running' ? fmtEta(eta) : '',
    status: statusCell(d),
  };
}
function renderRows() {
  const rows = visible();
  const tb = $('#rows');
  tb.innerHTML = rows.map((d) => {
    const c = rowCells(d);
    return `<tr data-id="${d.id}" class="${state.selected.has(d.id) ? 'sel' : ''}">
      <td class="c-name"><div class="name"><span class="ico ${d.category}"><svg><use href="#${CAT_ICON[d.category] || 'i-file'}"/></svg></span>
        <span class="txt">${esc(d.fileName)}<span class="host">${esc(host(d.url))}</span></span></div></td>
      <td class="c-size">${c.size}</td><td class="c-prog">${c.prog}</td><td class="c-speed">${c.speed}</td>
      <td class="c-eta">${c.eta}</td><td class="c-status">${c.status}</td></tr>`;
  }).join('');
  renderEmpty(rows.length);
}
function updateRow(d) {
  const tr = document.querySelector(`tr[data-id="${d.id}"]`);
  if (!tr) return;
  const c = rowCells(d);
  const cells = tr.children;
  cells[1].textContent = c.size;
  const bar = cells[2].querySelector('.bar i');
  const pct = cells[2].querySelector('.pct');
  const tmp = document.createElement('div');
  tmp.innerHTML = c.prog;
  bar.style.width = tmp.querySelector('.bar i').style.width;
  pct.textContent = tmp.querySelector('.pct').textContent;
  cells[3].textContent = c.speed;
  cells[4].textContent = c.eta;
  if (cells[5].innerHTML !== c.status) cells[5].innerHTML = c.status;
}

function renderEmpty(count) {
  const el = $('#empty');
  el.hidden = count > 0;
  if (count > 0) return;
  if (state.list.length && (state.filter !== 'all' || state.search)) {
    el.innerHTML = `<div class="empty-card"><h2>Nothing here</h2><p>No downloads match this view.</p>
      <button class="btn" data-act="show-all">Show all downloads</button></div>`;
    return;
  }
  el.innerHTML = `<div class="empty-card">
    <h2>No downloads yet</h2>
    <p>Druto splits each file into many parts and downloads them at the same time, so big files finish sooner and survive a dropped connection.</p>
    <ol>
      <li>Copy a link and press <kbd>Ctrl</kbd> + <kbd>V</kbd> in this window, or</li>
      <li>Add the Druto extension to your browser: downloads you click there come here by themselves.</li>
    </ol>
    <button class="btn primary" data-act="add"><svg><use href="#i-plus"/></svg>Add a link</button></div>`;
}
$('#empty').addEventListener('click', (e) => {
  const a = e.target.closest('[data-act]')?.dataset.act;
  if (a === 'add') openAdd();
  if (a === 'show-all') { state.filter = 'all'; state.search = ''; $('#search').value = ''; renderAll(); }
});

$('#rows').addEventListener('click', (e) => {
  const tr = e.target.closest('tr');
  if (!tr) return;
  const id = tr.dataset.id;
  if (e.shiftKey && state.anchor) {
    const ids = visible().map((d) => d.id);
    const [a, b] = [ids.indexOf(state.anchor), ids.indexOf(id)].sort((x, y) => x - y);
    state.selected = new Set(ids.slice(a, b + 1));
  } else if (e.ctrlKey) {
    state.selected.has(id) ? state.selected.delete(id) : state.selected.add(id);
    state.anchor = id;
  } else {
    state.selected = new Set([id]);
    state.anchor = id;
  }
  renderRows();
  renderDetail();
  renderToolbar();
});
$('#rows').addEventListener('dblclick', (e) => {
  const id = e.target.closest('tr')?.dataset.id;
  const d = state.list.find((x) => x.id === id);
  if (!d) return;
  if (d.status === 'done') call('open_file', { id });
  else if (d.status === 'paused' || d.status === 'failed') call('resume', { ids: [id] });
});

/* ---------- detail ---------- */
const QUALITY = { best: 'Best quality', mp3: 'MP3 audio', m4a: 'M4A audio' };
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
  if (file) line2 = `<span>Resume: <b>${d.probed ? (d.resumable ? 'supported' : 'not supported by this server') : 'checking…'}</b></span>`;
  if (d.kind === 'media') line2 = `<span>Quality: <b>${esc(QUALITY[d.mediaFormat] || (d.mediaFormat ? d.mediaFormat + 'p' : 'Best'))}</b></span>`;
  if (torrent) line2 = `<span>Torrent: <b>${realFiles.length ? `${realFiles.length} file${realFiles.length === 1 ? '' : 's'}` : 'details not in yet'}</b></span>`;
  el.innerHTML = `
    <div><h3>${esc(d.fileName)}</h3>
      <div class="meta">
        <span><b id="dGot">${fmtBytes(got)}</b> of ${fmtBytes(d.size)}</span>
        ${line2}
        ${d.status === 'running' && file ? `<span>Connections: <b id="dConn">${live?.conns ?? 0}</b> of ${d.connections}</span>` : ''}
        ${d.status === 'running' && torrent ? `<span>People sharing: <b id="dConn">${live?.conns ?? 0}</b></span>` : ''}
        <span>Folder: <b>${esc(d.dir)}</b></span>
      </div></div>
    <div class="acts">
      ${d.status === 'done' ? `<button class="btn" data-a="open"><svg><use href="#i-file"/></svg>Open</button>` : ''}
      <button class="btn" data-a="folder"><svg><use href="#i-folder"/></svg>Show in folder</button>
      ${d.status === 'done' && !torrent ? `<button class="btn" data-a="hash">SHA-256</button>` : ''}
      ${file && stoppable ? `<button class="btn" data-a="newlink"><svg><use href="#i-link"/></svg>New link</button>` : ''}
      ${d.status !== 'running' && d.status !== 'done' && d.immediate ? `<button class="btn" data-a="queue"><svg><use href="#i-queue"/></svg>Move to queue</button>` : ''}
      ${(stoppable || d.status === 'done') && !torrent ? `<button class="btn" data-a="restart"><svg><use href="#i-redo"/></svg>Restart</button>` : ''}
      <button class="btn" data-a="copy">Copy link</button>
    </div>
    <div class="url" title="${esc(d.url)}">${esc(d.url)}</div>
    ${d.error ? `<div class="err">${esc(d.error)}</div>` : ''}
    ${d.verified === true ? `<div class="ok">SHA-256 matched: the file is exactly the one the website published.</div>` : ''}
    ${file && d.status !== 'done' && d.size ? `<div class="segmap"><canvas id="segCanvas" height="22"></canvas>
      <div class="legend"><span id="dParts">${parts}</span> part${parts === 1 ? '' : 's'}. Each coloured block is a piece already on your disk; free connections take over the biggest remaining piece.</div></div>` : ''}
    ${torrent && realFiles.length > 1 ? `<div class="tor-box"><div class="tor-head"><b>Files</b><span class="muted">Untick files you do not want, then save.</span><span class="grow"></span>
      <button type="button" class="btn" data-a="files">Save file choice</button></div>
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
  if (a === 'open') call('open_file', { id });
  if (a === 'folder') call('show_in_folder', { id });
  if (a === 'restart') call('restart', { id });
  if (a === 'queue') call('enqueue', { ids: [id] });
  if (a === 'copy') { await navigator.clipboard.writeText(d.url); toast('Link copied'); }
  if (a === 'newlink') askNewLink(id);
  if (a === 'files') {
    const c = checkedFiles($('#dFiles'));
    if (!c.on.length) { toast('Tick at least one file'); return; }
    await call('set_torrent_files', { id, files: c.on });
    toast('File choice saved');
  }
  if (a === 'hash') {
    toast('Calculating SHA-256…', 60000);
    const h = await call('file_hash', { id });
    await navigator.clipboard.writeText(h);
    toast(`SHA-256 copied: ${h.slice(0, 16)}…`, 5000);
  }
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

/* ---------- toolbar ---------- */
function selectedDownloads() { return state.list.filter((d) => state.selected.has(d.id)); }
function renderToolbar() {
  const sel = selectedDownloads();
  $('#btnResume').disabled = !sel.some((d) => d.status === 'paused' || d.status === 'failed');
  $('#btnPause').disabled = !sel.some((d) => d.status === 'running' || d.status === 'waiting');
  $('#btnDelete').disabled = sel.length === 0;
  const q = $('#btnQueue');
  q.classList.toggle('on', state.queueRunning);
  q.querySelector('span').textContent = state.queueRunning ? 'Stop queue' : 'Start queue';
  const waiting = state.list.filter((d) => d.status === 'waiting' && !d.immediate).length;
  const s = state.settings;
  $('#queueHint').innerHTML = `<span class="dot ${state.queueRunning ? 'on' : ''}"></span>${state.queueRunning ? 'Queue running' : 'Queue stopped'}${waiting ? `, ${waiting} waiting` : ''}`
    + (s?.scheduleOn ? `<br>Starts daily at ${s.scheduleStart}` : '');
}
function renderTotal() {
  let total = 0;
  for (const d of state.list) if (d.status === 'running') total += state.live.get(d.id)?.speed || 0;
  $('#totalSpeed').textContent = fmtSpeed(total);
  document.title = total > 0 ? `${fmtSpeed(total)} · Druto` : 'Druto Download Manager';
}
function renderAll() { renderFilters(); renderRows(); renderDetail(); renderToolbar(); renderTotal(); }

$('#btnResume').onclick = () => call('resume', { ids: [...state.selected] });
$('#btnPause').onclick = () => call('pause', { ids: [...state.selected] });
$('#btnDelete').onclick = () => askDelete();
$('#btnQueue').onclick = () => call('set_queue', { on: !state.queueRunning });
$('#btnAdd').onclick = () => openAdd();
$('#btnSettings').onclick = () => openSettings();
$('#search').addEventListener('input', (e) => { state.search = e.target.value.trim(); renderRows(); });

function askDelete() {
  const ids = [...state.selected];
  if (!ids.length) return;
  const dlg = $('#delDlg');
  $('#delTitle').textContent = ids.length === 1 ? 'Delete this download?' : `Delete ${ids.length} downloads?`;
  $('#delFiles').checked = false;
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
  $('#addName').placeholder = 'Name from the server';
  $('#addDir').value = '';
  $('#addHash').value = '';
  $('#addConn').value = state.settings?.connections ?? 16;
  $('#addConnOut').textContent = $('#addConn').value;
  $('#addError').textContent = '';
  $('#addProbe').innerHTML = '';
  setKind('file');
  const dlg = $('#addDlg');
  if (!dlg.open) dlg.showModal();
  (prefill.url ? $('#addStart') : $('#addUrl')).focus();
  if (prefill.url) runProbe();
}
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
      ? `<span>You downloaded this already${when ? ' on ' + esc(when) : ''}: <b>${esc(same.fileName)}</b>.</span><button type="button" class="btn" data-n="open" data-id="${same.id}">Open it</button><span class="muted">Start download gets a fresh copy.</span>`
      : `<span>This link is already in your list: <b>${esc(same.fileName)}</b>.</span><button type="button" class="btn" data-n="show" data-id="${same.id}">Show it</button>`);
    return;
  }
  const name = $('#addName').value.trim() || state.pendingAdd?.fileName;
  if (add.kind !== 'file' || !name) return;
  const stuck = state.list.find((d) => d.kind === 'file' && d.fileName === name && (d.status === 'failed' || d.status === 'paused') && d.downloaded > 0);
  if (stuck) {
    notice(`<span><b>${esc(stuck.fileName)}</b> stopped at ${fmtBytes(stuck.downloaded)}. Carry it on with this new link instead of starting over?</span><button type="button" class="btn primary" data-n="refresh" data-id="${stuck.id}">Continue it</button>`);
  }
}
$('#addNotice').addEventListener('click', async (e) => {
  const b = e.target.closest('[data-n]');
  if (!b) return;
  const id = b.dataset.id;
  if (b.dataset.n === 'open') call('open_file', { id });
  if (b.dataset.n === 'show') { $('#addDlg').close(); state.filter = 'all'; state.selected = new Set([id]); renderAll(); }
  if (b.dataset.n === 'refresh') {
    const extra = state.pendingAdd || {};
    b.disabled = true;
    try {
      await invoke('refresh_link', { id, url: urls()[0], referer: extra.referer ?? null, cookies: extra.cookies ?? null, userAgent: extra.userAgent ?? null });
      $('#addDlg').close();
      toast('Carrying on where it stopped');
    } catch (err) { $('#addError').textContent = String(err); b.disabled = false; }
  }
});

async function runProbe() {
  const list = urls();
  const box = $('#addProbe');
  $('#addError').textContent = '';
  if (list.length !== 1 || !isLink(list[0])) {
    setKind('file');
    box.innerHTML = list.length > 1 ? `<span class="tag">${list.length} links. Each goes to the right place: files, videos and torrents.</span>` : '';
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
    box.innerHTML = `<span class="tag warn"><svg><use href="#i-alert"/></svg>This site locks its videos (DRM). Druto does not download from it.</span>`;
    return;
  }
  const extra = state.pendingAdd || {};
  try {
    if (kind === 'media') {
      box.innerHTML = '<span class="tag" id="toolsMsg">Reading the video page…</span>';
      const p = await invoke('media_probe', { url: u, playlist: false });
      if (seq !== probeSeq) return;
      add.media = p;
      showMedia(p);
      box.innerHTML = '';
    } else if (kind === 'torrent') {
      box.innerHTML = /^magnet:|^[a-f0-9]{40}$/i.test(u)
        ? '<span class="tag">Asking other people for this torrent\u2019s file list…</span>'
        : '<span class="tag">Reading the torrent…</span>';
      const t = await invoke('torrent_info', { src: u, referer: extra.referer ?? null, cookies: extra.cookies ?? null });
      if (seq !== probeSeq) return;
      add.torrent = t;
      showTorrent(t);
      box.innerHTML = '';
    } else {
      box.innerHTML = '<span class="tag">Checking the link…</span>';
      const p = await invoke('probe', { url: u, referer: extra.referer ?? null, cookies: extra.cookies ?? null, userAgent: extra.userAgent ?? null });
      if (seq !== probeSeq) return;
      if (!$('#addName').value) $('#addName').placeholder = p.fileName || 'Name from the server';
      box.innerHTML = `<span class="tag"><b>${esc(p.fileName)}</b></span><span class="tag">${p.size ? fmtBytes(p.size) : 'Size unknown'}</span>`
        + (p.ranges ? `<span class="tag good"><svg><use href="#i-check"/></svg>Resume and multi-connection supported</span>`
          : `<span class="tag warn"><svg><use href="#i-alert"/></svg>This server allows only one connection and no resume</span>`);
      if (/^text\/html/.test(p.mime || '')) {
        box.innerHTML += `<span class="tag">This is a web page. <button type="button" class="link-btn" id="tryVideo">Look for a video on it</button></span>`;
      }
      checkKnown(u);
    }
  } catch (e) {
    if (seq !== probeSeq) return;
    box.innerHTML = `<span class="tag warn"><svg><use href="#i-alert"/></svg>${esc(e)}</span>`
      + (kind === 'torrent' ? '<span class="tag">Start download still works: Druto keeps looking.</span>' : '');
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
  if (p.playlist) bits.push(`Playlist, ${p.entries.length} videos`);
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
  $('#mFormat').innerHTML = opts.map((o) => `<option value="${o.id}" ${o.id === pick ? 'selected' : ''}>${esc(o.label)}${o.size ? ' · ' + fmtBytes(o.size) : ''}</option>`).join('');
  const row = $('#mListRow');
  if (p.playlist) {
    row.hidden = false; $('#mList').checked = true;
    $('#mListLabel').textContent = `All ${p.entries.length} videos, together in a folder named after the playlist`;
  } else if (p.inPlaylist) {
    row.hidden = false; $('#mList').checked = false;
    $('#mListLabel').textContent = 'Download the whole playlist this video is in, in its own folder';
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
function showTorrent(t) {
  $('#addTorrent').hidden = false;
  $('#tName').textContent = t.name;
  const real = t.files.filter((f) => f.name);
  $('#tSize').textContent = `${fmtBytes(t.size)}, ${real.length} file${real.length === 1 ? '' : 's'}${real.length > 1 ? ', saved in its own folder' : ''}`;
  $('#tFiles').innerHTML = torrentRows(t.files, false);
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
  const f = await dialog.open({ multiple: false, filters: [{ name: 'Torrent files', extensions: ['torrent'] }] });
  if (f) { $('#addUrl').value = f; runProbe(); }
};
async function submitAdd(start) {
  const list = urls();
  const err = $('#addError');
  if (!list.length) { err.textContent = 'Paste a link first.'; return; }
  const bad = list.find((u) => !isLink(u));
  if (bad) { err.textContent = `This is not a link Druto can download: ${bad}`; return; }
  const extra = state.pendingAdd || {};
  const dir = $('#addDir').value.trim() || null;
  const one = list.length === 1;
  try {
    if (one && add.kind === 'media') {
      const format = $('#mFormat').value || state.settings?.videoQuality || 'best';
      if (!$('#mListRow').hidden && $('#mList').checked) {
        $('#addStart').disabled = true;
        const n = await invoke('add_playlist', { url: list[0], format, dir, start });
        $('#addDlg').close();
        toast(`Added ${n} videos from the playlist`);
        return;
      }
      await invoke('add', { req: { url: list[0], kind: 'media', mediaFormat: format, title: add.media?.title ?? null, dir, start, referer: extra.referer ?? null } });
    } else if (one && add.kind === 'torrent') {
      let onlyFiles = null;
      if (add.torrent) {
        const c = checkedFiles($('#tFiles'));
        if (!c.on.length) { err.textContent = 'Tick at least one file.'; return; }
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
    toast(start ? `Started ${list.length > 1 ? list.length + ' downloads' : 'download'}` : 'Added to the queue');
  } catch (e) { err.textContent = String(e); } finally { $('#addStart').disabled = false; }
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
  $('#linkError').textContent = 'Checking the new link…';
  try {
    await invoke('refresh_link', { id: $('#linkDlg').dataset.id, url: $('#linkUrl').value.trim(), referer: null, cookies: null, userAgent: null });
    $('#linkDlg').close();
    toast('Carrying on where it stopped');
  } catch (err) { $('#linkError').textContent = String(err); } finally { ok.disabled = false; }
});

/* ---------- settings ---------- */
function openSettings() {
  const s = state.settings;
  $('#sDir').value = s.dir; $('#sCat').checked = s.categorize;
  $('#sConn').value = s.connections; $('#sPar').value = s.maxParallel; $('#sLimit').value = s.speedLimitKb;
  $('#sSched').checked = s.scheduleOn; $('#sStart').value = s.scheduleStart; $('#sStop').value = s.scheduleStop;
  $('#sIntercept').checked = s.intercept; $('#sAsk').checked = s.askBefore;
  $('#sQuality').value = s.videoQuality || '1080'; $('#sSeed').checked = s.seed;
  $('#sNotify').checked = s.notify; $('#sRetry').checked = s.autoRetry; $('#sAfter').value = s.afterQueue || 'nothing';
  $('#sPortNote').textContent = `The browser extension talks to Druto on this PC only (port ${s.port}).`;
  $('#setDlg').showModal();
}
$('#setCancel').onclick = () => $('#setDlg').close();
$('#sHandler').onclick = async () => {
  await call('set_file_handler', { on: true });
  toast('Magnet links and .torrent files now open in Druto');
};
$('#sBrowse').onclick = async () => { const d = await dialog.open({ directory: true, defaultPath: $('#sDir').value }); if (d) $('#sDir').value = d; };
$('#setForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const s = { ...state.settings,
    dir: $('#sDir').value.trim(), categorize: $('#sCat').checked,
    connections: Number($('#sConn').value) || 16, maxParallel: Number($('#sPar').value) || 3, speedLimitKb: Math.max(0, Number($('#sLimit').value) || 0),
    scheduleOn: $('#sSched').checked, scheduleStart: $('#sStart').value || '02:00', scheduleStop: $('#sStop').value || '08:00',
    intercept: $('#sIntercept').checked, askBefore: $('#sAsk').checked,
    videoQuality: $('#sQuality').value, seed: $('#sSeed').checked, notify: $('#sNotify').checked,
    autoRetry: $('#sRetry').checked, afterQueue: $('#sAfter').value };
  await call('set_settings', { settings: s });
  $('#setDlg').close();
  toast('Settings saved');
});

/* ---------- keyboard and paste ---------- */
document.addEventListener('keydown', (e) => {
  if (document.querySelector('dialog[open]')) return;
  if (e.target.matches('input, textarea')) return;
  if (e.key === 'Delete') askDelete();
  if (e.key === ' ') {
    e.preventDefault();
    const sel = selectedDownloads();
    if (sel.some((d) => d.status === 'running' || d.status === 'waiting')) call('pause', { ids: sel.map((d) => d.id) });
    else if (sel.length) call('resume', { ids: sel.map((d) => d.id) });
  }
  if (e.ctrlKey && e.key.toLowerCase() === 'a') { e.preventDefault(); state.selected = new Set(visible().map((d) => d.id)); renderRows(); renderToolbar(); renderDetail(); }
  if (e.ctrlKey && e.key.toLowerCase() === 'n') { e.preventDefault(); openAdd(); }
});
document.addEventListener('paste', (e) => {
  if (document.querySelector('dialog[open]') || e.target.matches('input, textarea')) return;
  const text = e.clipboardData.getData('text').trim();
  if (/^(https?:\/\/|magnet:)/i.test(text)) { e.preventDefault(); openAdd({ url: text }); }
});
window.addEventListener('resize', () => renderDetail());

/* ---------- backend events ---------- */
function applySnapshot(s) {
  state.list = s.downloads;
  state.settings = s.settings;
  state.queueRunning = s.queueRunning;
  const ids = new Set(s.downloads.map((d) => d.id));
  for (const id of [...state.selected]) if (!ids.has(id)) state.selected.delete(id);
  for (const id of [...state.live.keys()]) {
    const d = s.downloads.find((x) => x.id === id);
    if (!d || d.status !== 'running') state.live.delete(id);
  }
  renderAll();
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
listen('add-request', (e) => {
  const b = e.payload;
  openAdd({ url: b.url, fileName: b.fileName, extra: { referer: b.referer, cookies: b.cookies, userAgent: b.userAgent, kind: b.kind, mime: b.mime, fileName: b.fileName } });
});
// First-time download of the video tools: show how far it got.
listen('tools', (e) => {
  const el = document.getElementById('toolsMsg');
  if (el) el.textContent = `${e.payload} (one time only)`;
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
  toast('Shutdown cancelled');
};

call('snapshot').then(async (s) => {
  applySnapshot(s);
  // Windows opened Druto with a magnet link or .torrent file.
  const pending = await invoke('take_pending').catch(() => []);
  if (pending.length) openAdd({ url: pending.join('\n') });
});
