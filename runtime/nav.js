/*
 * Lyn runtime module: nav. Navigation between pages: loaded by pages with navigation 'spa', and by hot
 * reloading, which fetches and swaps pages the same way (see Lyn\Runtime\BrowserRuntime).
 *
 * Pages are rendered on the server. With <meta name="lyn-navigation" content="spa">, clicking a link
 * to another page of the app fetches that page in the background and swaps in only what is inside the
 * deepest layout both pages share (each layout's children are in <lyn-slot data-pe-slot="Layout">),
 * so that layout and its islands keep their state, then updates the URL, title, scroll and focus. Anything
 * that can't be done in place (another site, a non-Lyn response, a new deploy) is a normal page load.
 */
__lyn.extend('nav', ({ global, lyn, hydrateAll, rpcUrl, pageUrl, whenReady, inHtml }) => {
  const nav = {
    controller: null,
    seq: 0,
    prefetched: new Map(),
    current: null,
    active: new Set(),
    announcer: null,
    loaded: new Set() // the script files navigations loaded (see loadScripts)
  };
  const PREFETCH_MS = 10000;

  function metaContent(doc, name) {
    const el = doc.querySelector('meta[name="' + name + '"]');
    return el ? el.getAttribute('content') : null;
  }

  function spaEnabled() {
    return metaContent(document, 'lyn-navigation') === 'spa';
  }

  function pageKey(url) {
    return url.pathname + url.search;
  }

  /** The URL a click on this link should navigate to in place, or null to let the browser handle it. */
  function linkTarget(a, event) {
    if (!a || (event && (event.defaultPrevented || event.button > 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey))) return null;
    if (a.hasAttribute('download') || a.hasAttribute('data-reload')) return null;
    const target = a.getAttribute('target');
    if (target && target !== '_self') return null;
    if ((a.getAttribute('rel') || '').split(/\s+/).indexOf('external') >= 0) return null;
    const href = a.getAttribute('href');
    if (!href || href.charAt(0) === '#' || /^(mailto|tel|sms|javascript|data|blob):/i.test(href)) return null;
    let url;
    try {
      url = new URL(href, global.location.href);
    } catch (_) {
      return null;
    }
    if (url.origin !== global.location.origin) return null;
    if (url.pathname === rpcUrl()) return null;
    // Same page, different #fragment: the browser scrolls
    if (pageKey(url) === pageKey(new URL(global.location.href)) && url.hash) return null;
    return url;
  }

  /**
   * Whether the browser would show this response as a page of the site. A download (Content-Disposition:
   * attachment) or a sandboxed document (Content-Security-Policy: sandbox) is how a site serves HTML it doesn't
   * trust, such as a file someone uploaded: swapped in here, its scripts would run as the site's own.
   */
  function isPage(type, disposition, csp) {
    return type.indexOf('text/html') >= 0 && !/^\s*attachment/i.test(disposition) && !/(^|[;,])\s*sandbox\b/i.test(csp);
  }

  /** The nonces a Content-Security-Policy header allows, or null when it has none (and nonces don't matter). */
  function cspNonces(csp) {
    const found = csp.match(/'nonce-[^']+'/g);
    return found ? found.map((n) => n.slice(7, -1)) : null;
  }

  async function fetchPage(href, signal) {
    const res = await fetch(href, {
      method: 'GET',
      credentials: 'same-origin',
      headers: { 'Accept': 'text/html', 'X-Lyn-Navigate': '1' },
      signal
    });
    const type = res.headers.get('content-type') || '';
    const csp = res.headers.get('content-security-policy') || '';
    return {
      url: res.url, // the final URL, after redirects
      status: res.status,
      timing: res.headers.get('server-timing') || '',
      nonces: cspNonces(csp),
      html: isPage(type, res.headers.get('content-disposition') || '', csp) ? await res.text() : null
    };
  }

  function prefetch(url) {
    const key = url.href;
    const hit = nav.prefetched.get(key);
    if (hit && Date.now() - hit.at < PREFETCH_MS) return;
    const promise = fetchPage(key).catch(() => null);
    nav.prefetched.set(key, { at: Date.now(), promise });
  }

  function takePrefetched(href) {
    const hit = nav.prefetched.get(href);
    nav.prefetched.delete(href);
    return hit && Date.now() - hit.at < PREFETCH_MS ? hit.promise : null;
  }

  function fullLoad(href) {
    global.location.assign(href);
  }

  function emit(name, detail, cancelable) {
    const ev = new CustomEvent(name, { detail, cancelable: !!cancelable });
    document.dispatchEvent(ev);
    return !ev.defaultPrevented;
  }

  function slotOf(doc, layout) {
    const slots = doc.querySelectorAll('lyn-slot');
    for (let i = 0; i < slots.length; i++) {
      // (one inside html={...} content came with that HTML, not from Lyn)
      if ((slots[i].getAttribute('data-pe-slot') || '') === layout && !inHtml(slots[i])) return slots[i];
    }
    return null;
  }

  function layoutsOf(doc) {
    return (metaContent(doc, 'lyn-layouts') || '').split(',').filter(Boolean);
  }

  function scriptNonce() {
    const runtime = document.querySelector('script[data-lyn-runtime]');
    return runtime ? (runtime.nonce || runtime.getAttribute('nonce') || '') : '';
  }

  /**
   * Whether the fetched page's own policy would run this script: with nonces in its Content-Security-Policy, only a
   * script that has one. Scripts run here get this page's nonce, so one injected into the new page would pass.
   */
  function allowedBy(nonces, script) {
    return !nonces || nonces.indexOf(script.nonce || script.getAttribute('nonce') || '') >= 0;
  }

  /** The component a script's code is for, when it holds the code of just one (lyn.guard("Name", ...)); else null. */
  function scriptComponent(code) {
    const re = /__lyn\.guard\(\s*("(?:[^"\\\n]|\\.)*")/g;
    const first = re.exec(code);
    if (!first || re.exec(code)) return null;
    try {
      return JSON.parse(first[1]);
    } catch (_) {
      return null;
    }
  }

  /**
   * Runs a script from a fetched page (component registrations) with this page's CSP nonce. Like the page's own
   * scripts on a first load, each runs on its own: one that throws is reported (where: 'navigating', 'hot reload')
   * and the scripts after it still run, so one broken island never takes down the others.
   */
  function runScript(code, where) {
    const failed = (err) => {
      if (typeof lyn.report === 'function') lyn.report(err, scriptComponent(code), where || 'navigating');
      else if (typeof console !== 'undefined') console.error('[Lyn] ' + (where || 'navigating') + ' failed:', err);
    };
    if (typeof lyn.evalScript === 'function') {
      try {
        lyn.evalScript(code);
      } catch (err) {
        failed(err);
      }
      return;
    }
    const el = document.createElement('script');
    const nonce = scriptNonce();
    if (nonce) el.setAttribute('nonce', nonce);
    el.textContent = code;
    // A browser doesn't throw an added script's error to the code that added it: it fires "error" on the window
    // while the script runs. Taken there, it is reported like the others, once (not also as uncaught).
    const onError = (event) => {
      if (event && typeof event.preventDefault === 'function') event.preventDefault();
      failed(event && event.error !== undefined && event.error !== null ? event.error : new Error((event && event.message) || 'the script failed'));
    };
    const listen = typeof global.addEventListener === 'function' && typeof global.removeEventListener === 'function';
    if (listen) global.addEventListener('error', onError);
    try {
      document.body.appendChild(el);
    } catch (err) {
      failed(err);
    } finally {
      if (listen) global.removeEventListener('error', onError);
      if (el.parentNode) el.parentNode.removeChild(el);
    }
  }

  /** Adds the new page's <head> elements this document doesn't have yet (stylesheets, meta tags). */
  function mergeHead(next, nonces) {
    const head = document.head;
    const have = new Set(Array.from(head.children).map((el) => el.outerHTML));
    for (const el of Array.from(next.head.children)) {
      const tag = el.tagName.toLowerCase();
      const name = el.getAttribute('name') || '';
      if (tag === 'title' || (name.indexOf('lyn-') === 0 && name !== 'lyn-permissions') || have.has(el.outerHTML)) continue;
      // <meta name="description">, <meta name="csrf-token">: one per name, so the new page's value wins
      if (tag === 'meta' && name) {
        const current = head.querySelector('meta[name="' + name + '"]');
        if (current) {
          current.setAttribute('content', el.getAttribute('content') || '');
          continue;
        }
      }
      if (tag === 'script') {
        const allowed = allowedBy(nonces, el);
        if (!allowed && !el.getAttribute('src')) continue;
        const s = document.createElement('script');
        for (const attr of Array.from(el.attributes)) s.setAttribute(attr.name, attr.value);
        const nonce = scriptNonce();
        // (a script with a src may be allowed by its host instead: this page's policy decides, without the nonce)
        if (nonce && allowed) s.setAttribute('nonce', nonce);
        s.textContent = el.textContent;
        head.appendChild(s);
      } else {
        head.appendChild(el.cloneNode(true));
      }
    }
  }

  /**
   * Loads the scripts with a src that the new page has in its <body> and this one doesn't: the runtime modules
   * (blocks.js, server.js, ...) of a server that serves them as files of their own. A page loaded directly runs
   * them before its components, so the components of the new page wait for them too. A script that fails to load
   * is the islands' to report (the module they need is not on the page).
   */
  async function loadScripts(next, newSlot, nonces) {
    const have = nav.loaded;
    for (const el of Array.from(document.querySelectorAll('script[src]'))) have.add(new URL(el.getAttribute('src'), global.location.href).href);
    for (const el of Array.from(next.querySelectorAll('script[src]'))) {
      if (newSlot.contains(el) || (next.head && next.head.contains(el))) continue; // (the head's are mergeHead's)
      const type = (el.getAttribute('type') || '').trim().toLowerCase();
      if (type !== '' && type !== 'module' && !/^(text|application)\/(javascript|ecmascript)$/.test(type)) continue;
      const src = new URL(el.getAttribute('src'), global.location.href).href;
      if (have.has(src)) continue;
      have.add(src);
      if (typeof lyn.loadScript === 'function') {
        await lyn.loadScript(src);
        continue;
      }
      await new Promise((resolve) => {
        const s = document.createElement('script');
        for (const attr of Array.from(el.attributes)) s.setAttribute(attr.name, attr.value);
        const nonce = scriptNonce();
        // (as in mergeHead: this page's policy decides about the host; only a script the new page allowed gets the nonce)
        if (nonce && allowedBy(nonces, el)) s.setAttribute('nonce', nonce);
        s.async = false;
        s.onload = s.onerror = () => resolve();
        document.body.appendChild(s);
      });
    }
  }

  /**
   * The new page's island state (<script type="application/json" data-pe-state>) that is outside its slot, where a
   * server may write it (at the end of the <body>): it replaces this page's state of the same island id, so an
   * island of the new page never starts from the state of an island of the page before it.
   */
  function swapState(next, newSlot, oldSlot) {
    const sel = 'script[type="application/json"][data-pe-state]';
    // Only the state of the islands that come in with the slot: those outside it stay as they are
    const ids = new Set(Array.from(newSlot.querySelectorAll('[data-pe-id]')).map((el) => el.getAttribute('data-pe-id')));
    if (ids.size === 0) return;
    for (const el of Array.from(document.querySelectorAll(sel))) {
      if (ids.has(el.getAttribute('data-pe-state')) && !oldSlot.contains(el) && el.parentNode) el.parentNode.removeChild(el);
    }
    for (const el of Array.from(next.querySelectorAll(sel))) {
      if (!ids.has(el.getAttribute('data-pe-state')) || newSlot.contains(el) || inHtml(el)) continue;
      const s = document.createElement('script');
      s.setAttribute('type', 'application/json');
      s.setAttribute('data-pe-state', el.getAttribute('data-pe-state'));
      s.textContent = el.textContent;
      document.body.appendChild(s);
    }
  }

  function setMeta(name, value) {
    const el = document.querySelector('meta[name="' + name + '"]');
    if (el) el.setAttribute('content', value);
  }

  /** Swaps the new page in below the deepest shared layout. Returns (a promise of) its slot, or null if it can't. */
  async function swapPage(next, nonces) {
    const before = layoutsOf(document);
    const after = layoutsOf(next);
    let shared = 0;
    while (shared < before.length && shared < after.length && before[shared] === after[shared]) shared++;
    const layout = shared === 0 ? '' : before[shared - 1];
    const oldSlot = slotOf(document, layout);
    const newSlot = slotOf(next, layout);
    if (!oldSlot || !newSlot) return null;

    document.title = next.title;
    setMeta('lyn-layouts', after.join(','));
    mergeHead(next, nonces);
    swapState(next, newSlot, oldSlot);

    // onMount cleanups (intervals, listeners) of what leaves the page
    for (const node of Array.from(oldSlot.childNodes)) lyn.unmount(node);
    while (oldSlot.childNodes.length) oldSlot.removeChild(oldSlot.childNodes[0]);
    for (const node of Array.from(newSlot.childNodes)) oldSlot.appendChild(node);

    await loadScripts(next, newSlot, nonces);
    // One script, or while debugging, the runtime's part and then each component's
    for (const script of Array.from(next.querySelectorAll('script[data-lyn-components]'))) {
      if (allowedBy(nonces, script)) runScript(script.textContent, 'navigating');
    }
    hydrateAll();
    return oldSlot;
  }

  function markActiveLinks() {
    const here = new URL(global.location.href);
    for (const a of nav.active) {
      if (a.getAttribute('aria-current') === 'page') a.removeAttribute('aria-current');
    }
    nav.active.clear();
    const links = document.querySelectorAll('a[href]');
    for (let i = 0; i < links.length; i++) {
      const a = links[i];
      if (a.hasAttribute('aria-current')) continue;
      let url;
      try {
        url = new URL(a.getAttribute('href'), here.href);
      } catch (_) {
        continue;
      }
      // The same page: path and query (/products?sort=price is not /products)
      if (url.origin === here.origin && pageKey(url) === pageKey(here)) {
        a.setAttribute('aria-current', 'page');
        nav.active.add(a);
      }
    }
  }

  /** Tells screen readers the page changed, and moves focus to its heading. */
  function announce(slot) {
    if (!nav.announcer) {
      const el = document.createElement('div');
      el.setAttribute('aria-live', 'assertive');
      el.setAttribute('aria-atomic', 'true');
      el.setAttribute('data-lyn-announcer', '');
      Object.assign(el.style, { position: 'absolute', width: '1px', height: '1px', overflow: 'hidden', clip: 'rect(0 0 0 0)', whiteSpace: 'nowrap' });
      document.body.appendChild(el);
      nav.announcer = el;
    }
    nav.announcer.textContent = document.title;
    const heading = slot.querySelector('h1');
    if (heading) {
      if (!heading.hasAttribute('tabindex')) heading.setAttribute('tabindex', '-1');
      heading.focus({ preventScroll: true });
    }
  }

  function saveScroll() {
    const state = Object.assign({}, global.history.state || {}, { lyn: true, scrollX: global.scrollX || 0, scrollY: global.scrollY || 0 });
    global.history.replaceState(state, '');
  }

  /**
   * Shows another page of the app. Options: replace (replace the history entry instead of adding one), reload
   * (a full page load, so layouts render again: after signing in or out), shallow (update the URL and optional
   * title in place via the History API without fetching or swapping the page). Falls back to a normal page load
   * whenever the page can't be swapped in.
   */
  async function navigate(href, options) {
    const opts = options || {};
    const url = pageUrl(href, opts.sameOrigin);
    if (!url) return;
    if (opts.shallow && !opts.reload && url.origin === global.location.origin) {
      if (!emit('lyn:navigate', { url: url.href, shallow: true }, true)) return;
      ++nav.seq;
      if (nav.controller) nav.controller.abort();
      document.documentElement.removeAttribute('data-lyn-loading');
      const sameUrl = url.href === global.location.href;
      if (!opts.replace && !sameUrl) saveScroll();
      const state = Object.assign({}, global.history.state || {}, {
        lyn: true,
        shallow: true,
        scrollX: global.scrollX || 0,
        scrollY: global.scrollY || 0,
      });
      if (opts.replace || sameUrl) global.history.replaceState(state, '', url.href);
      else global.history.pushState(state, '', url.href);
      if (opts.title != null) document.title = String(opts.title);
      nav.current = pageKey(url);
      markActiveLinks();
      emit('lyn:navigated', { url: url.href, status: 200, shallow: true }, false);
      return;
    }
    if (opts.reload || !spaEnabled() || url.origin !== global.location.origin) {
      if (opts.replace) global.location.replace(url.href); else fullLoad(url.href);
      return;
    }
    if (!opts.pop && !emit('lyn:navigate', { url: url.href }, true)) return;

    const seq = ++nav.seq;
    if (nav.controller) nav.controller.abort();
    nav.controller = new AbortController();
    const root = document.documentElement;
    root.setAttribute('data-lyn-loading', '');

    let page = null;
    try {
      const pending = !opts.pop ? takePrefetched(url.href) : null;
      page = pending ? await pending : await fetchPage(url.href, nav.controller.signal);
    } catch (err) {
      if (err && err.name === 'AbortError') return;
      page = null;
    } finally {
      if (seq === nav.seq) root.removeAttribute('data-lyn-loading');
    }
    if (seq !== nav.seq) return; // a newer navigation started

    // Where the request ended up, after redirects: another site's page is never swapped into this one
    const finalUrl = page ? new URL(page.url, global.location.href) : null;
    if (!page || page.html === null || finalUrl.origin !== global.location.origin) {
      fullLoad(page ? page.url : url.href);
      return;
    }
    const next = lyn.parseHtml(page.html);
    if (!next || metaContent(next, 'lyn-navigation') === null || metaContent(next, 'lyn-version') !== metaContent(document, 'lyn-version')) {
      fullLoad(page.url);
      return;
    }

    if (!finalUrl.hash && url.hash) finalUrl.hash = url.hash;
    if (!opts.pop) {
      saveScroll();
      const state = { lyn: true, scrollX: 0, scrollY: 0 };
      if (opts.replace) global.history.replaceState(state, '', finalUrl.href);
      else global.history.pushState(state, '', finalUrl.href);
    }
    const slot = await swapPage(next, page.nonces);
    if (seq !== nav.seq) return; // a newer navigation started while the page's scripts loaded
    if (!slot) {
      fullLoad(finalUrl.href);
      return;
    }
    nav.current = pageKey(finalUrl);

    if (opts.pop && opts.state) {
      global.scrollTo(opts.state.scrollX || 0, opts.state.scrollY || 0);
    } else if (finalUrl.hash) {
      const target = elementForFragment(finalUrl.hash.slice(1));
      if (target) target.scrollIntoView(); else global.scrollTo(0, 0);
    } else {
      global.scrollTo(0, 0);
    }
    markActiveLinks();
    if (!opts.pop) announce(slot);
    emit('lyn:navigated', { url: finalUrl.href, status: page.status }, false);
  }

  /** The element a #fragment names, found as a browser finds it: by the fragment as written, then decoded. */
  function elementForFragment(fragment) {
    const el = document.getElementById(fragment);
    if (el) return el;
    try {
      return document.getElementById(decodeURIComponent(fragment));
    } catch (_) {
      return null; // a % that starts no escape (#100%): the fragment as written was all there was to look for
    }
  }

  // Links whose path names signing out: hovering one must not end the session. Any other link that changes
  // something when followed needs data-no-prefetch (better: make it a button that posts).
  const SIGN_OUT = /\/(log-?out|log-?off|sign-?out|sign-?off)(\/|$)/i;

  function startNavigation() {
    markActiveLinks();
    if (!spaEnabled()) return;
    nav.current = pageKey(new URL(global.location.href));
    if ('scrollRestoration' in global.history) global.history.scrollRestoration = 'manual';
    global.history.replaceState(Object.assign({}, global.history.state || {}, { lyn: true }), '');

    document.addEventListener('click', (event) => {
      const a = event.target.closest ? event.target.closest('a[href]') : null; // not on the document itself
      const url = linkTarget(a, event);
      if (!url) return;
      event.preventDefault();
      navigate(url.href);
    });

    let hoverTimer = null;
    const onHover = (event, delay) => {
      const a = event.target.closest ? event.target.closest('a[href]') : null; // not on the document itself
      const url = linkTarget(a, null);
      if (!url || a.hasAttribute('data-no-prefetch') || SIGN_OUT.test(url.pathname)) return;
      clearTimeout(hoverTimer);
      hoverTimer = setTimeout(() => prefetch(url), delay);
    };
    document.addEventListener('mouseover', (e) => onHover(e, 65));
    document.addEventListener('touchstart', (e) => onHover(e, 0), { passive: true });
    document.addEventListener('mouseout', () => clearTimeout(hoverTimer));

    global.addEventListener('popstate', (event) => {
      const url = new URL(global.location.href);
      if (pageKey(url) === nav.current) return; // only the #fragment changed
      if (!emit('lyn:popstate', {
        url: url.href,
        pathname: url.pathname,
        search: url.search,
        query: Object.fromEntries(url.searchParams),
        state: event.state,
        shallow: !!(event.state && event.state.shallow),
      }, true)) {
        nav.current = pageKey(url);
        markActiveLinks();
        emit('lyn:navigated', { url: url.href, status: 200, shallow: true }, false);
        return;
      }
      navigate(url.href, { pop: true, state: event.state });
    });
  }

  lyn.navigate = navigate;
  whenReady(startNavigation);
  return { nav, emit, fetchPage, mergeHead, setMeta, runScript, markActiveLinks };
});
