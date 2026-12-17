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
  const subs = []; // { state, varName, channel, rpc, args, el, inflight }
  const STEPS = [1500, 3000, 5000, 10000];
  let stepIdx = 0;
  let customIntervalMs = 0;
  let cursor = 0;
  let etag = '';
  let timer = null;
  let polling = false;
  let visBound = false;
  let eventSource = null;
  let bc = null;

  function initBroadcast() {
    if (bc !== null || typeof BroadcastChannel !== 'function') return;
    try {
      bc = new BroadcastChannel('lyn:live');
      bc.onmessage = (ev) => {
        const msg = ev && ev.data;
        if (!msg || !Array.isArray(msg.events)) return;
        if (typeof msg.cursor === 'number' && msg.cursor > cursor) cursor = msg.cursor;
        if (msg.etag) etag = msg.etag;
        stepIdx = 0;
        dispatchBatch(msg.events, false);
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
        if (sub.inflight) continue;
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
          }
        }, jitter);
      } else if (latestEvent && latestEvent.payload !== null && latestEvent.payload !== undefined) {
        sub.state[sub.varName] = latestEvent.payload;
      }
    }
  }

  async function dispatchBatch(events, broadcast) {
    if (!events || events.length === 0) return;
    if (broadcast && bc) {
      try { bc.postMessage({ cursor, etag, events }); } catch (_) {}
    }
    const latestByChannel = Object.create(null);
    for (const ev of events) {
      if (ev && ev.channel) latestByChannel[ev.channel] = ev;
    }
    for (const ch of Object.keys(latestByChannel)) {
      await applyChannel(ch, latestByChannel[ch]);
    }
  }

  function connectHub(hub, token, hubUrl) {
    if (typeof EventSource !== 'function' || eventSource) return;
    try {
      const target = hubUrl || (hub + '/subscribe?token=' + encodeURIComponent(token || ''));
      const es = new EventSource(target);
      eventSource = es;
      if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
      es.onmessage = (e) => {
        try {
          const ev = php.parseJson(e.data);
          if (ev && typeof ev.id === 'number' && ev.id > cursor) cursor = ev.id;
          dispatchBatch([ev], true);
        } catch (_) {}
      };
      es.onerror = () => {
        // Hub unreachable or token expired: fall back smoothly to cursor polling
        es.close();
        if (eventSource === es) eventSource = null;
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
      const url = '/_lyn/live?channels=' + encodeURIComponent(channels.join(',')) + '&since=' + encodeURIComponent(String(cursor));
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
      const nextTag = res.headers && typeof res.headers.get === 'function' ? res.headers.get('ETag') : '';
      if (nextTag) etag = nextTag;
      const data = php.parseJson(await res.text());
      if (data && typeof data.cursor === 'number' && data.cursor > cursor) {
        cursor = data.cursor;
      }
      if (data && (data.hubUrl || (data.hub && data.token))) {
        connectHub(String(data.hub || ''), String(data.token || ''), data.hubUrl ? String(data.hubUrl) : '');
      }
      const events = (data && Array.isArray(data.events)) ? data.events : [];
      if (events.length > 0) {
        stepIdx = 0; // active traffic: snap back to fastest interval
        await dispatchBatch(events, true);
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
    for (const varName of Object.keys(spec)) {
      const cfg = spec[varName];
      if (!cfg) continue;
      const list = Array.isArray(cfg.channels)
        ? cfg.channels
        : (cfg.channel ? [cfg.channel] : []);
      if (list.length === 0) continue;
      if (typeof cfg.cursor === 'number' && cfg.cursor > cursor) {
        cursor = cfg.cursor;
      }
      for (const ch of list) {
        if (!ch) continue;
        subs.push({
          state,
          varName,
          channel: String(ch),
          rpc: cfg.rpc ? String(cfg.rpc) : null,
          args: Array.isArray(cfg.args) ? cfg.args : [],
          el,
          inflight: false,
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
