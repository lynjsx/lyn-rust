/*
 * Lyn runtime module: call. [$data, $status, $error, $loading, $run, $progress, $errorData, $code] = call(...) wraps
 * external HTTP fetches, browser Promise APIs, and server functions with reactive data, status, error, loading and
 * HTTP status code variables, latest-wins race protection, and AbortController cleanup when the island leaves the page.
 * Bundled only on pages that use call() (0 bytes on pages that don't).
 */
__lyn.extend('call', ({ php, report }) => {
  function isResponse(v) {
    return !!(v && typeof v === 'object' && typeof v.ok === 'boolean' && typeof v.status === 'number' && typeof v.text === 'function');
  }

  async function unwrapResponse(res) {
    const type = (res.headers && typeof res.headers.get === 'function' ? res.headers.get('content-type') : '') || '';
    const isJson = /(?:^|\/|\+)json(?:;|$|\s)/i.test(type);
    const text = await res.text();
    if (!res.ok) {
      let msg = 'HTTP ' + res.status;
      // What the server said beyond the message: its "data" (a 422's {"errors": {...}} per field), or its "errors"
      let data = null;
      if (text) {
        if (isJson) {
          try {
            const parsed = php.parseJson(text);
            if (parsed && typeof parsed.error === 'string') msg = parsed.error;
            else if (parsed && typeof parsed.message === 'string') msg = parsed.message;
            if (parsed && typeof parsed === 'object') {
              if (parsed.data !== undefined && parsed.data !== null) data = parsed.data;
              else if (parsed.errors !== undefined && parsed.errors !== null) data = { errors: parsed.errors };
            }
          } catch (_) { /* keep HTTP status */ }
        } else {
          msg = text.slice(0, 200);
        }
      }
      const err = new Error(msg);
      err.status = res.status;
      err.data = data;
      throw err;
    }
    if (res.status === 204 || text === '') return null;
    return isJson ? php.parseJson(text) : text;
  }

  function prepareBody(body, headers) {
    if (typeof Blob === 'function' && body instanceof Blob && typeof FormData === 'function') {
      const fd = new FormData();
      fd.append('file', body, body.name || 'upload.bin');
      return fd;
    }
    if ((typeof FormData === 'function' && body instanceof FormData) || typeof body === 'string') return body;
    const hasCt = Object.keys(headers).some((k) => k.toLowerCase() === 'content-type');
    if (!hasCt) headers['Content-Type'] = 'application/json';
    return php.json(body);
  }

  function xhrFetch(url, opts, onProgress) {
    return new Promise((resolve, reject) => {
      const xhr = new XMLHttpRequest();
      xhr.open(opts.method, url, true);
      if (opts.credentials === 'include') xhr.withCredentials = true;
      for (const [k, v] of Object.entries(opts.headers)) {
        xhr.setRequestHeader(k, v);
      }
      if (xhr.upload) {
        xhr.upload.onprogress = (ev) => {
          if (ev && ev.lengthComputable && ev.total > 0) {
            onProgress(Math.min(100, Math.max(0, Math.round((ev.loaded / ev.total) * 100))));
          }
        };
      }
      opts.signal.addEventListener('abort', () => xhr.abort());
      xhr.onload = () => {
        const ct = xhr.getResponseHeader('content-type') || '';
        resolve({
          ok: xhr.status >= 200 && xhr.status < 300,
          status: xhr.status,
          headers: { get: () => ct },
          text: async () => xhr.responseText || '',
        });
      };
      xhr.onerror = () => reject(new Error('Network error'));
      xhr.onabort = () => {
        const err = new Error('Aborted');
        err.name = 'AbortError';
        reject(err);
      };
      xhr.send(opts.body === undefined ? null : opts.body);
    });
  }

  function bindCalls(state, target, props, specs, rootEl, compName) {
    const controllers = new Array(specs.length).fill(null);
    const seqs = new Array(specs.length).fill(0);
    let alive = true;

    const runners = specs.map((spec, idx) => {
      const vars = spec.vars;
      const setVar = (slot, val) => {
        if (vars[slot]) state[vars[slot]] = val;
      };

      return async function runCall(...args) {
        if (!alive || (rootEl && rootEl.isConnected === false)) return null;
        const seq = ++seqs[idx];
        if (controllers[idx]) {
          controllers[idx].abort();
          controllers[idx] = null;
        }
        const ac = new AbortController();
        controllers[idx] = ac;

        setVar('loading', true);
        setVar('status', 'loading');
        setVar('error', null);
        setVar('errorData', null);
        setVar('code', 0);
        setVar('progress', 0);

        try {
          let result;
          if (spec.fn) {
            result = await spec.fn(state, props, ...args);
          } else {
            let url = php.strval(spec.url(state, props));
            const method = (spec.method ? php.strval(spec.method(state, props)) : 'GET').toUpperCase();
            let body = spec.body ? spec.body(state, props) : undefined;
            if (args.length >= 2) {
              url = php.strval(args[0]);
              body = args[1];
            } else if (args.length === 1 && args[0] !== undefined) {
              if (typeof args[0] === 'string') url = args[0];
              else body = args[0];
            }
            const headers = {};
            const rawHeaders = spec.headers ? spec.headers(state, props) : null;
            if (rawHeaders && typeof rawHeaders === 'object') {
              for (const [k, v] of Object.entries(rawHeaders)) {
                if (v !== null && v !== undefined && v !== false) headers[k] = php.strval(v);
              }
            }
            const opts = { method, headers, signal: ac.signal };
            if (spec.credentials) opts.credentials = php.strval(spec.credentials(state, props));
            if (body !== undefined && body !== null && method !== 'GET' && method !== 'HEAD') {
              opts.body = prepareBody(body, headers);
            }
            if (vars.progress && typeof XMLHttpRequest === 'function') {
              result = await xhrFetch(url, opts, (pct) => {
                if (alive && seq === seqs[idx]) setVar('progress', pct);
              });
            } else {
              result = await fetch(url, opts);
            }
          }
          // The HTTP status of the response (a URL's fetch or XHR, or a Response a callback returned); a callback
          // that resolved to anything else, such as a server function's result, succeeded: 200
          let code = 200;
          if (isResponse(result)) {
            code = result.status;
            result = await unwrapResponse(result);
          }
          if (!alive || seq !== seqs[idx] || (rootEl && rootEl.isConnected === false)) return null;
          setVar('data', result);
          setVar('status', 'success');
          setVar('code', code);
          setVar('error', null);
          setVar('loading', false);
          setVar('progress', 100);
          return result;
        } catch (err) {
          if (!alive || seq !== seqs[idx] || (err && err.name === 'AbortError')) return null;
          const msg = err && typeof err.message === 'string' && err.message !== '' ? err.message : String(err);
          setVar('status', 'error');
          setVar('error', msg);
          // (a server function's RpcError data, or a URL's response data: what to show per field)
          setVar('errorData', err && err.data !== undefined ? err.data : null);
          // A failed response's status (unwrapResponse's, or a server function's RPC response); 0 for a network error
          setVar('code', err && typeof err.status === 'number' ? err.status : 0);
          setVar('loading', false);
          report(err, compName, 'call()');
          return null;
        } finally {
          if (controllers[idx] === ac) controllers[idx] = null;
        }
      };
    });

    Object.defineProperty(target, '__call', {
      value: (idx, ...args) => runners[idx](...args),
      configurable: true,
    });

    function start() {
      for (let i = 0; i < specs.length; i++) {
        const lazy = typeof specs[i].lazy === 'function'
          ? php.bool(specs[i].lazy(state, props))
          : !!specs[i].lazy;
        if (!lazy) runners[i]();
      }
    }

    function stop() {
      alive = false;
      for (let i = 0; i < controllers.length; i++) {
        if (controllers[i]) {
          controllers[i].abort();
          controllers[i] = null;
        }
      }
    }

    return { start, stop };
  }

  return { bind: bindCalls };
});
