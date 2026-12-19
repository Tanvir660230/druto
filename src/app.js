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
  { id: 'Other', label: 'Other', icon: 'i-file' },
];
const CAT_ICON = { Video: 'i-video', Music: 'i-music', Compressed: 'i-zip', Programs: 'i-app', Documents: 'i-doc', Images: 'i-image', Other: 'i-file' };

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
    case 'running': return `<span class="st running"><svg><use href="#i-down"/></svg>${live?.conns ? `${live.conns} connections` : 'Connecting…'}</span>`;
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
function renderDetail() {
  const el = $('#detail');
  const d = state.selected.size === 1 ? state.list.find((x) => state.selected.has(x.id)) : null;
  el.hidden = !d;
  if (!d) return;
  const live = state.live.get(d.id);
  const got = downloaded(d);
  const parts = (live?.segments || d.segments || []).length;
  el.innerHTML = `
    <div><h3>${esc(d.fileName)}</h3>
      <div class="meta">
        <span><b id="dGot">${fmtBytes(got)}</b> of ${fmtBytes(d.size)}</span>
        <span>Resume: <b>${d.probed ? (d.resumable ? 'supported' : 'not supported by this server') : 'checking…'}</b></span>
        ${d.status === 'running' ? `<span>Connections: <b id="dConn">${live?.conns ?? 0}</b> of ${d.connections}</span>` : ''}
        <span>Folder: <b>${esc(d.dir)}</b></span>
      </div></div>
    <div class="acts">
      ${d.status === 'done' ? `<button class="btn" data-a="open"><svg><use href="#i-file"/></svg>Open</button>` : ''}
      <button class="btn" data-a="folder"><svg><use href="#i-folder"/></svg>Show in folder</button>
      ${d.status === 'done' ? `<button class="btn" data-a="hash">SHA-256</button>` : ''}
      ${d.status !== 'running' && d.status !== 'done' && d.immediate ? `<button class="btn" data-a="queue"><svg><use href="#i-queue"/></svg>Move to queue</button>` : ''}
      ${d.status === 'failed' || d.status === 'paused' || d.status === 'done' ? `<button class="btn" data-a="restart"><svg><use href="#i-redo"/></svg>Restart</button>` : ''}
      <button class="btn" data-a="copy">Copy link</button>
    </div>
    <div class="url" title="${esc(d.url)}">${esc(d.url)}</div>
    ${d.error ? `<div class="err">${esc(d.error)}</div>` : ''}
    ${d.verified === true ? `<div class="ok">SHA-256 matched: the file is exactly the one the website published.</div>` : ''}
    ${d.status !== 'done' && d.size ? `<div class="segmap"><canvas id="segCanvas" height="22"></canvas>
      <div class="legend"><span id="dParts">${parts}</span> part${parts === 1 ? '' : 's'}. Each coloured block is a piece already on your disk; free connections take over the biggest remaining piece.</div></div>` : ''}`;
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
function openAdd(prefill = {}) {
  state.pendingAdd = prefill.extra || null;
  $('#addUrl').value = prefill.url || '';
  $('#addName').value = prefill.fileName || '';
  $('#addDir').value = '';
  $('#addHash').value = '';
  $('#addConn').value = state.settings?.connections ?? 16;
  $('#addConnOut').textContent = $('#addConn').value;
  $('#addError').textContent = '';
  $('#addProbe').innerHTML = '';
  const dlg = $('#addDlg');
  if (!dlg.open) dlg.showModal();
  (prefill.url ? $('#addStart') : $('#addUrl')).focus();
  if (prefill.url) runProbe();
}
function urls() { return $('#addUrl').value.split(/\s+/).map((s) => s.trim()).filter(Boolean); }
async function runProbe() {
  const list = urls();
  const box = $('#addProbe');
  if (list.length !== 1 || !/^https?:\/\//i.test(list[0])) {
    box.innerHTML = list.length > 1 ? `<span class="tag">${list.length} links</span>` : '';
    return;
  }
  const seq = ++probeSeq;
  box.innerHTML = '<span class="tag">Checking the link…</span>';
  try {
    const extra = state.pendingAdd || {};
    const p = await invoke('probe', { url: list[0], referer: extra.referer ?? null, cookies: extra.cookies ?? null, userAgent: extra.userAgent ?? null });
    if (seq !== probeSeq) return;
    if (!$('#addName').value) $('#addName').placeholder = p.fileName || 'Name from the server';
    box.innerHTML = `<span class="tag"><b>${esc(p.fileName)}</b></span><span class="tag">${p.size ? fmtBytes(p.size) : 'Size unknown'}</span>`
      + (p.ranges ? `<span class="tag good"><svg><use href="#i-check"/></svg>Resume and multi-connection supported</span>`
        : `<span class="tag warn"><svg><use href="#i-alert"/></svg>This server allows only one connection and no resume</span>`);
  } catch (e) {
    if (seq !== probeSeq) return;
    box.innerHTML = `<span class="tag warn"><svg><use href="#i-alert"/></svg>${esc(e)}</span>`;
  }
}
$('#addUrl').addEventListener('input', () => { clearTimeout(probeTimer); probeTimer = setTimeout(runProbe, 450); });
$('#addConn').addEventListener('input', (e) => { $('#addConnOut').textContent = e.target.value; });
$('#addCancel').onclick = () => $('#addDlg').close();
$('#addBrowse').onclick = async () => {
  const dir = await dialog.open({ directory: true, defaultPath: $('#addDir').value || state.settings?.dir });
  if (dir) $('#addDir').value = dir;
};
async function submitAdd(start) {
  const list = urls();
  const err = $('#addError');
  if (!list.length) { err.textContent = 'Paste a link first.'; return; }
  const bad = list.find((u) => !/^https?:\/\//i.test(u));
  if (bad) { err.textContent = `This is not a web link: ${bad}`; return; }
  const extra = state.pendingAdd || {};
  try {
    for (const url of list) {
      await invoke('add', { req: {
        url,
        fileName: list.length === 1 ? ($('#addName').value.trim() || null) : null,
        dir: $('#addDir').value.trim() || null,
        connections: Number($('#addConn').value),
        checksum: $('#addHash').value.trim() || null,
        start,
        referer: extra.referer ?? null,
        cookies: extra.cookies ?? null,
        userAgent: extra.userAgent ?? null,
      } });
    }
    $('#addDlg').close();
    toast(start ? `Started ${list.length > 1 ? list.length + ' downloads' : 'download'}` : 'Added to the queue');
  } catch (e) { err.textContent = String(e); }
}
$('#addForm').addEventListener('submit', (e) => { e.preventDefault(); submitAdd(true); });
$('#addLater').onclick = () => submitAdd(false);

/* ---------- settings ---------- */
function openSettings() {
  const s = state.settings;
  $('#sDir').value = s.dir; $('#sCat').checked = s.categorize;
  $('#sConn').value = s.connections; $('#sPar').value = s.maxParallel; $('#sLimit').value = s.speedLimitKb;
  $('#sSched').checked = s.scheduleOn; $('#sStart').value = s.scheduleStart; $('#sStop').value = s.scheduleStop;
  $('#sIntercept').checked = s.intercept; $('#sAsk').checked = s.askBefore;
  $('#sPortNote').textContent = `The browser extension talks to Druto on this PC only (port ${s.port}).`;
  $('#setDlg').showModal();
}
$('#setCancel').onclick = () => $('#setDlg').close();
$('#sBrowse').onclick = async () => { const d = await dialog.open({ directory: true, defaultPath: $('#sDir').value }); if (d) $('#sDir').value = d; };
$('#setForm').addEventListener('submit', async (e) => {
  e.preventDefault();
  const s = { ...state.settings,
    dir: $('#sDir').value.trim(), categorize: $('#sCat').checked,
    connections: Number($('#sConn').value) || 16, maxParallel: Number($('#sPar').value) || 3, speedLimitKb: Math.max(0, Number($('#sLimit').value) || 0),
    scheduleOn: $('#sSched').checked, scheduleStart: $('#sStart').value || '02:00', scheduleStop: $('#sStop').value || '08:00',
    intercept: $('#sIntercept').checked, askBefore: $('#sAsk').checked };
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
  if (/^https?:\/\//i.test(text)) { e.preventDefault(); openAdd({ url: text }); }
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
  openAdd({ url: b.url, fileName: b.fileName, extra: { referer: b.referer, cookies: b.cookies, userAgent: b.userAgent } });
});

call('snapshot').then(applySnapshot);
