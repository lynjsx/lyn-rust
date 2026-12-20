/*
 * Lyn runtime module: hmr. Hot reloading (development): `lyn serve` and Laravel in local mode load it. The
 * server keeps a fingerprint of the sources; when .lyn files change the page is fetched again and its body
 * swapped in place: islands keep their state (matched by component and position), context values and the
 * scroll position stay. When only stylesheets change, just those reload. Needs the nav module, loaded before it.
 *
 * Push first: the lyn-hmr binary (in front of the dev server) streams each new fingerprint the moment a
 * file is saved (Server-Sent Events). A server without it answers the stream with one "poll" event (an older
 * one, with plain JSON, which ends the stream at once); the browser then polls that URL twice a second instead.
 *
 * While the server is stopped the page asks less and less often (after 1, 2, 4, 8, then every 10 seconds), not
 * at all in a hidden tab, and at once when the tab is shown or focused again.
 */
__lyn.extend('hmr', ({ global, php, lyn, hydrateAll, whenReady, modules }) => {
  const { nav, emit, fetchPage, mergeHead, setMeta, runScript, markActiveLinks } = modules.nav;

  const hmr = { url: null, last: null, busy: false, pending: null, overlay: null, timer: null, source: null, mode: null, again: null, tries: 0 };

  function hot(url) {
    if (!url || hmr.url || typeof fetch !== 'function') return;
    hmr.url = url;
    document.addEventListener('visibilitychange', hmrNow);
    global.addEventListener('focus', hmrNow);
    if (typeof global.EventSource === 'function' && !lyn.hmrPoll) hmrStream();
    else hmrPoll();
  }

  function hmrStream() {
    hmr.mode = 'push';
    const source = new global.EventSource(hmr.url);
    hmr.source = source;
    source.onmessage = (event) => {
      hmr.tries = 0;
      let fp;
      try {
        fp = JSON.parse(event.data);
      } catch (_) {
        return;
      }
      hmrReceive(fp);
    };
    const poll = () => {
      hmr.source = null;
      hmr.last = null;
      hmrPoll();
    };
    // A server without lyn-hmr in front of it says so with a "poll" event (an older one, with JSON: see onerror)
    if (typeof source.addEventListener === 'function') {
      source.addEventListener('poll', () => {
        if (hmr.source !== source) return;
        source.close();
        poll();
      });
    }
    source.onerror = () => {
      if (hmr.source !== source) return;
      hmr.source = null;
      // CONNECTING: the dev server restarts or was stopped. The browser itself would try again every second for
      // as long as the tab is open, so reconnect from here instead.
      if (source.readyState !== 2) {
        source.close();
        hmrRetry(hmrStream);
        return;
      }
      // CLOSED: the URL isn't a stream (no lyn-hmr in front of this server), so poll it.
      poll();
    };
  }

  function hmrLater(fn, ms) {
    clearTimeout(hmr.timer);
    hmr.timer = setTimeout(fn, ms);
    if (hmr.timer && typeof hmr.timer.unref === 'function') hmr.timer.unref(); // tests: don't keep Node alive
  }

  /** The server didn't answer: run again() later, each time after a longer wait. */
  function hmrRetry(again) {
    hmr.again = again;
    hmrLater(hmrNow, Math.min(1000 * 2 ** hmr.tries++, 10000));
  }

  /** Runs the waiting retry now, unless nobody sees the page: then when it is shown again. */
  function hmrNow() {
    const again = hmr.again;
    if (!again || document.hidden) return;
    hmr.again = null;
    clearTimeout(hmr.timer);
    again();
  }

  /** A pushed fingerprint: applied now, or after the update in progress (only the newest is kept). */
  async function hmrReceive(fp) {
    if (hmr.busy) {
      hmr.pending = fp;
      return;
    }
    let next = fp;
    while (next) {
      hmr.pending = null;
      await hmrApply(next); // a page that can't be fetched leaves things as they are: the next change tries again
      next = hmr.pending;
    }
  }

  function hmrPoll() {
    hmr.mode = 'poll';
    hmrTick();
  }

  function hmrSchedule() {
    hmrLater(hmrTick, lyn.hmrInterval || 500);
  }

  async function hmrTick() {
    if (!(document.hidden || hmr.busy)) {
      try {
        await hmrCheck();
        hmr.tries = 0;
      } catch (_) {
        hmrRetry(hmrTick); // the dev server is restarting, or stopped
        return;
      }
    }
    hmrSchedule();
  }

  /** Asks the server for its fingerprint and applies what changed. Resolves to 'code', 'css' or null. */
  async function hmrCheck() {
    const res = await fetch(hmr.url, { cache: 'no-store', credentials: 'same-origin' });
    if (!res.ok) return null;
    return hmrApply(await res.json());
  }

  async function hmrApply(now) {
    const before = hmr.last;
    hmr.last = now;
    if (!before) return null;
    if (now.code !== before.code) {
      hmr.busy = true;
      try {
        await hotSwap(now.changed, now.timing);
      } finally {
        hmr.busy = false;
      }
      if (now.css !== before.css) reloadStyles();
      return 'code';
    }
    if (now.css !== before.css) {
      reloadStyles();
      return 'css';
    }
    return null;
  }

  function reloadStyles() {
    const stamp = String(Date.now());
    for (const link of Array.from(document.querySelectorAll('link[rel="stylesheet"][href]'))) {
      let url;
      try {
        url = new URL(link.getAttribute('href'), global.location.href);
      } catch (_) {
        continue;
      }
      if (url.origin !== global.location.origin) continue;
      url.searchParams.set('lyn-hmr', stamp);
      link.setAttribute('href', url.pathname + url.search + url.hash);
    }
  }

  /** A copy of an island's state as JSON has it; undefined when it has none (it stayed static) or holds what JSON can't (the window). */
  function plain(value) {
    try {
      return php.parseJson(php.json(value)); // (maps keep their key order)
    } catch (_) {
      return undefined;
    }
  }

  function sameShape(a, b) {
    if (Array.isArray(a) || Array.isArray(b)) return Array.isArray(a) && Array.isArray(b);
    return typeof a === typeof b || a === null || b === null;
  }

  function clock() {
    return global.performance.now();
  }

  /** Milliseconds by name from a Server-Timing header ("lyn-compile;dur=1.2, lyn-render;dur=0.4"). */
  function serverTiming(header) {
    const out = {};
    for (const part of header.split(',')) {
      const m = /^\s*lyn-([a-z]+).*?;\s*dur=([\d.]+)/.exec(part);
      if (m) out[m[1]] = +m[2];
    }
    return out;
  }

  async function hotSwap(changed, pushed) {
    const t0 = clock();
    let page;
    try {
      page = await fetchPage(global.location.href);
    } catch (_) {
      return;
    }
    const t1 = clock();
    const next = page.html !== null ? lyn.parseHtml(page.html) : null;
    const t2 = clock();
    if (page.status >= 500 || !next) {
      showOverlay(next ? errorText(next) : 'HTTP ' + page.status);
      return;
    }
    if (!next.querySelector('meta[name="lyn-hmr"]')) {
      global.location.reload(); // not a page Lyn rendered as a whole (a Blade view): reload it
      return;
    }
    hideOverlay();

    // Each island's current state, by component and position on the page. Island markers inside html={...}
    // content aren't islands (lyn.js doesn't hydrate them), so they don't count on either side.
    const inHtml = (el) => !!el.parentElement && el.parentElement.closest('[data-pe-html]') !== null;
    const saved = Object.create(null);
    for (const el of Array.from(document.querySelectorAll('[data-pe-id]')).filter((el) => !inHtml(el))) {
      const comp = el.getAttribute('data-pe-comp');
      (saved[comp] = saved[comp] || []).push(plain(el.__peState));
    }
    const restored = [];
    const seen = Object.create(null);
    for (const el of Array.from(next.querySelectorAll('[data-pe-id]')).filter((el) => !inHtml(el))) {
      const comp = el.getAttribute('data-pe-comp');
      const index = seen[comp] = (seen[comp] || 0) + 1;
      const old = saved[comp] && saved[comp][index - 1];
      if (!old) continue; // a new island, or one whose state can't be kept
      // Every island has its state script, as Lyn\Runtime\ComponentContext writes it
      const script = next.querySelector('script[type="application/json"][data-pe-state="' + el.getAttribute('data-pe-id') + '"]');
      if (!script) continue;
      const data = php.parseJson(script.textContent);
      let changed = false;
      for (const key of Object.keys(data.state)) {
        if (key in old && sameShape(old[key], data.state[key]) && php.json(old[key]) !== php.json(data.state[key])) {
          data.state[key] = old[key];
          changed = true;
        }
      }
      if (changed) {
        script.textContent = php.json(data).replace(/</g, '\\u003c');
        restored.push(el.getAttribute('data-pe-id'));
      }
    }

    const x = global.scrollX || 0;
    const y = global.scrollY || 0;
    document.title = next.title;
    for (const meta of Array.from(next.querySelectorAll('meta[name]'))) {
      if (meta.getAttribute('name').indexOf('lyn-') === 0) setMeta(meta.getAttribute('name'), meta.getAttribute('content'));
    }
    mergeHead(next);

    const body = document.body;
    for (const node of Array.from(body.childNodes)) {
      if (node === nav.announcer) continue; // (the error overlay is already gone)
      if (node.nodeType === 1 && node.tagName === 'SCRIPT' && node.hasAttribute('data-lyn-runtime')) continue;
      body.removeChild(node);
    }
    const runtimeTag = body.querySelector('script[data-lyn-runtime]');
    const components = [];
    for (const node of Array.from(next.body.childNodes)) {
      if (node.nodeType === 1 && node.tagName === 'SCRIPT') {
        if (node.hasAttribute('data-lyn-components')) components.push(node);
        if ((node.getAttribute('type') || '') !== 'application/json') continue; // only data, never re-run code
      }
      body.insertBefore(node, runtimeTag && runtimeTag.parentNode === body ? runtimeTag : null);
    }
    const t3 = clock();
    // Each on its own: one that throws is reported, and the islands after it still get their code
    for (const script of components) runScript(script.textContent, 'hot reload');
    hydrateAll();
    for (const id of restored) {
      const el = document.querySelector('[data-pe-id="' + id + '"]');
      if (el && typeof el.__peUpdate === 'function') el.__peUpdate();
    }
    markActiveLinks();
    if (typeof global.scrollTo === 'function') global.scrollTo(x, y);
    const t4 = clock();
    // Where the time went, in milliseconds: the binary's part (push only), the server's, then this page's
    const round = (n) => Math.round(n * 10) / 10;
    const server = serverTiming(page.timing);
    const timing = {
      detect: pushed ? round(pushed.lag) : null,
      fetch: round(t1 - t0),
      compile: server.compile !== undefined ? server.compile : null,
      render: server.render !== undefined ? server.render : null,
      parse: round(t2 - t1),
      swap: round(t3 - t2),
      hydrate: round(t4 - t3),
      total: round(t4 - t0 + (pushed ? pushed.lag : 0)),
    };
    emit('lyn:hot', { url: global.location.href, mode: hmr.mode, changed: changed || [], timing });
  }

  function errorText(doc) {
    // `lyn serve` puts the error in a <pre>; frameworks' error pages (Laravel's) put it in the title
    const title = doc.querySelector('title') ? doc.querySelector('title').textContent.trim() : '';
    if (title && title !== 'Lyn error') return title;
    const pre = doc.querySelector('pre');
    const text = pre ? pre.textContent : doc.body.textContent;
    return text.replace(/\n{3,}/g, '\n\n').trim().slice(0, 4000) || 'The server answered with an error';
  }

  function showOverlay(message) {
    if (!hmr.overlay) {
      const el = document.createElement('div');
      el.setAttribute('data-lyn-hmr-overlay', '');
      el.setAttribute('role', 'alert');
      Object.assign(el.style, {
        position: 'fixed', left: '0', right: '0', top: '0', maxHeight: '60vh', overflow: 'auto', zIndex: '2147483647',
        background: '#1c1917', color: '#fecaca', borderBottom: '3px solid #ef4444', padding: '16px 20px',
        font: '13px/1.5 ui-monospace, SFMono-Regular, Menlo, monospace', whiteSpace: 'pre-wrap'
      });
      document.body.appendChild(el);
      hmr.overlay = el;
    }
    hmr.overlay.textContent = message + '\n\nSave the fix: the page updates by itself.';
  }

  function hideOverlay() {
    if (hmr.overlay && hmr.overlay.parentNode) hmr.overlay.parentNode.removeChild(hmr.overlay);
    hmr.overlay = null;
  }

  // Development: hot reloading from the URL given; check() runs one poll now (tests)
  lyn.hot = hot;
  lyn.hmrCheck = hmrCheck;
  // 'push' or 'poll': how this page hears about changes
  lyn.hmrMode = () => hmr.mode;
  whenReady(() => {
    const el = document.querySelector('meta[name="lyn-hmr"]');
    if (el && el.getAttribute('content')) hot(el.getAttribute('content'));
  });
  return {};
});
