// Rust standard library & Lyn helpers available in browser-compiled `.lynrs` expressions & handlers.
// Tree-shaken per page into __pe.rust.extend(...) / __pe.php.extend(...) via runtime/dist/rust.json.
(({ php, global, raw, isPlainObject, isArrayLike, valuesOf, entriesOf, keysOf, utf8Length }) => {
  function padStr(str, width, ch, left) {
    if (!width || str.length >= width) return str;
    const fill = ch.repeat(width - str.length);
    return left ? str + fill : fill + str;
  }

  function zState() {
    if (!global.__lynZ) {
      global.__lynZ = {
        layers: { base: 0, sticky: 100, dropdown: 200, overlay: 300, drawer: 400, modal: 500, popover: 600, toast: 700, tooltip: 800 },
        stacks: {}
      };
    }
    return global.__lynZ;
  }

  function permList() {
    if (Array.isArray(global.__lyn_permissions)) return global.__lyn_permissions;
    if (typeof document !== 'undefined' && typeof document.querySelector === 'function') {
      const meta = document.querySelector('meta[name="lyn-permissions"]');
      const rawVal = meta ? (meta.getAttribute('content') || '') : '';
      if (global.__lyn_perm_raw === rawVal && Array.isArray(global.__lyn_perm_cache)) {
        return global.__lyn_perm_cache;
      }
      global.__lyn_perm_raw = rawVal;
      try {
        const parsed = rawVal ? JSON.parse(rawVal) : [];
        global.__lyn_perm_cache = Array.isArray(parsed) ? parsed : [];
        return global.__lyn_perm_cache;
      } catch (_) {
        global.__lyn_perm_cache = [];
        return [];
      }
    }
    return [];
  }

  function permMatch(grant, needle) {
    if (grant === '*' || grant === needle) return true;
    if (grant.endsWith('.*') || grant.endsWith(':*')) {
      const prefix = grant.slice(0, -1);
      return needle.startsWith(prefix);
    }
    return false;
  }

  return {
    // --- Core / Slice / Vec / Collection helpers
    len(v) {
      if (v === null || v === undefined) return 0;
      if (typeof v === 'string') return utf8Length(v);
      const r = raw(v);
      if (Array.isArray(r)) return r.length;
      if (isPlainObject(r)) return Object.keys(r).length;
      return 0;
    },
    is_empty(v) {
      return php.len(v) === 0;
    },
    eq(a, b) {
      const ra = raw(a), rb = raw(b);
      if (ra === rb) return true;
      if (typeof ra === 'string' && typeof rb === 'string') return ra === rb;
      if (Array.isArray(ra) && Array.isArray(rb)) {
        if (ra.length !== rb.length) return false;
        for (let i = 0; i < ra.length; i++) if (!php.eq(ra[i], rb[i])) return false;
        return true;
      }
      return JSON.stringify(ra) === JSON.stringify(rb);
    },
    push(arr, ...items) {
      const r = raw(arr);
      const base = Array.isArray(r) ? r.slice() : [];
      base.push(...items);
      return base;
    },
    append(arr, ...items) {
      return php.push(arr, ...items);
    },
    pop(arr) {
      const r = raw(arr);
      return Array.isArray(r) ? r.slice(0, -1) : [];
    },
    slice(v, start, end) {
      if (typeof v === 'string') return v.slice(start, end);
      const r = raw(v);
      if (Array.isArray(r)) return r.slice(start, end);
      return [];
    },
    concat(a, b) {
      const ra = raw(a), rb = raw(b);
      if (Array.isArray(ra)) return ra.concat(Array.isArray(rb) ? rb : [rb]);
      return String(ra ?? '') + String(rb ?? '');
    },
    filter(arr, fn) {
      return valuesOf(arr).filter((item, idx) => Boolean(fn(item, idx)));
    },
    map(arr, fn) {
      return valuesOf(arr).map((item, idx) => fn(item, idx));
    },
    find(arr, fn) {
      const found = valuesOf(arr).find((item, idx) => Boolean(fn(item, idx)));
      return found === undefined ? null : found;
    },
    any(arr, fn) {
      return valuesOf(arr).some((item, idx) => Boolean(fn(item, idx)));
    },
    all(arr, fn) {
      return valuesOf(arr).every((item, idx) => Boolean(fn(item, idx)));
    },
    count(arr, fn) {
      const vals = valuesOf(arr);
      if (typeof fn !== 'function') return vals.length;
      let n = 0;
      for (let i = 0; i < vals.length; i++) if (fn(vals[i], i)) n++;
      return n;
    },
    sum(arr) {
      let total = 0;
      for (const x of valuesOf(arr)) total += Number(x) || 0;
      return total;
    },
    sum_by(arr, fn) {
      let total = 0;
      for (const x of valuesOf(arr)) total += Number(typeof fn === 'function' ? fn(x) : (x && x[fn])) || 0;
      return total;
    },
    sort(arr, fn) {
      const copy = valuesOf(arr).slice();
      if (typeof fn === 'function') return copy.sort(fn);
      return copy.sort((a, b) => (typeof a === 'number' && typeof b === 'number' ? a - b : String(a).localeCompare(String(b))));
    },
    reverse(arr) {
      return valuesOf(arr).slice().reverse();
    },
    unique(arr) {
      const out = [];
      const seen = new Set();
      for (const item of valuesOf(arr)) {
        const k = typeof item === 'object' && item !== null ? JSON.stringify(raw(item)) : String(item);
        if (!seen.has(k)) { seen.add(k); out.push(item); }
      }
      return out;
    },
    range(start, end, step) {
      const s = step || 1;
      const out = [];
      if (s > 0) for (let i = start; i < end; i += s) out.push(i);
      else if (s < 0) for (let i = start; i > end; i += s) out.push(i);
      return out;
    },
    keys(obj) {
      return keysOf(obj);
    },
    values(obj) {
      return valuesOf(obj);
    },
    entries(obj) {
      return entriesOf(obj);
    },
    remove_at(arr, idx) {
      const copy = valuesOf(arr).slice();
      if (idx >= 0 && idx < copy.length) copy.splice(idx, 1);
      return copy;
    },

    // --- String helpers (Rust str / String equivalents)
    trim(s, chars) {
      const str = String(s ?? '');
      if (chars === undefined) return str.trim();
      const set = new Set(String(chars));
      let a = 0, b = str.length;
      while (a < b && set.has(str[a])) a++;
      while (b > a && set.has(str[b - 1])) b--;
      return str.slice(a, b);
    },
    trim_start(s, chars) {
      const str = String(s ?? '');
      if (chars === undefined) return str.trimStart();
      const set = new Set(String(chars));
      let a = 0;
      while (a < str.length && set.has(str[a])) a++;
      return str.slice(a);
    },
    trim_end(s, chars) {
      const str = String(s ?? '');
      if (chars === undefined) return str.trimEnd();
      const set = new Set(String(chars));
      let b = str.length;
      while (b > 0 && set.has(str[b - 1])) b--;
      return str.slice(0, b);
    },
    to_lowercase(s) {
      return String(s ?? '').toLowerCase();
    },
    to_uppercase(s) {
      return String(s ?? '').toUpperCase();
    },
    capitalize(s) {
      const str = String(s ?? '');
      return str.length ? str[0].toUpperCase() + str.slice(1) : '';
    },
    starts_with(haystack, needle) {
      return String(haystack ?? '').startsWith(String(needle ?? ''));
    },
    ends_with(haystack, needle) {
      return String(haystack ?? '').endsWith(String(needle ?? ''));
    },
    contains(haystack, needle) {
      const r = raw(haystack);
      if (Array.isArray(r)) return r.some((x) => php.eq(x, needle));
      return String(r ?? '').includes(String(needle ?? ''));
    },
    find_index(haystack, needle) {
      const r = raw(haystack);
      if (Array.isArray(r)) {
        const idx = r.findIndex((x) => php.eq(x, needle));
        return idx === -1 ? null : idx;
      }
      const idx = String(r ?? '').indexOf(String(needle ?? ''));
      return idx === -1 ? null : idx;
    },
    split(s, delim) {
      return String(s ?? '').split(String(delim ?? ''));
    },
    join(arr, sep) {
      return valuesOf(arr).map((x) => String(x ?? '')).join(String(sep ?? ''));
    },
    replace(s, needle, replacement) {
      return String(s ?? '').split(String(needle ?? '')).join(String(replacement ?? ''));
    },
    repeat(s, n) {
      return String(s ?? '').repeat(Math.max(0, Math.trunc(Number(n) || 0)));
    },
    chars(s) {
      return Array.from(String(s ?? ''));
    },
    substr(s, start, length) {
      const str = String(s ?? '');
      const st = start < 0 ? Math.max(0, str.length + start) : start;
      return length === undefined ? str.slice(st) : str.slice(st, st + Math.max(0, length));
    },
    pad_start(s, width, ch) {
      return padStr(String(s ?? ''), width, ch || ' ', false);
    },
    pad_end(s, width, ch) {
      return padStr(String(s ?? ''), width, ch || ' ', true);
    },
    slugify(s) {
      return String(s ?? '').toLowerCase().trim().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '');
    },

    // --- Formatting & Parsing (format! / Display equivalents)
    fmt(template, ...args) {
      let i = 0;
      return String(template ?? '').replace(/\{([^}]*)\}/g, (match, spec) => {
        if (i >= args.length) return match;
        const v = args[i++];
        if (spec === '' || spec === '?' || spec === ':?') return typeof v === 'object' && v !== null ? JSON.stringify(raw(v)) : String(v ?? '');
        if (spec === ':x' || spec === 'x') return (Math.trunc(Number(v) || 0) >>> 0).toString(16);
        if (spec === ':X' || spec === 'X') return (Math.trunc(Number(v) || 0) >>> 0).toString(16).toUpperCase();
        const fm = /^:?\.(\d+)$/.exec(spec);
        if (fm) return (Number(v) || 0).toFixed(Number(fm[1]));
        return String(v ?? '');
      });
    },
    number_format(val, decimals) {
      const n = Number(val) || 0;
      const d = decimals === undefined ? 0 : Math.max(0, Math.trunc(decimals));
      const fixed = n.toFixed(d);
      const parts = fixed.split('.');
      parts[0] = parts[0].replace(/\B(?=(\d{3})+(?!\d))/g, ',');
      return parts.join('.');
    },
    format_number(val, decimals) {
      return php.number_format(val, decimals);
    },
    parse_int(s, radix) {
      const n = Number.parseInt(String(s ?? '').trim(), radix || 10);
      return Number.isNaN(n) ? 0 : n;
    },
    parse_float(s) {
      const n = Number.parseFloat(String(s ?? '').trim());
      return Number.isNaN(n) ? 0 : n;
    },
    to_string(v) {
      return String(v ?? '');
    },
    to_int(v) {
      return Math.trunc(Number(v) || 0);
    },
    to_float(v) {
      return Number(v) || 0;
    },
    coalesce(v, fallback) {
      return v === null || v === undefined ? fallback : v;
    },

    // --- Math (Rust numeric methods & std::cmp equivalents)
    min(...vals) {
      return vals.length ? Math.min(...vals.map(Number)) : 0;
    },
    max(...vals) {
      return vals.length ? Math.max(...vals.map(Number)) : 0;
    },
    abs(v) {
      return Math.abs(Number(v) || 0);
    },
    floor(v) {
      return Math.floor(Number(v) || 0);
    },
    ceil(v) {
      return Math.ceil(Number(v) || 0);
    },
    round(v, decimals) {
      const n = Number(v) || 0;
      if (!decimals) return Math.round(n);
      const factor = Math.pow(10, decimals);
      return Math.round(n * factor) / factor;
    },
    sqrt(v) {
      return Math.sqrt(Number(v) || 0);
    },
    pow(a, b) {
      return Math.pow(Number(a) || 0, Number(b) || 0);
    },
    clamp(v, lo, hi) {
      return Math.min(Number(hi), Math.max(Number(lo), Number(v) || 0));
    },

    // --- JSON & URL
    json_encode(v) {
      return JSON.stringify(raw(v));
    },
    json_decode(s) {
      try { return JSON.parse(String(s ?? 'null')); } catch (_) { return null; }
    },
    url_encode(s) {
      return encodeURIComponent(String(s ?? ''));
    },
    url_decode(s) {
      try { return decodeURIComponent(String(s ?? '').replace(/\+/g, ' ')); } catch (_) { return String(s ?? ''); }
    },

    // --- Semantic Z-Index Layer Manager (parity with src/ui/zindex.rs)
    z_index(layer, offset) {
      const st = zState();
      const base = st.layers[String(layer || 'base').toLowerCase()] ?? 0;
      return base + (Number(offset) || 0);
    },
    z_index_next(layer) {
      const st = zState();
      const key = String(layer || 'modal').toLowerCase();
      const base = st.layers[key] ?? 500;
      const cur = st.stacks[key] || 0;
      st.stacks[key] = cur + 1;
      return base + cur + 1;
    },
    z_index_current(layer) {
      const st = zState();
      const key = String(layer || 'modal').toLowerCase();
      const base = st.layers[key] ?? 500;
      return base + (st.stacks[key] || 0);
    },
    z_index_release(layer) {
      const st = zState();
      const key = String(layer || 'modal').toLowerCase();
      if (st.stacks[key] > 0) st.stacks[key]--;
      return (st.layers[key] ?? 500) + (st.stacks[key] || 0);
    },
    zIndex(layer, offset) {
      return php.z_index(layer, offset);
    },
    zIndexNext(layer) {
      return php.z_index_next(layer);
    },
    zIndexCurrent(layer) {
      return php.z_index_current(layer);
    },
    zIndexRelease(layer) {
      return php.z_index_release(layer);
    },

    // --- Granular RBAC Permission Objects (SSR + browser parity)
    is_allowed(permission) {
      const wanted = String(permission ?? '').split(/[|,]/).map((s) => s.trim()).filter(Boolean);
      if (wanted.length === 0) return false;
      const grants = permList();
      if (grants.length === 0) return false;
      for (const needle of wanted) {
        for (const grant of grants) {
          if (permMatch(String(grant), needle)) return true;
        }
      }
      return false;
    },
    isAllowed(permission) {
      return php.is_allowed(permission);
    },
    page_path() {
      return typeof global.location !== 'undefined' ? (global.location.pathname || '/') : '/';
    },
    page_query(key, fallback) {
      if (typeof global.location === 'undefined' || typeof URLSearchParams === 'undefined') return fallback === undefined ? '' : fallback;
      const v = new URLSearchParams(global.location.search || '').get(String(key));
      return v === null ? (fallback === undefined ? '' : fallback) : v;
    },
    cx(...args) {
      const out = [];
      for (const a of args) {
        if (!a) continue;
        if (typeof a === 'string') {
          if (a.trim()) out.push(a.trim());
        } else if (Array.isArray(a)) {
          for (const item of a) if (item && typeof item === 'string') out.push(item);
        } else if (typeof a === 'object') {
          const r = raw(a);
          for (const [k, v] of Object.entries(r)) if (v) out.push(k);
        }
      }
      return out.join(' ');
    },
    ucfirst(s) {
      return php.capitalize(s);
    },
    upper(s) {
      return php.to_uppercase(s);
    },
    lower(s) {
      return php.to_lowercase(s);
    },
    urlencode(s) {
      return php.url_encode(s);
    },
    fmt_php(n) {
      return php.number_format(n, 2);
    },
    fmt_usd(cents) {
      return '$' + php.number_format((Number(cents) || 0) / 100, 2);
    },
    in_array(val, arr) {
      return php.contains(arr, val);
    },
    get(obj, key, fallback) {
      if (obj === null || obj === undefined) return fallback === undefined ? null : fallback;
      const r = raw(obj);
      const v = Object.prototype.hasOwnProperty.call(r, key) ? r[key] : undefined;
      return v === undefined || v === null ? (fallback === undefined ? null : fallback) : v;
    },
    set_key(obj, key, val) {
      const base = obj && typeof obj === 'object' ? Object.assign({}, raw(obj)) : {};
      base[key] = val;
      return base;
    },
    merge(a, b) {
      const ra = raw(a), rb = raw(b);
      if (Array.isArray(ra) || Array.isArray(rb)) {
        return (Array.isArray(ra) ? ra : []).concat(Array.isArray(rb) ? rb : []);
      }
      return Object.assign({}, ra && typeof ra === 'object' ? ra : {}, rb && typeof rb === 'object' ? rb : {});
    },
    column(arr, key) {
      return valuesOf(arr).map((x) => (x && typeof x === 'object' ? raw(x)[key] : null));
    },
    map_idx(arr, fn) {
      return valuesOf(arr).map((item, idx) => fn(item, idx));
    },
    tasks_for_column(tasks, colId) {
      const cid = Number(colId);
      return valuesOf(tasks).filter((t) => t && Number(t.column_id) === cid);
    },
    holiday_for_date(list, date) {
      if (!list) return null;
      for (const h of valuesOf(list)) {
        if (h && String(h.date || '') === String(date || '')) return h.localName || h.name || null;
      }
      return null;
    }
  };
});
