/*
 * Lyn runtime module: server. __lyn.callServer(), which compiled handlers use to call server functions, and
 * __lyn.serverValue(), for the server functions markup calls. A page
 * brings it with its components when one of them calls one (see Lyn\Runtime\BrowserRuntime).
 */
__lyn.extend('server', ({ lyn, php, rpcUrl, report }) => {
  function serverError(message, status, fn, cause, data) {
    const err = new Error(message);
    err.name = 'LynServerError';
    err.status = status;
    err.fn = fn;
    err.data = data === undefined ? null : data;
    if (cause) err.cause = cause;
    return err;
  }

  // CSRF tokens in the conventions frameworks use: <meta name="csrf-token"> (Laravel, Rails), or an
  // XSRF-TOKEN cookie echoed back as X-XSRF-TOKEN (Laravel, Angular, axios)
  function csrfHeaders() {
    if (typeof document === 'undefined') return {};
    if (typeof document.querySelector === 'function') {
      const meta = document.querySelector('meta[name="csrf-token"]');
      const token = meta && meta.getAttribute('content');
      if (token) return { 'X-CSRF-TOKEN': token };
    }
    const cookies = typeof document.cookie === 'string' ? document.cookie : '';
    const match = cookies.match(/(?:^|;\s*)XSRF-TOKEN=([^;]*)/);
    if (match) {
      try {
        return { 'X-XSRF-TOKEN': decodeURIComponent(match[1]) };
      } catch (_) {
        return {};
      }
    }
    return {};
  }

  // POSTs a request to the RPC endpoint; resolves with its JSON body (null when it isn't JSON) and the response
  async function post(name, body) {
    let res;
    try {
      res = await fetch(rpcUrl(), {
        method: 'POST',
        credentials: 'same-origin',
        headers: Object.assign({
          'Content-Type': 'application/json',
          'Accept': 'application/json',
          'X-Lyn-Rpc': '1'
        }, csrfHeaders()),
        body: php.json(body) // maps' keys in their PHP order
      });
    } catch (err) {
      throw serverError('Could not reach the server to call ' + name + '()', 0, name, err);
    }
    let data = null;
    try {
      const text = await res.text();
      data = text ? php.parseJson(text) : null;
    } catch (_) {
      data = null;
    }
    return { res, data };
  }

  /** The error a failed call reports: the server's message when it gave one. */
  function failure(name, status, data) {
    let message;
    if (data && typeof data.error === 'string') {
      message = data.error;
    } else if (status === 419) {
      // Laravel's CSRF check: the session (and its token) expired while the page was open.
      message = 'Your session has expired. Reload the page and try again.';
    } else if (status >= 400 && status < 500 && data && typeof data.message === 'string') {
      // A framework's own JSON error, such as Laravel's rate limiter ("Too Many Attempts.").
      message = data.message;
    } else {
      message = name + '() failed (HTTP ' + status + ')';
    }
    return serverError(message, status, name, undefined, data ? data.data : undefined);
  }

  lyn.callServer = async function (name, args) {
    const { res, data } = await post(name, { fn: name, args: args === undefined ? [] : args });
    if (!res.ok || !data || data.ok !== true) {
      throw failure(name, res.status, data);
    }
    return data.result === undefined ? null : data.result;
  };
  lyn.rpc = lyn.callServer;

  // ---------------------------------------------------------------------------------------------
  // Server functions in markup that updates in the browser: window.__lyn.serverValue(name, args, site) gives
  // the value of name(...args) from the server. The page brings the values its first render used (the
  // "calls" of an island's state); another one is asked for, with the others of the same render in one
  // request, and the island updates when it arrives. Until then a call shows its last value (site names
  // it; null: none, as in a list) or nothing.

  const MAX_CACHED = 1000;
  const MAX_BATCH = 100;
  const cache = new Map(); // call key => value
  const waiting = new Map(); // call key => islands to update when it arrives
  const last = new WeakMap(); // island => Map(site => last value)
  const queue = [];

  const keyOf = (name, args) => name + ':' + JSON.stringify(args);

  function remember(key, value) {
    cache.delete(key);
    cache.set(key, value);
    if (cache.size > MAX_CACHED) cache.delete(cache.keys().next().value);
  }

  async function flush() {
    // At most MAX_BATCH calls a request (Lyn\Runtime\ServerRegistry::MAX_BATCH)
    const batch = queue.splice(0, MAX_BATCH);
    if (queue.length) queueMicrotask(flush);
    let results = null;
    let error = null;
    try {
      const { res, data } = await post(batch[0].name, { batch: batch.map((c) => ({ fn: c.name, args: c.args })) });
      if (!res.ok || !data || data.ok !== true || !Array.isArray(data.results)) throw failure(batch[0].name, res.status, data);
      results = data.results;
    } catch (err) {
      error = err;
    }
    batch.forEach((c, i) => {
      const r = results && results[i];
      if (r && r.ok === true) {
        remember(c.key, r.result === undefined ? null : r.result);
      } else {
        // Shown as nothing; asked for again when the arguments change
        remember(c.key, null);
        report(error || failure(c.name, r && r.status, r), c.component, c.name + '() for markup');
      }
      const islands = waiting.get(c.key);
      waiting.delete(c.key);
      for (const update of islands) update();
    });
  }

  lyn.serverValue = function (name, args, site) {
    const key = keyOf(name, args);
    const island = lyn.rendering;
    const sites = island ? last.get(island) || (last.set(island, new Map()), last.get(island)) : null;
    if (cache.has(key)) {
      const value = cache.get(key);
      if (site !== null && sites) sites.set(site, value);
      return value;
    }
    if (island) {
      if (!waiting.has(key)) {
        waiting.set(key, new Set());
        queue.push({ key, name, args, component: island.name });
        if (queue.length === 1) queueMicrotask(flush);
      }
      waiting.get(key).add(island.update);
    }
    return site !== null && sites && sites.has(site) ? sites.get(site) : null;
  };

  // The values an island's first render used (see Lyn\Runtime\ComponentContext::recordCall)
  return {
    seed(calls) {
      for (const key of Object.keys(calls)) remember(key, calls[key]);
    }
  };
});
