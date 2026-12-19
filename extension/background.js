// Druto browser extension: hands downloads to the Druto app on this PC.
const API = 'http://127.0.0.1:47913';
const HEADERS = { 'Content-Type': 'application/json', 'X-Druto': '1' };

// Streaming services whose videos are protected or against their terms to download.
const BLOCKED_HOSTS = /(^|\.)(youtube\.com|youtu\.be|googlevideo\.com|netflix\.com|nflxvideo\.net|primevideo\.com|amazonvideo\.com|hotstar\.com|disneyplus\.com|spotify\.com|chorki\.com|hoichoi\.tv)$/i;
const MEDIA_EXT = /\.(mp4|m4v|webm|mkv|mov|flv|mp3|m4a|aac|ogg|opus|wav|flac)(\?|#|$)/i;
const MIN_MEDIA = 512 * 1024; // smaller responses are usually stream fragments or previews

let app = null;
let lastPing = 0;
const bypass = new Set(); // URLs the browser should keep (Druto could not take them)
const media = new Map(); // tabId -> Map(url -> item)

async function ping(force = false) {
  if (!force && Date.now() - lastPing < 4000) return app;
  lastPing = Date.now();
  try {
    const r = await fetch(`${API}/ping`, { headers: { 'X-Druto': '1' } });
    app = r.ok ? await r.json() : null;
  } catch {
    app = null;
  }
  return app;
}

async function cookieHeader(url) {
  try {
    const list = await chrome.cookies.getAll({ url });
    return list.map((c) => `${c.name}=${c.value}`).join('; ');
  } catch {
    return '';
  }
}

async function sendToApp(item) {
  const body = {
    url: item.url,
    fileName: item.fileName || null,
    referer: item.referer || null,
    size: item.size || null,
    mime: item.mime || null,
    cookies: (await cookieHeader(item.url)) || null,
    userAgent: navigator.userAgent,
  };
  try {
    const r = await fetch(`${API}/add`, { method: 'POST', headers: HEADERS, body: JSON.stringify(body) });
    return r.ok;
  } catch {
    return false;
  }
}

const baseName = (p) => (p || '').split(/[\\/]/).pop();

// Take over downloads the browser starts.
chrome.downloads.onCreated.addListener(async (d) => {
  const url = d.finalUrl || d.url;
  if (!/^https?:/i.test(url)) return; // blob:, data: and file: stay in the browser
  if (bypass.has(url)) {
    bypass.delete(url);
    return;
  }
  const { intercept = true } = await chrome.storage.local.get('intercept');
  if (!intercept) return;
  const info = await ping();
  if (!info || info.intercept === false) return;
  try {
    await chrome.downloads.cancel(d.id);
    await chrome.downloads.erase({ id: d.id });
  } catch {}
  const ok = await sendToApp({
    url,
    fileName: baseName(d.filename),
    referer: d.referrer,
    size: d.fileSize > 0 ? d.fileSize : d.totalBytes > 0 ? d.totalBytes : null,
    mime: d.mime,
  });
  if (!ok) {
    // Druto could not take it: let the browser download it after all.
    bypass.add(url);
    chrome.downloads.download({ url });
  }
});

// Right-click menu.
function setupMenus() {
  chrome.contextMenus.removeAll(() => {
    chrome.contextMenus.create({ id: 'druto-link', title: 'Download with Druto', contexts: ['link', 'video', 'audio', 'image'] });
  });
}
chrome.runtime.onInstalled.addListener(setupMenus);
chrome.runtime.onStartup.addListener(setupMenus);
chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  const url = info.linkUrl || info.srcUrl;
  if (!url || !/^https?:/i.test(url)) return;
  const ok = await sendToApp({ url, referer: tab?.url });
  if (!ok) notifyOffline(tab?.id);
});

function notifyOffline(tabId) {
  if (tabId == null) return;
  chrome.action.setBadgeBackgroundColor({ tabId, color: '#b42318' });
  chrome.action.setBadgeText({ tabId, text: 'off' });
  setTimeout(() => updateBadge(tabId), 4000);
}

// Find video and audio files the page loads.
function headerMap(list) {
  const h = {};
  for (const x of list || []) h[x.name.toLowerCase()] = x.value;
  return h;
}
chrome.webRequest.onHeadersReceived.addListener(
  (det) => {
    if (det.tabId < 0 || det.statusCode >= 400) return;
    let hostName = '';
    try { hostName = new URL(det.url).hostname; } catch { return; }
    if (BLOCKED_HOSTS.test(hostName)) return;
    const h = headerMap(det.responseHeaders);
    const type = (h['content-type'] || '').split(';')[0].trim().toLowerCase();
    const isMedia = /^(video|audio)\//.test(type) || (MEDIA_EXT.test(det.url) && !/mpegurl|dash\+xml/.test(type));
    if (!isMedia || /mpegurl|dash/.test(type)) return;
    const total = Number((h['content-range'] || '').split('/')[1]) || Number(h['content-length']) || 0;
    if (total && total < MIN_MEDIA) return;
    const key = det.url.replace(/([?&])(range|bytes|start|end)=[^&]*/gi, '$1');
    let list = media.get(det.tabId);
    if (!list) media.set(det.tabId, (list = new Map()));
    if (!list.has(key)) {
      list.set(key, { url: det.url, mime: type, size: total || null, time: Date.now() });
      updateBadge(det.tabId);
    }
  },
  { urls: ['<all_urls>'], types: ['media', 'other', 'object', 'xmlhttprequest'] },
  ['responseHeaders']
);

function updateBadge(tabId) {
  const n = media.get(tabId)?.size || 0;
  chrome.action.setBadgeBackgroundColor({ tabId, color: '#0e5e4e' });
  chrome.action.setBadgeText({ tabId, text: n ? String(n) : '' });
}
chrome.tabs.onUpdated.addListener((tabId, info) => {
  if (info.status === 'loading' && info.url) {
    media.delete(tabId);
    updateBadge(tabId);
  }
});
chrome.tabs.onRemoved.addListener((tabId) => media.delete(tabId));

function mediaFor(tabId) {
  return [...(media.get(tabId)?.values() || [])].sort((a, b) => (b.size || 0) - (a.size || 0));
}

chrome.runtime.onMessage.addListener((msg, sender, reply) => {
  (async () => {
    if (msg.type === 'status') {
      const { intercept = true } = await chrome.storage.local.get('intercept');
      reply({ app: await ping(true), intercept });
    } else if (msg.type === 'set-intercept') {
      await chrome.storage.local.set({ intercept: !!msg.value });
      reply({ ok: true });
    } else if (msg.type === 'media') {
      reply({ items: mediaFor(msg.tabId) });
    } else if (msg.type === 'send') {
      const item = { ...msg.item, referer: msg.item.referer || sender.tab?.url };
      // A video playing from a blob: stream: use the biggest real file the page loaded.
      if (!/^https?:/i.test(item.url || '')) {
        const best = mediaFor(sender.tab?.id)[0];
        if (!best) return reply({ ok: false, reason: 'stream' });
        Object.assign(item, best);
      }
      reply({ ok: await sendToApp(item) });
    }
  })();
  return true;
});
