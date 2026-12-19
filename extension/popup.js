const $ = (s) => document.querySelector(s);

function fmtBytes(n) {
  if (!n) return 'size unknown';
  const u = ['B', 'KB', 'MB', 'GB'];
  let i = 0;
  while (n >= 1024 && i < u.length - 1) { n /= 1024; i++; }
  return `${n.toFixed(i ? 1 : 0)} ${u[i]}`;
}
function nameOf(url) {
  try { return decodeURIComponent(new URL(url).pathname.split('/').pop()) || url; } catch { return url; }
}

(async () => {
  const s = await chrome.runtime.sendMessage({ type: 'status' });
  const st = $('#status');
  if (s.app) { st.textContent = 'Connected'; st.className = 'status on'; }
  else { st.textContent = 'App not running'; st.className = 'status off'; }
  $('#intercept').checked = s.intercept;
  $('#intercept').addEventListener('change', (e) => chrome.runtime.sendMessage({ type: 'set-intercept', value: e.target.checked }));

  const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
  const pb = $('#pageVideo');
  pb.hidden = !/^https?:/i.test(tab?.url || '');
  pb.addEventListener('click', async () => {
    pb.disabled = true;
    const r = await chrome.runtime.sendMessage({ type: 'send', item: { url: tab.url, kind: 'media', referer: tab.url } });
    pb.textContent = r?.ok ? 'Sent to Druto: pick the quality there' : 'Open the Druto app first';
  });
  const { items } = await chrome.runtime.sendMessage({ type: 'media', tabId: tab?.id });
  $('#mediaEmpty').hidden = items.length > 0;
  const ul = $('#media');
  for (const it of items) {
    const li = document.createElement('li');
    li.innerHTML = `<span class="info"><span class="name"></span><small></small></span><button type="button">Download</button>`;
    li.querySelector('.name').textContent = nameOf(it.url);
    li.querySelector('.name').title = it.url;
    li.querySelector('small').textContent = `${it.mime || 'media'} · ${fmtBytes(it.size)}`;
    const b = li.querySelector('button');
    b.addEventListener('click', async () => {
      b.disabled = true;
      b.textContent = 'Sending…';
      const r = await chrome.runtime.sendMessage({ type: 'send', item: { ...it, referer: tab?.url } });
      b.textContent = r?.ok ? 'Sent' : 'Failed';
    });
    ul.appendChild(li);
  }
})();
