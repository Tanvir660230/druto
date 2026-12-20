// Druto browser extension: hands downloads to the Druto app on this PC.
// Chrome runs this as a service worker; Firefox loads config.js before it.
if (typeof DRUTO === 'undefined' && typeof importScripts === 'function') importScripts('config.js');

const FIRST_PORT = 47913;
const PORTS = 10; // the app moves to the next port when another program holds this one
const HEADERS = { 'Content-Type': 'application/json', 'X-Druto': '1' };

// Streaming services that lock their videos (DRM): nothing to grab there.
const BLOCKED_HOSTS = /(^|\.)(netflix\.com|nflxvideo\.net|primevideo\.com|amazonvideo\.com|hotstar\.com|disneyplus\.com|spotify\.com|chorki\.com|hoichoi\.tv|bongobd\.com|binge\.buzz|toffeelive\.com)$/i;
// YouTube serves video in small pieces; the app reads the page itself instead.
const PAGE_ONLY_HOSTS = /(^|\.)(youtube\.com|youtu\.be|googlevideo\.com)$/i;
const YOUTUBE = /(^|\.)(youtube\.com|youtu\.be|youtube-nocookie\.com)$/i;
const HLS = /mpegurl/i;
const MEDIA_EXT = /\.(mp4|m4v|webm|mkv|mov|flv|mp3|m4a|aac|ogg|opus|wav|flac)(\?|#|$)/i;
const MIN_MEDIA = 512 * 1024; // smaller responses are usually stream fragments or previews
const DEFAULTS = { intercept: true, minSizeKb: 1024, skipSites: [] };

const msg = (id, sub) => chrome.i18n.getMessage(id, sub) || id;
const hostOf = (u) => { try { return new URL(u).hostname.replace(/^www\./, '').toLowerCase(); } catch { return ''; } };
const isYoutube = (u) => YOUTUBE.test(hostOf(u));

/* ---------- state that survives the service worker sleeping ---------- */
// Chrome stops the worker after about 30 idle seconds; storage.session keeps the
// media found on each tab until it wakes.
const session = chrome.storage.session || null;
const media = new Map(); // tabId -> Map(key -> item)
const loaded = (async () => {
  if (!session) return;
  const s = await session.get('media').catch(() => ({}));
  for (const [tab, list] of Object.entries(s.media || {})) media.set(Number(tab), new Map(list));
})();
let saveTimer = null;
function save() {
  if (!session) return;
  clearTimeout(saveTimer);
  saveTimer = setTimeout(() => {
    session.set({ media: Object.fromEntries([...media].map(([tab, list]) => [tab, [...list]])) }).catch(() => {});
  }, 250);
}

async function options() {
  return { ...DEFAULTS, ...(await chrome.storage.local.get(Object.keys(DEFAULTS))) };
}

/* ---------- finding the app ---------- */
let app = null;
let port = null;
let lastPing = 0;
async function tryPort(p) {
  try {
    const r = await fetch(`http://127.0.0.1:${p}/ping`, { headers: { 'X-Druto': '1' }, signal: AbortSignal.timeout(4000) });
    if (!r.ok) return null;
    const j = await r.json();
    return j?.app === 'Druto' ? j : null;
  } catch {
    return null;
  }
}
async function ping(force = false) {
  if (!force && Date.now() - lastPing < 4000) return app;
  lastPing = Date.now();
  const saved = port ?? (session ? (await session.get('port').catch(() => ({}))).port : null);
  const order = [...new Set([saved, ...Array.from({ length: PORTS }, (_, i) => FIRST_PORT + i)].filter(Boolean))];
  for (const p of order) {
    const j = await tryPort(p);
    if (j) {
      app = j;
      if (port !== p) {
        port = p;
        session?.set({ port: p }).catch(() => {});
      }
      return app;
    }
  }
  app = null;
  return null;
}

async function cookieHeader(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

// Returns { ok } or { ok: false, fallback | offline | youtube }.
async function sendToApp(item) {
  if (!DRUTO.youtube && isYoutube(item.url)) return { ok: false, youtube: true };
  if (!(await ping())) return { ok: false, offline: true };
  const body = {
    url: item.url,
    fileName: item.fileName || null,
    referer: item.referer || null,
    size: item.size || null,
    mime: item.mime || null,
    kind: item.kind || null,
    cookies: /^https?:/i.test(item.url) ? (await cookieHeader(item.url)) || null : null,
    userAgent: navigator.userAgent,
    check: !!item.check,
  };
  try {
    const r = await fetch(`http://127.0.0.1:${port}/add`, { method: 'POST', headers: HEADERS, body: JSON.stringify(body) });
    const j = await r.json().catch(() => ({}));
    return { ok: r.ok && j.ok !== false, fallback: !!j.fallback };
  } catch {
    app = null;
    lastPing = 0;
    return { ok: false, offline: true };
  }
}

const baseName = (p) => (p || '').split(/[\\/]/).pop();
function skipped(opt, ...urls) {
  const sites = (opt.skipSites || []).map((s) => s.toLowerCase());
  return urls.some((u) => {
    const h = hostOf(u);
    return h && sites.some((s) => h === s || h.endsWith(`.${s}`));
  });
}

/* ---------- taking over the browser's downloads ---------- */
chrome.downloads.onCreated.addListener(async (d) => {
  await loaded;
  const url = d.finalUrl || d.url;
  if (!/^https?:/i.test(url)) return; // blob:, data: and file: stay in the browser
  // Another extension's download is that extension's business.
  if (d.byExtensionId && d.byExtensionId !== chrome.runtime.id) return;
  if (d.state && d.state !== 'in_progress') return;
  const opt = await options();
  if (!opt.intercept || skipped(opt, url, d.referrer)) return;
  if (!DRUTO.youtube && (isYoutube(url) || isYoutube(d.referrer))) return;
  const min = (opt.minSizeKb || 0) * 1024;
  const known = d.fileSize > 0 ? d.fileSize : d.totalBytes > 0 ? d.totalBytes : 0;
  if (known && known < min) return;
  const info = await ping();
  if (!info || info.intercept === false) return;

  // Hold the browser's copy while Druto makes sure it can fetch the link itself.
  try {
    await chrome.downloads.pause(d.id);
  } catch {
    return; // already finished, or the browser cannot pause it: the browser keeps it
  }
  const resume = () => chrome.downloads.resume(d.id).catch(() => {});
  const [now] = await chrome.downloads.search({ id: d.id }).catch(() => []);
  if (now && now.state !== 'in_progress') return;
  const size = now?.totalBytes > 0 ? now.totalBytes : known || null;
  if (size && size < min) return resume();

  const r = await sendToApp({
    url,
    fileName: baseName(now?.filename || d.filename),
    referer: d.referrer,
    size,
    mime: d.mime,
    check: true,
  });
  if (r.ok) {
    await chrome.downloads.cancel(d.id).catch(() => {});
    await chrome.downloads.erase({ id: d.id }).catch(() => {});
  } else {
    resume(); // Druto could not take it (login form, one-time link, app closed): the browser finishes it
  }
});

/* ---------- right-click menu ---------- */
function setupMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({ id: 'druto-link', title: msg('menuLink'), contexts: ['link', 'video', 'audio', 'image'] });
    chrome.contextMenus.create({ id: 'druto-page', title: msg('menuPage'), contexts: ['page', 'video'] });
  });
}
chrome.runtime.onInstalled.addListener(async (det) => {
  setupMenus();
  // First install without the app: show where to get it.
  if (det.reason === 'install' && !(await ping(true)) && DRUTO.appUrl) chrome.tabs.create({ url: DRUTO.appUrl });
});
// Each browser start says hello, so the app can show this browser as connected.
chrome.runtime.onStartup.addListener(() => { setupMenus(); ping(true); });
chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  let r;
  if (info.menuItemId === 'druto-page') {
    r = await sendToApp({ url: info.pageUrl || tab?.url, kind: 'media' });
  } else {
    const url = info.linkUrl || info.srcUrl;
    if (!url || !/^(https?|magnet):/i.test(url)) return;
    r = await sendToApp({ url, referer: tab?.url });
  }
  if (!r.ok) flag(tab?.id, r.youtube ? 'YT' : 'off');
});

