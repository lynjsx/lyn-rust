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
    },

    // --- What compiled browser code calls (src/native/emit.rs). Named rs_*, as lyn.js has functions of its own
    // called eq, push and at, with PHP's meaning
    rs_disp(v, float) {
      // A number as Rust's {} writes it: never with an exponent, and -0 only for an f64
      if (typeof v !== 'number') return v === null || v === undefined ? '' : String(v);
      if (v === 0) return float && Object.is(v, -0) ? '-0' : '0';
      if (Number.isNaN(v)) return 'NaN';
      if (!Number.isFinite(v)) return v > 0 ? 'inf' : '-inf';
      const s = String(v);
      const m = /^(-?)(\d)(?:\.(\d+))?e([+-]\d+)$/.exec(s);
      if (!m) return s;
      const digits = m[2] + (m[3] || '');
      const at = 1 + Number(m[4]);
      if (at <= 0) return m[1] + '0.' + '0'.repeat(-at) + digits;
      return m[1] + digits.padEnd(at, '0');
    },
    rs_text(v, float) {
      if (v === null || v === undefined || typeof v === 'boolean') return '';
      if (typeof v === 'number') return php.rs_disp(v, float);
      if (Array.isArray(v)) return v.map((x) => php.rs_text(x, float));
      if (isPlainObject(v)) return valuesOf(v).map((x) => php.rs_text(x, float));
      return v;
    },
    rs_attr(v) {
      return typeof v === 'number' ? php.rs_disp(v, 1) : v;
    },
    rs_fixed(v, n) {
      // {:.2}: a tie goes to the even digit, as in Rust (toFixed takes it up)
      if (!Number.isFinite(v)) return php.rs_disp(v, 1);
      const neg = v < 0 || Object.is(v, -0);
      const exact = Math.abs(v) < 1e21 ? Math.abs(v).toFixed(100) : BigInt(Math.abs(v)).toString() + '.' + '0'.repeat(100);
      const cut = exact.indexOf('.') + 1 + n;
      let head = exact.slice(0, n === 0 ? cut - 1 : cut);
      const rest = exact.slice(cut);
      const last = Number(head[head.length - 1]);
      if (rest[0] > '5' || (rest[0] === '5' && (/[1-9]/.test(rest.slice(1)) || last % 2 === 1))) {
        const up = (BigInt(head.replace('.', '')) + 1n).toString().padStart(n + 1, '0');
        head = n === 0 ? up : up.slice(0, -n) + '.' + up.slice(-n);
      }
      return (neg ? '-' : '') + head;
    },
    rs_group(v, n) {
      const s = php.rs_fixed(Number(v), n).replace(/^-(?=[0.]*$)/, '');
      const [whole, rest] = s.split('.');
      return whole.replace(/\B(?=(\d{3})+(?!\d))/g, ',') + (rest === undefined ? '' : '.' + rest);
    },
    rs_pad(v, width, align, fill, zero) {
      const s = String(v);
      const missing = width - Array.from(s).length;
      if (missing <= 0) return s;
      if (zero) return s[0] === '-' ? '-' + '0'.repeat(missing) + s.slice(1) : '0'.repeat(missing) + s;
      const left = align === '>' ? missing : align === '^' ? Math.floor(missing / 2) : 0;
      return fill.repeat(left) + s + fill.repeat(missing - left);
    },
    rs_eq(a, b) {
      const x = raw(a), y = raw(b);
      if (x === y || ((x === null || x === undefined) && (y === null || y === undefined))) return true;
      if (x === null || y === null || typeof x !== 'object' || typeof y !== 'object') return false;
      if (Array.isArray(x) !== Array.isArray(y)) return false;
      const keys = Object.keys(x);
      return keys.length === Object.keys(y).length && keys.every((k) => php.rs_eq(x[k], y[k]));
    },
    rs_idiv(a, b) {
      if (b === 0) throw new RangeError('attempt to divide by zero');
      return Math.trunc(a / b) + 0;
    },
    rs_irem(a, b) {
      if (b === 0) throw new RangeError('attempt to calculate the remainder with a divisor of zero');
      return (a % b) + 0;
    },
    rs_mod(a, b) {
      const r = php.rs_irem(a, b);
      return r < 0 ? r + Math.abs(b) : r;
    },
    rs_usub(a, b) {
      if (b > a) throw new RangeError('attempt to subtract with overflow');
      return a - b;
    },
    rs_cast(v, bits, unsigned, float) {
      if (float) {
        // From an f64: cut off, and held at the type's ends
        const max = unsigned ? 2 ** bits - 1 : 2 ** (bits - 1) - 1;
        const min = unsigned ? 0 : -(2 ** (bits - 1));
        const n = Math.trunc(typeof v === 'string' && Array.from(v).length === 1 ? v.codePointAt(0) : Number(v));
        return Number.isNaN(n) ? 0 : Math.min(max, Math.max(min, n)) + 0;
      }
      const top = 2 ** (unsigned ? bits : bits - 1);
      if (v < top && v >= (unsigned ? 0 : -top)) return v;
      // The number's last bits, counted exactly: a sum with 2 ** 64 has no room for them
      let n = BigInt(v);
      if (n === 1n << 64n) n--; // (u64::MAX, which a number of the browser can't be)
      return Number(unsigned ? BigInt.asUintN(bits, n) : BigInt.asIntN(bits, n));
    },
    rs_round(v) {
      // Halves away from zero
      const t = Math.trunc(v);
      return Math.abs(v - t) >= 0.5 ? t + Math.sign(v) : t;
    },
    rs_at(v, i, opt) {
      if (opt) return php.rs_get(v, i);
      const r = v[i];
      if (r === undefined) throw new RangeError('index out of bounds: ' + i);
      return r;
    },
    rs_get(v, k) {
      if (v === null || typeof v !== 'object' || (Array.isArray(v) && typeof k !== 'number')) return null;
      return Object.hasOwn(v, k) ? v[k] ?? null : null;
    },
    // (in the order of the keys, as a BTreeMap has them)
    rs_map_set(map, k, v) {
      const n = (x) => /^-?\d+$/.test(x);
      const sort = ([a], [b]) => (n(a) && n(b) ? a - b : a < b ? -1 : 1);
      return Object.fromEntries([...Object.entries(map).filter(([x]) => x !== String(k)), [String(k), v]].sort(sort));
    },
    rs_map_del(map, k) {
      return Object.fromEntries(Object.entries(map).filter(([x]) => x !== String(k)));
    },
    rs_as(v, type) {
      if (type === 'whole') return Number.isInteger(v) ? v : null;
      return (type === 'array' ? Array.isArray(v) : typeof v === type) ? v : null;
    },
    rs_len(v) {
      if (typeof v === 'string') return utf8Length(v);
      return Array.isArray(v) ? v.length : Object.keys(v).length;
    },
    rs_range(a, b) {
      const out = [];
      for (let i = a; i < b; i++) out.push(i);
      return out;
    },
    rs_lines(s) {
      const l = s.split(/\r?\n/);
      if (l[l.length - 1] === '') l.pop();
      return l;
    },
    rs_zip(a, b) {
      return a.slice(0, b.length).map((x, i) => [x, b[i]]);
    },
    rs_pick(list, sign) {
      let best = null;
      for (const x of list) if (best === null || (sign > 0 ? x >= best : x < best)) best = x;
      return best;
    },
    rs_found(i) {
      return i < 0 ? null : i;
    },
    rs_sort(list) {
      return [...list].sort((a, b) => (a < b ? -1 : a > b ? 1 : 0));
    },
    rs_remove(list, i) {
      if (!(i in list)) throw new RangeError('removal index (is ' + i + ') should be < len (is ' + list.length + ')');
      return [...list.slice(0, i), ...list.slice(i + 1)];
    },
    rs_insert(list, i, x) {
      return [...list.slice(0, i), x, ...list.slice(i)];
    },
    rs_opt_list(v) {
      return v === null || v === undefined ? [] : [v];
    },
    rs_opt_map(v, f) {
      return v === null || v === undefined ? null : f(v);
    },
    rs_opt_filter(v, f) {
      return v === null || v === undefined || !f(v) ? null : v;
    },
    rs_unwrap(v) {
      if (v === null || v === undefined) throw new TypeError('called `Option::unwrap()` on a `None` value');
      return v;
    },
    rs_unwrap_ok(r) {
      if (!('Ok' in r)) throw new TypeError('called `Result::unwrap()` on an `Err` value: ' + r.Err);
      return r.Ok;
    },
    rs_result(p) {
      return p.then((v) => ({ Ok: v }), (e) => ({ Err: e.message }));
    },
    rs_sent(v) {
      if (v === undefined) throw new TypeError('the server could not compute a value this needs: see its log');
      return v;
    },
    rs_parse_int(s, bits, unsigned) {
      if (!/^[+-]?\d+$/.test(s) || (unsigned && s[0] === '-')) return { Err: s === '' ? 'cannot parse integer from empty string' : 'invalid digit found in string' };
      const n = Number(s);
      const top = unsigned ? 2 ** bits : 2 ** (bits - 1);
      if (n >= top || n < (unsigned ? 0 : -top)) return { Err: 'number too ' + (n < 0 ? 'small' : 'large') + ' to fit in target type' };
      return { Ok: n + 0 };
    },
    rs_parse_float(s) {
      if (!/^[+-]?(\d+\.?\d*([eE][+-]?\d+)?|\.\d+([eE][+-]?\d+)?)$/.test(s)) return { Err: s === '' ? 'cannot parse float from empty string' : 'invalid float literal' };
      return { Ok: Number(s) };
    },
    rs_int(s) {
      const r = php.rs_parse_int(String(s).trim(), 64, false);
      return 'Ok' in r ? r.Ok : 0;
    },
    rs_num(s) {
      const r = php.rs_parse_float(String(s).trim());
      return 'Ok' in r ? r.Ok : 0;
    },
    rs_first_up(s) {
      const c = Array.from(s);
      return c.length ? c[0].toUpperCase() + c.slice(1).join('') : '';
    },
    rs_url(s) {
      return encodeURIComponent(s);
    }
  };
});
