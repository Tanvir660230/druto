const $ = (s) => document.querySelector(s);
const msg = (id, sub) => chrome.i18n.getMessage(id, sub) || id;
const YOUTUBE = /(^|\.)(youtube\.com|youtu\.be|youtube-nocookie\.com)$/i;
const ALL_SITES = { origins: ['<all_urls>'] };

document.documentElement.lang = chrome.i18n.getUILanguage();
for (const el of document.querySelectorAll('[data-m]')) el.textContent = msg(el.dataset.m);
for (const o of document.querySelectorAll('#minSize option[value]:not([data-m])')) {
  o.textContent = msg('minUnder', `${Number(o.value) / 1024} MB`);
}

function fmtBytes(n) {
  if (!n) return msg('sizeUnknown');
  const u = ['B', 'KB', 'MB', 'GB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i ? 1 : 0)} ${u[i]}`;
}
function nameOf(url) {
  try { return decodeURIComponent(new URL(url).pathname.split('/').pop()) || url; } catch { return url; }
}
const hostOf = (u) => { try { return new URL(u).hostname.replace(/^www\./, '').toLowerCase(); } catch { return ''; } };
const send = (type, extra) => chrome.runtime.sendMessage({ type, ...extra });

(async () => {
  // Firefox asks for site access separately; without it Druto sees nothing.
  if (!(await chrome.permissions.contains(ALL_SITES).catch(() => true))) {
    $('#grant').hidden = false;
    $('#grantBtn').onclick = async () => {
      if (await chrome.permissions.request(ALL_SITES).catch(() => false)) location.reload();
    };
  }

  const s = await send('status');
  const st = $('#status');
  st.textContent = msg(s.app ? 'statusOn' : 'statusOff');
  st.className = `status ${s.app ? 'on' : 'off'}`;
  $('#offline').hidden = !!s.app;
  $('#getApp').onclick = (e) => { e.preventDefault(); chrome.tabs.create({ url: DRUTO.appUrl }); window.close(); };

  const opt = s.options;
  $('#intercept').checked = opt.intercept;
  $('#intercept').addEventListener('change', (e) => send('set-options', { value: { intercept: e.target.checked } }));
  const min = $('#minSize');
  min.value = String(opt.minSizeKb);
  if (min.value !== String(opt.minSizeKb)) min.value = '1024';
  min.addEventListener('change', () => send('set-options', { value: { minSizeKb: Number(min.value) } }));

  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  const web = /^https?:/i.test(tab?.url || '');
  const host = hostOf(tab?.url || '');
  if (web && host) {
    $('#siteRow').hidden = false;
    $('#siteName').textContent = host;
    const sites = new Set(opt.skipSites || []);
    $('#siteSkip').checked = sites.has(host);
    $('#siteSkip').addEventListener('change', (e) => {
      if (e.target.checked) sites.add(host); else sites.delete(host);
      send('set-options', { value: { skipSites: [...sites] } });
    });
  }

  const pb = $('#pageVideo');
  const ytBlocked = !s.build.youtube && YOUTUBE.test(host);
  pb.hidden = !web || ytBlocked;
  $('#noYoutube').hidden = !ytBlocked;
  pb.addEventListener('click', async () => {
    pb.disabled = true;
    const r = await send('send', { item: { url: tab.url, kind: 'media', referer: tab.url } });
    pb.textContent = msg(r?.ok ? 'pageSent' : 'pageOpenFirst');
  });

  const { items } = await send('media', { tabId: tab?.id });
  $('#mediaEmpty').hidden = items.length > 0;
  const ul = $('#media');
  for (const it of items) {
    const li = document.createElement('li');
    li.innerHTML = '<span class="info"><span class="name"></span><small></small></span><button type="button"></button>';
    li.querySelector('.name').textContent = nameOf(it.url);
    li.querySelector('.name').title = it.url;
    li.querySelector('small').textContent = `${it.mime || 'media'} · ${fmtBytes(it.size)}`;
    const b = li.querySelector('button');
    b.textContent = msg('send');
    b.addEventListener('click', async () => {
      b.disabled = true;
      b.textContent = msg('btnSending');
      const r = await send('send', { item: { ...it, referer: tab?.url } });
      b.textContent = msg(r?.ok ? 'sent' : 'failed');
    });
    ul.appendChild(li);
  }
})();