function flag(tabId, text) {
  if (tabId == null) return;
  chrome.action.setBadgeBackgroundColor({ tabId, color: '#b42318' });
  chrome.action.setBadgeText({ tabId, text });
  setTimeout(() => updateBadge(tabId), 4000);
}

/* ---------- video and audio files the page loads ---------- */
function headerMap(list) {
  const h = {};
  for (const x of list || []) h[x.name.toLowerCase()] = x.value;
  return h;
}
chrome.webRequest.onHeadersReceived.addListener(
  (det) => {
    if (det.tabId < 0 || det.statusCode >= 400) return;
    const hostName = hostOf(det.url);
    if (!hostName || BLOCKED_HOSTS.test(hostName) || PAGE_ONLY_HOSTS.test(hostName)) return;
    const h = headerMap(det.responseHeaders);
    const type = (h['content-type'] || '').split(';')[0].trim().toLowerCase();
    // Streams (HLS .m3u8): the app joins the pieces into one video.
    const isStream = HLS.test(type) || /\.m3u8(\?|#|$)/i.test(det.url);
    const isMedia = /^(video|audio)\//.test(type) || (MEDIA_EXT.test(det.url) && !/dash\+xml/.test(type));
    if (!isStream && (!isMedia || /dash/.test(type))) return;
    const total = isStream ? 0 : Number((h['content-range'] || '').split('/')[1]) || Number(h['content-length']) || 0;
    if (total && total < MIN_MEDIA) return;
    loaded.then(() => {
      // Only the first playlist of a stream; the rest are its quality variants and pieces.
      if (isStream && [...(media.get(det.tabId)?.values() || [])].some((x) => x.kind === 'media')) return;
      const key = det.url.replace(/([?&])(range|bytes|start|end)=[^&]*/gi, '$1');
      let list = media.get(det.tabId);
      if (!list) media.set(det.tabId, (list = new Map()));
      if (list.has(key)) return;
      list.set(key, { url: det.url, mime: isStream ? 'stream (HLS)' : type, size: total || null, time: Date.now(), kind: isStream ? 'media' : null });
      // A long page can collect many; keep the newest 40.
      if (list.size > 40) list.delete(list.keys().next().value);
      save();
      updateBadge(det.tabId);
    });
  },
  { urls: ['<all_urls>'], types: ['media', 'other', 'object', 'xmlhttprequest'] },
  ['responseHeaders']
);

function updateBadge(tabId) {
  const n = media.get(tabId)?.size || 0;
  chrome.action.setBadgeBackgroundColor({ tabId, color: '#0e5e4e' }).catch(() => {});
  chrome.action.setBadgeText({ tabId, text: n ? String(n) : '' }).catch(() => {});
}
chrome.tabs.onUpdated.addListener(async (tabId, info) => {
  if (info.status === 'loading' && info.url) {
    await loaded;
    if (media.delete(tabId)) save();
    updateBadge(tabId);
  }
});
chrome.tabs.onRemoved.addListener(async (tabId) => {
  await loaded;
  if (media.delete(tabId)) save();
});

function mediaFor(tabId) {
  return [...(media.get(tabId)?.values() || [])].sort((a, b) => (b.size || 0) - (a.size || 0));
}

/* ---------- popup and page button ---------- */
chrome.runtime.onMessage.addListener((m, sender, reply) => {
  (async () => {
    await loaded;
    if (m.type === 'status') {
      reply({ app: await ping(true), options: await options(), build: DRUTO });
    } else if (m.type === 'set-options') {
      await chrome.storage.local.set(m.value);
      reply({ ok: true });
    } else if (m.type === 'media') {
      reply({ items: mediaFor(m.tabId) });
    } else if (m.type === 'send') {
      const item = { ...m.item, referer: m.item.referer || sender.tab?.url };
      // A video playing from a blob: stream: use the biggest real file the page loaded,
      // or let the app read the page itself (Facebook and most video sites).
      if (!/^(https?|magnet):/i.test(item.url || '')) {
        const best = mediaFor(sender.tab?.id)[0];
        if (best) Object.assign(item, best);
        else Object.assign(item, { url: item.referer, kind: 'media' });
      }
      reply(await sendToApp(item));
    } else {
      reply(null);
    }
  })();
  return true;
});
