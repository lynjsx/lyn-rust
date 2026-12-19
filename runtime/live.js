/*
 * Lyn runtime module: live. $items = live('orders', list_orders()) subscribes to `/_lyn/live` and updates the
 * reactive state whenever an event arrives on its channel.
 *
 * Scalability features built in:
 *  - Single multiplexed cursor poll per page with ETag / 304 Not Modified
 *  - Adaptive backoff (1.5s -> 3s -> 5s -> 10s when idle) + ±15% jitter to prevent thundering herds
 *  - Cross-tab BroadcastChannel sharing so sibling tabs reuse events without redundant polls
 *  - Automatic upgrade to EventSource (SSE) when an external Push Hub (`Live::useHub`) is configured
 *  - Bundled only on pages that use live() (0 bytes on static/non-live pages)
 */
__lyn.extend('live', ({ lyn, php, report }) => {
  const subs = []; // { state, varName, channel, cursor, rpc, args, el, inflight, again }
  const STEPS = [1500, 3000, 5000, 10000];
  let stepIdx = 0;
  let customIntervalMs = 0;
  let etag = '';
  let timer = null;
  let polling = false;
  let visBound = false;
  let eventSource = null;
  let pushed = null; // what eventSource was opened with, and how far it came: { channels, cursor }
  let bc = null;

  // Everything that this page shows has seen the events up to here
  function position() {
    return subs.length ? Math.min(...subs.map((s) => s.cursor)) : 0;
  }

  // The events after `since` on these channels are in, up to `to`. A subscription that isn't among them, or that still
  // has to hear something from before, stays where it is: otherwise it would never get what happened in between.
  function advance(channels, since, to, tag) {
    let all = true;
    for (const sub of subs) {
      if (!channels.includes(sub.channel) || sub.cursor < since) all = false;
      else if (to > sub.cursor) sub.cursor = to;
    }
    // (without a new tag, the old one goes on as long as nothing moved)
    if (!all || tag || to > since) etag = all && tag ? tag : '';
  }

  function unheard(sub) {
    return !pushed.channels.includes(sub.channel) || sub.cursor < pushed.cursor;
  }

  function initBroadcast() {
    if (bc !== null || typeof BroadcastChannel !== 'function') return;
    try {
      bc = new BroadcastChannel('lyn:live');
      bc.onmessage = (ev) => {
        const msg = ev && ev.data;
        if (!msg || !Array.isArray(msg.events)) return;
        // Another tab may follow other channels, or have started later than this one
        if (Array.isArray(msg.channels) && typeof msg.since === 'number' && typeof msg.cursor === 'number') {
          advance(msg.channels, msg.since, msg.cursor, msg.etag);
        }
        stepIdx = 0;
        dispatchBatch(msg.events);
        if (!eventSource) scheduleNext();
      };
    } catch (_) {
      bc = null;
    }
  }

  async function callRpc(fn, args) {
    if (typeof lyn.callServer === 'function') {
      return lyn.callServer(fn, args || []);
    }
    const res = await fetch('/_lyn/rpc', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Lyn-Rpc': '1' },
      body: php.json({ fn, args: args || [] }),
    });
    const data = php.parseJson(await res.text());
    if (!res.ok || (data && data.error)) {
      throw new Error((data && data.error) || ('RPC failed (' + res.status + ')'));
    }
    return data && 'result' in data ? data.result : data;
  }

  function pruneDisconnected() {
    for (let i = subs.length - 1; i >= 0; i--) {
      if (subs[i].el && subs[i].el.isConnected === false) {
        subs.splice(i, 1);
      }
    }
    if (subs.length === 0) {
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      if (eventSource) {
        eventSource.close();
        eventSource = null;
      }
    }
  }

  async function applyChannel(channel, latestEvent) {
    const matching = subs.filter((s) => s.channel === channel && (!s.el || s.el.isConnected !== false));
    for (const sub of matching) {
      if (sub.rpc) {
        // (the answer that is on its way may be from before this event)
        if (sub.inflight) { sub.again = true; continue; }
        sub.inflight = true;
        // Small random jitter (0-150ms) spreads concurrent RPC refreshes across clients
        const jitter = Math.floor(Math.random() * 150);
        setTimeout(async () => {
          try {
            const fresh = await callRpc(sub.rpc, sub.args);
            sub.state[sub.varName] = fresh;
          } catch (err) {
            report(err, null, 'live refresh ' + sub.rpc);
          } finally {
            sub.inflight = false;
            if (sub.again) {
              sub.again = false;
              applyChannel(channel, latestEvent);
            }
          }
        }, jitter);
      } else if (latestEvent && latestEvent.payload !== null && latestEvent.payload !== undefined) {
        sub.state[sub.varName] = latestEvent.payload;
      }
    }
  }

  // from: { since, cursor, etag, channels } of what the server told this tab, for the other tabs
  async function dispatchBatch(events, from) {
    if (!events || events.length === 0) return;
    if (from && bc) {
      try { bc.postMessage({ ...from, events }); } catch (_) {}
    }
    const latestByChannel = Object.create(null);
    for (const ev of events) {
      if (ev && ev.channel) latestByChannel[ev.channel] = ev;
    }
    for (const ch of Object.keys(latestByChannel)) {
      await applyChannel(ch, latestByChannel[ch]);
    }
  }

  function connectHub(hub, token, hubUrl, channels, from) {
    if (typeof EventSource !== 'function' || eventSource) return;
    pushed = { channels, cursor: from };
    if (subs.some(unheard)) return; // came during the request: ask again first
    try {
      const target = hubUrl || (hub + '/subscribe?token=' + encodeURIComponent(token || ''));
      const es = new EventSource(target);
      eventSource = es;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      let opened = false;
      es.onopen = () => { opened = true; };
      es.onmessage = (e) => {
        try {
          const ev = php.parseJson(e.data);
          const since = pushed.cursor;
          if (ev && typeof ev.id === 'number' && ev.id > since) {
            pushed.cursor = ev.id;
            advance(channels, since, ev.id, '');
          }
          dispatchBatch([ev], { since, cursor: pushed.cursor, etag: '', channels });
        } catch (_) {}
      };
      es.onerror = () => {
        // Hub unreachable, token expired or connection at its end: fall back smoothly to cursor polling, which
        // soon gets the next one
        es.close();
        if (eventSource === es) eventSource = null;
        if (opened) stepIdx = 0;
        scheduleNext();
      };
    } catch (_) {
      eventSource = null;
    }
  }

  function nextDelayMs() {
    const base = customIntervalMs > 0 ? customIntervalMs : STEPS[Math.min(stepIdx, STEPS.length - 1)];
    const spread = Math.round(base * 0.15);
    return Math.max(200, base + Math.floor(Math.random() * (spread * 2 + 1)) - spread);
  }

  async function pollOnce() {
    pruneDisconnected();
    if (subs.length === 0 || polling || eventSource) return;
    if (typeof document !== 'undefined' && document.hidden) return;
    polling = true;
    try {
      const channels = Array.from(new Set(subs.map((s) => s.channel)));
      const since = position();
      const url = '/_lyn/live?channels=' + encodeURIComponent(channels.join(',')) + '&since=' + encodeURIComponent(String(since));
      const headers = { Accept: 'application/json' };
      if (etag) headers['If-None-Match'] = etag;
      const res = await fetch(url, { headers, cache: 'no-store' });
      if (res.status === 304) {
        if (stepIdx < STEPS.length - 1) stepIdx++;
        return;
      }
      if (!res.ok) {
        if (stepIdx < STEPS.length - 1) stepIdx++;
        return;
      }
      const nextTag = (res.headers && typeof res.headers.get === 'function' ? res.headers.get('ETag') : '') || '';
      const data = php.parseJson(await res.text());
      const next = data && typeof data.cursor === 'number' ? Math.max(data.cursor, since) : since;
      advance(channels, since, next, nextTag);
      if (data && (data.hubUrl || (data.hub && data.token))) {
        connectHub(String(data.hub || ''), String(data.token || ''), data.hubUrl ? String(data.hubUrl) : '', channels, next);
      }
      const events = (data && Array.isArray(data.events)) ? data.events : [];
      if (events.length > 0) {
        stepIdx = 0; // active traffic: snap back to fastest interval
        await dispatchBatch(events, { since, cursor: next, etag: nextTag, channels });
      } else if (stepIdx < STEPS.length - 1) {
        stepIdx++; // idle: back off smoothly
      }
    } catch (_) {
      if (stepIdx < STEPS.length - 1) stepIdx++;
    } finally {
      polling = false;
      if (!eventSource) scheduleNext();
    }
  }

  function scheduleNext() {
    if (timer !== null) clearTimeout(timer);
    if (subs.length === 0 || eventSource) {
      timer = null;
      return;
    }
    timer = setTimeout(pollOnce, nextDelayMs());
  }

  function bindLive(state, spec, el) {
    if (!spec || typeof spec !== 'object') return;
    initBroadcast();
    // Without a cursor of its own, as far as the rest of the page
    const newest = Math.max(0, ...subs.concat(Object.values(spec)).map((s) => (s && typeof s.cursor === 'number' ? s.cursor : 0)));
    for (const varName of Object.keys(spec)) {
      const cfg = spec[varName];
      if (!cfg) continue;
      const list = Array.isArray(cfg.channels)
        ? cfg.channels
        : (cfg.channel ? [cfg.channel] : []);
      if (list.length === 0) continue;
      for (const ch of list) {
        if (!ch) continue;
        subs.push({
          state,
          varName,
          channel: String(ch),
          cursor: typeof cfg.cursor === 'number' ? cfg.cursor : newest,
          rpc: cfg.rpc ? String(cfg.rpc) : null,
          args: Array.isArray(cfg.args) ? cfg.args : [],
          el,
          inflight: false,
          again: false,
        });
      }
    }
    if (!visBound && typeof document !== 'undefined' && typeof document.addEventListener === 'function') {
      visBound = true;
      document.addEventListener('visibilitychange', () => {
        if (!document.hidden && subs.length > 0 && !eventSource) {
          stepIdx = 0;
          pollOnce();
        }
      });
    }
    etag = '';
    if (eventSource && subs.some(unheard)) {
      // The open answer doesn't carry this: ask once, and have a new one opened
      eventSource.close();
      eventSource = null;
      setTimeout(pollOnce, 25);
    }
    if (subs.length > 0 && timer === null && !polling && !eventSource) {
      scheduleNext();
    }
  }

  lyn.live = {
    refresh: pollOnce,
    setIntervalMs(ms) {
      customIntervalMs = Math.max(200, Number(ms) || 0);
    },
  };

  return { bind: bindLive };
});
