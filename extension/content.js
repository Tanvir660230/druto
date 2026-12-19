// Shows a small "Download" button over videos and audio players on the page.
(() => {
  const BLOCKED = /(^|\.)(netflix\.com|primevideo\.com|hotstar\.com|disneyplus\.com|spotify\.com|chorki\.com|hoichoi\.tv|bongobd\.com|binge\.buzz|toffeelive\.com)$/i;
  if (BLOCKED.test(location.hostname)) return;
  // Sites the app reads by the page link: the button sends the page, not the player's stream.
  const PAGE_SITES = /(^|\.)(youtube\.com|facebook\.com|instagram\.com|tiktok\.com|x\.com|twitter\.com|vimeo\.com|dailymotion\.com)$/i;

  // Magnet links go to Druto too, when it is running.
  document.addEventListener('click', async (e) => {
    const a = e.target.closest?.('a[href^="magnet:"]');
    if (!a || e.defaultPrevented || e.button !== 0) return;
    e.preventDefault();
    const r = await chrome.runtime.sendMessage({ type: 'send', item: { url: a.href, referer: location.href } }).catch(() => null);
    if (!r?.ok) location.href = a.href; // Druto is not running: let Windows handle it
  }, true);

  let btn = null;
  let target = null;
  let hideTimer = null;

  function makeButton() {
    btn = document.createElement('button');
    btn.className = 'druto-grab';
    btn.type = 'button';
    btn.innerHTML = '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M12 4v12M6 11l6 6 6-6M5 20h14"/></svg><span>Download</span>';
    btn.addEventListener('mouseenter', () => clearTimeout(hideTimer));
    btn.addEventListener('mouseleave', scheduleHide);
    btn.addEventListener('click', async (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (!target) return;
      const src = target.currentSrc || target.src || target.querySelector('source')?.src || '';
      const label = btn.querySelector('span');
      label.textContent = 'Sending…';
      const item = PAGE_SITES.test(location.hostname)
        ? { url: location.href, kind: 'media', referer: location.href }
        : { url: src, referer: location.href };
      const r = await chrome.runtime.sendMessage({ type: 'send', item }).catch(() => null);
      label.textContent = r?.ok ? 'Sent to Druto' : 'Open the Druto app';
      setTimeout(() => { if (btn) label.textContent = 'Download'; }, 2500);
    });
    document.documentElement.appendChild(btn);
  }

  function place(el) {
    const r = el.getBoundingClientRect();
    if (r.width < 200 || r.height < 60) return;
    if (!btn) makeButton();
    target = el;
    btn.style.top = `${Math.max(4, r.top + 10)}px`;
    btn.style.left = `${Math.max(4, r.right - btn.offsetWidth - 10)}px`;
    btn.classList.add('show');
    clearTimeout(hideTimer);
  }
  function scheduleHide() {
    clearTimeout(hideTimer);
    hideTimer = setTimeout(() => btn?.classList.remove('show'), 1500);
  }

  document.addEventListener('mouseover', (e) => {
    const el = e.target.closest?.('video, audio');
    if (el) place(el);
  }, true);
  document.addEventListener('mouseout', (e) => {
    if (e.target.closest?.('video, audio')) scheduleHide();
  }, true);
  window.addEventListener('scroll', () => btn?.classList.remove('show'), { passive: true });
})();
