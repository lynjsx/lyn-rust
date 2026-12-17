/*
 * Lyn browser runtime: the core every page with islands loads, one file that stays the same across pages and apps.
 *
 *  - __pe.php.*             PHP semantics compiled browser code relies on (PHP functions come with each page)
 *  - __pe.fn.*              file functions compiled to JS for markup
 *  - window.__lyn           island registry and hydration; the modules below add to it
 *
 * Modules plug in with __lyn.extend(name, factory); a page brings only those it uses (Lyn\Runtime\BrowserRuntime):
 *  - blocks, context, server  with the components that use them: markup built in the browser (__pe.h, lists),
 *                             context(), server function calls
 *  - nav, hmr                 as files of their own: navigation for 'spa' pages, hot reloading in development
 *
 * Errors in event handlers and bindings are reported with console.error and a "lyn:error" event on
 * window ({ detail: { error, component, where } }); they never stop the rest of the page from working. The same
 * goes for a component whose code throws while it registers (lyn.guard()), hydrates or updates, and for a
 * runtime module that fails to load: that island is reported with its component's name and stays as it was,
 * and every other island keeps working.
 */
(function (global) {
  'use strict';

  const BOOL_ATTRS = new Set([
    'disabled', 'checked', 'selected', 'readonly', 'required',
    'multiple', 'hidden', 'open', 'autofocus', 'novalidate'
  ]);
  // As Lyn\Runtime\Html: attributes holding a URL (see safeUrl), and those whose values are "true" and "false"
  const URL_ATTRS = new Set(['href', 'xlink:href', 'src', 'action', 'formaction', 'poster', 'cite', 'srcset', 'data']);
  // Where data:image/ URLs are kept: attributes that load an image, never ones the browser goes to (href, action)
  const IMAGE_ATTRS = new Set(['src', 'poster', 'srcset']);
  const SAFE_SCHEMES = new Set(['http', 'https', 'mailto', 'tel', 'sms', 'blob']);
  const STRING_BOOLEANS = new Set(['draggable', 'spellcheck', 'contenteditable']);

  const registry = new Map();
  // Modules added with lyn.extend(), by name
  const modules = Object.create(null);

  // ---------------------------------------------------------------------------------------------
  // Error reporting

  function report(error, component, where) {
    if (typeof console !== 'undefined' && console.error) {
      console.error('[Lyn] ' + (component ? '<' + component + '> ' : '') + where + ' failed:', error);
    }
    try {
      if (typeof global.dispatchEvent === 'function' && typeof global.CustomEvent === 'function') {
        global.dispatchEvent(new global.CustomEvent('lyn:error', { detail: { error, component, where } }));
      }
    } catch (_) { /* reporting must never throw */ }
  }

  function runHandler(fn, args, component, where) {
    try {
      const result = fn.apply(null, args);
      if (result && typeof result.then === 'function') {
        result.then(null, (err) => report(err, component, where));
      }
      return result;
    } catch (err) {
      report(err, component, where);
      return undefined;
    }
  }

  // ---------------------------------------------------------------------------------------------
  // onMount: runs once when an element appears; a function it returns runs when the element goes away

  const mounted = new Set();

  function mount(el, fn, key) {
    const k = key || 'mount';
    const seen = el.__lynMounted || (el.__lynMounted = new Set());
    if (seen.has(k)) return;
    seen.add(k);
    const keep = (cleanup) => {
      if (typeof cleanup !== 'function') return;
      (el.__lynCleanups || (el.__lynCleanups = [])).push(cleanup);
      mounted.add(el);
    };
    const result = fn(el);
    if (result && typeof result.then === 'function') result.then(keep, () => {}); else keep(result);
  }

  /** Runs the cleanups of root and the elements inside it (removed by a re-render or a page swap). */
  function unmount(root) {
    if (mounted.size === 0) return;
    for (const el of Array.from(mounted)) {
      let n = el;
      while (n && n !== root) n = n.parentNode;
      if (!n) continue;
      mounted.delete(el);
      const cleanups = el.__lynCleanups;
      el.__lynCleanups = null;
      for (const cleanup of cleanups) {
        try {
          cleanup();
        } catch (err) {
          report(err, null, 'onMount cleanup');
        }
      }
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Attributes

  /**
   * url, or about:blank when its scheme could run script on the page (javascript:) or open a page of its own
   * (data:text/html): as Lyn\Runtime\Html::safeUrl(), which says what is kept.
   */
  function safeUrl(url, attr) {
    if (attr === 'srcset') {
      // Each candidate is "URL [descriptor]"; one unsafe URL blanks the whole list
      const ok = url.split(',').every((c) => {
        const u = c.trim().split(/[\t\n\f\r ]+/)[0] || '';
        return safeUrl(u, 'src') === u;
      });
      return ok ? url : 'about:blank';
    }
    const bare = url.replace(/^[\x00-\x20]+/, '').replace(/[\t\n\r]/g, '');
    const m = /^([a-z][a-z0-9+.-]*):/i.exec(bare);
    if (!m) return url;
    const scheme = m[1].toLowerCase();
    return SAFE_SCHEMES.has(scheme) || (scheme === 'data' && IMAGE_ATTRS.has(attr) && /^data:image\//i.test(bare)) ? url : 'about:blank';
  }

  /** A ; { or } in a style value stays part of it (as Lyn\Runtime\Html::cssEscape()). */
  function cssEscape(css) {
    return css.replace(/\\[\s\S]?|[;{}]/g, (m) => (m.length === 2 ? m : '\\' + m));
  }

  /** class={['a', 'b' => $on]} and any other attribute given an array: the values, and the keys whose value is truthy. */
  function tokenList(val) {
    if (Array.isArray(val)) return val.filter((v) => php.bool(v)).map(php.strval).join(' ');
    return ownKeys(raw(val)).map((k) => [k, raw(val)[k]]).filter(([, v]) => php.bool(v)).map(([k, v]) => (/^\d+$/.test(k) ? php.strval(v) : k)).join(' ');
  }

  // Renders as Lyn\Runtime\Html::attribute() does on the server: what one says about a value, the other does too
  function applyAttr(el, name, val) {
    const attrName = name === 'className' ? 'class' : (name === 'htmlFor' ? 'for' : name);
    const lower = attrName.toLowerCase();

    // html={...}: trusted HTML as the element's content. data-pe-html marks it, so that island markers inside it
    // are never taken for the page's own (see hydrateIsland)
    if (attrName === 'html') {
      const next = val === null || val === undefined || val === false ? '' : php.strval(val);
      if (el.__lynHtml !== next) {
        el.setAttribute('data-pe-html', '');
        el.innerHTML = next;
        el.__lynHtml = next;
      }
      return;
    }

    if (attrName === 'value' && 'value' in el) {
      const next = val === null || val === undefined || val === false ? '' : php.strval(val);
      if (el.value !== next) {
        el.value = next;
      }
      return;
    }

    if (attrName === 'checked' && 'checked' in el) {
      el.checked = php.bool(val);
      return;
    }

    if (BOOL_ATTRS.has(lower)) {
      const boolVal = php.bool(val);
      if (lower in el) {
        el[lower] = boolVal;
      }
      if (boolVal) {
        el.setAttribute(attrName, '');
      } else {
        el.removeAttribute(attrName);
      }
      return;
    }

    // Inline handlers and srcdoc run script or render markup: never bound from data. Event props such as
    // onClick={fn} are listeners (blocks.js isEvent) and never reach here; a string or null under on* does.
    if (lower.startsWith('on') || lower === 'srcdoc') return;

    if (typeof val === 'boolean' && (STRING_BOOLEANS.has(lower) || lower.startsWith('aria-'))) {
      el.setAttribute(attrName, val ? 'true' : 'false');
      return;
    }

    if (attrName === 'style') {
      if (val && typeof val === 'object') {
        el.setAttribute('style', ownKeys(raw(val)).map((k) => [k, raw(val)[k]])
          .filter(([, v]) => v !== null && v !== undefined && v !== false)
          .map(([k, v]) => cssEscape(k) + ':' + cssEscape(php.strval(v))).join(';'));
      } else if (val === null || val === undefined || val === false) {
        el.removeAttribute('style');
      } else {
        el.setAttribute('style', php.strval(val));
      }
      return;
    }

    if (attrName === 'class') {
      let cls;
      if (val && typeof val === 'object') {
        cls = tokenList(val);
      } else {
        cls = val === null || val === undefined || val === false ? '' : php.strval(val);
      }
      if (cls === '') {
        el.removeAttribute('class');
      } else if (typeof el.className === 'string') {
        el.className = cls;
      } else {
        el.setAttribute('class', cls);
      }
      return;
    }

    if (val === null || val === undefined || val === false) {
      el.removeAttribute(attrName);
    } else if (val === true) {
      el.setAttribute(attrName, '');
    } else {
      const str = isArrayLike(val) ? tokenList(val) : php.strval(val);
      el.setAttribute(attrName, URL_ATTRS.has(lower) ? safeUrl(str, lower) : str);
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Reactive Page::* helpers (title, head, redirect)

  function escCss(v) {
    return global.CSS && CSS.escape ? CSS.escape(v) : v;
  }

  function headKey(el) {
    const tag = el.tagName.toLowerCase();
    if (tag === 'meta') {
      const name = el.getAttribute('name');
      if (name) return 'meta[name="' + escCss(name) + '"]';
      const prop = el.getAttribute('property');
      if (prop) return 'meta[property="' + escCss(prop) + '"]';
    }
    if (tag === 'link') {
      const rel = (el.getAttribute('rel') || '').toLowerCase();
      if (rel === 'canonical' || rel === 'icon' || rel === 'shortcut icon') {
        return 'link[rel="' + rel + '"]';
      }
    }
    return null;
  }

  function syncHeadEl(dst, src) {
    const keep = new Set();
    for (const attr of Array.from(src.attributes)) {
      keep.add(attr.name);
      dst.setAttribute(attr.name, attr.value);
    }
    for (const attr of Array.from(dst.attributes)) {
      if (!keep.has(attr.name)) dst.removeAttribute(attr.name);
    }
  }

  function parseHead(str) {
    if (str === '') return [];
    const parsed = lyn.parseHtml('<!doctype html><html><head>' + str + '</head><body></body></html>');
    return parsed && parsed.head ? Array.from(parsed.head.children) : [];
  }

  function headStr(html) {
    return html === null || html === undefined || html === false ? '' : php.strval(html).trim();
  }

  function applyHead(html, slot) {
    const head = document.head;
    if (!head) return;
    const str = headStr(html);
    if (slot && slot.html === str) return;
    const prev = slot ? slot.nodes : [];
    const next = [];
    for (const item of parseHead(str)) {
      const key = headKey(item);
      const existing = key ? head.querySelector(key) : null;
      if (existing) {
        syncHeadEl(existing, item);
        next.push(existing);
      } else {
        const clone = item.cloneNode(true);
        head.appendChild(clone);
        next.push(clone);
      }
    }
    if (slot) {
      for (const old of prev) {
        if (next.indexOf(old) < 0 && old.parentNode === head) head.removeChild(old);
      }
      slot.nodes = next;
      slot.html = str;
    }
  }

  function seedHead(html, slot) {
    const head = document.head;
    if (!head) return;
    const str = headStr(html);
    slot.html = str;
    for (const item of parseHead(str)) {
      const key = headKey(item);
      const existing = key
        ? head.querySelector(key)
        : Array.from(head.children).find((c) => c.outerHTML === item.outerHTML);
      if (existing) slot.nodes.push(existing);
    }
  }

  // ---------------------------------------------------------------------------------------------
  // PHP semantics

  // A PHP array is a JS object or array, whose own keys are its keys. Everything else an object answers to is
  // JavaScript's, not the array's: __proto__, constructor, toString and the rest of Object.prototype. Reading one
  // of those as a key, and writing into what came back, would change every object on the page (prototype
  // pollution: $a[$k1][$k2] = $v with $k1 '__proto__' from data), so keys are read and written as own keys only.
  const hasOwn = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

  // Key order. A PHP array (and a Ruby hash, a Python dict...) keeps its keys in the order they were added, but a
  // JS object lists its integer-like keys ('0', '10') first, in ascending order, then its other keys in the order
  // they were added: ['b' => 1, 10 => 2, 2 => 3] would loop as 2, 10, b. A map given an integer key out of that
  // order carries its real order in ORDER, a Map of its keys (as strings) kept by setKey() and delKey(), and
  // ownKeys() lists them by it. ORDER is a non-enumerable symbol: JSON.stringify, Object.keys and spreads don't see
  // it, which is why maps are read, copied and serialized here, with ownKeys(), copy() and toJson().
  const ORDER = Symbol('lyn.order');
  // The next key $a[] = ... takes, when unset() left it above what the keys say: PHP doesn't reuse a key it gave
  // out ([1, 2, 3] without key 2, then $a[] = 4, has keys 0, 1, 3)
  const NEXT = Symbol('lyn.next');
  const INDEX_KEY = /^(0|[1-9]\d*)$/;
  /** Whether JS files key k (a string) among an object's integer keys, ahead of the others. */
  const isIndexKey = (k) => INDEX_KEY.test(k) && (k.length < 10 || Number(k) < 4294967295);
  const hide = (obj, sym, value) => Object.defineProperty(obj, sym, { value, writable: true, configurable: true, enumerable: false });

  /** An object's own keys (strings), in the order they were added. */
  function ownKeys(obj) {
    const order = obj[ORDER];
    if (!order) return Object.keys(obj);
    const out = [];
    for (const k of order.keys()) if (hasOwn(obj, k)) out.push(k);
    const all = Object.keys(obj);
    if (all.length !== out.length) {
      for (const k of all) if (!order.has(k)) out.push(k); // keys written past setKey() go last
    }
    return out;
  }

  /** Before obj gets the new key k: records where it goes, when JS would put it elsewhere. */
  function track(obj, k) {
    let order = obj[ORDER];
    if (order) {
      order.delete(k); // one deleted past delKey(): added again, it goes last
      order.set(k, 1);
      return;
    }
    if (!isIndexKey(k)) return; // a string key goes last in JS too
    const keys = Object.keys(obj);
    if (keys.length === 0 || (isIndexKey(keys[keys.length - 1]) && Number(keys[keys.length - 1]) < Number(k))) {
      if (keys.length < 8) return; // still in JS's order; past a few keys, record the order from now on (it's cheaper than looking each time)
    }
    order = new Map();
    for (const x of keys) order.set(x, 1);
    order.set(k, 1);
    hide(obj, ORDER, order);
  }

  /** obj[key] = value for a PHP array: '__proto__' is a key like any other, as JSON.parse makes it. */
  function setKey(obj, key, value) {
    if (typeof key !== 'symbol' && !Array.isArray(obj) && !hasOwn(obj, key)) track(obj, String(key));
    if (key === '__proto__') Object.defineProperty(obj, key, { value, writable: true, enumerable: true, configurable: true });
    else obj[key] = value;
  }

  /** delete obj[key], for a PHP array: the key leaves its place in the order too. */
  function delKey(obj, key) {
    const order = obj[ORDER];
    if (order) order.delete(String(key));
    return delete obj[key];
  }

  /** A new object with [key, value] pairs, in their order (a key given twice keeps its first place). */
  function orderedObject(pairs) {
    const out = {};
    for (const [k, v] of pairs) setKey(out, k, v);
    return out;
  }

  /** The key $arr[] = ... gives: one past the largest integer key (0 with none), or more after an unset(). */
  function nextIndex(arr) {
    const r = raw(arr);
    let next = Array.isArray(r) ? r.length : 0;
    if (!Array.isArray(r)) {
      let any = false;
      for (const k of Object.keys(r)) {
        if (/^(0|-?[1-9]\d*)$/.test(k)) {
          const n = Number(k) + 1;
          if (!any || n > next) next = n;
          any = true;
        }
      }
    }
    return r[NEXT] !== undefined && r[NEXT] > next ? r[NEXT] : next;
  }

  // Half of a UTF-16 surrogate pair on its own (what substr() leaves of an emoji it cuts): no UTF-8 can hold it
  const LONE_SURROGATE = /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

  /**
   * v as JSON, objects' keys in their PHP order (see ORDER). replacer as JSON.stringify's, applied first. A lone
   * surrogate in a string is written as U+FFFD, as PHP writes bad UTF-8, so the server can always read it.
   */
  function toJson(v, space, replacer) {
    return JSON.stringify(v, function (k, x) {
      if (replacer) x = replacer.call(this, k, x);
      if (typeof x === 'string') return x.replace(LONE_SURROGATE, '\uFFFD');
      if (x === null || typeof x !== 'object' || Array.isArray(x)) return x;
      const r = raw(x);
      // JSON.stringify lists a proxy's keys from its ownKeys trap
      return r[ORDER] ? new Proxy(r, { ownKeys: () => ownKeys(r) }) : x;
    }, space);
  }

  // JSON.parse files an object's integer keys first, losing the order the server wrote them in. When there may be
  // such keys, they are marked first (a \u0000 in front, which keeps them strings, so in their place; keys that
  // already start with \u0000 get one more), then the objects that had them are rebuilt in that order.
  const INDEX_KEY_IN_JSON = /"(?:0|[1-9]\d*)"\s*:/;
  /** JSON.parse(text), keeping each object's keys in the order the text has them. */
  function parseJson(text) {
    if (typeof text !== 'string' || !INDEX_KEY_IN_JSON.test(text)) return JSON.parse(text);
    return unmark(JSON.parse(markKeys(text)));
  }

  /** text with a \u0000 in front of each key that is an integer or starts with \u0000 (a scan: strings are skipped whole). */
  function markKeys(text) {
    let out = '';
    let last = 0;
    let i = text.indexOf('"');
    while (i !== -1) {
      let j = i;
      for (;;) {
        j = text.indexOf('"', j + 1);
        if (j === -1) return text; // not JSON: JSON.parse says so
        let b = j - 1;
        while (text.charCodeAt(b) === 92) b--;
        if ((j - 1 - b) % 2 === 0) break; // after an even number of backslashes: the string's end
      }
      let k = j + 1;
      let c = text.charCodeAt(k);
      while (c === 32 || c === 10 || c === 13 || c === 9) c = text.charCodeAt(++k);
      if (c === 58) { // a key
        const f = text.charCodeAt(i + 1);
        let mark = false;
        if (f >= 48 && f <= 57) {
          mark = f !== 48 || j === i + 2; // digits, without a leading 0
          for (let p = i + 2; mark && p < j; p++) {
            const d = text.charCodeAt(p);
            mark = d >= 48 && d <= 57;
          }
        } else if (f === 92) {
          mark = text.startsWith('\\u0000', i + 1);
        }
        if (mark) {
          out += text.slice(last, i + 1) + '\\u0000';
          last = i + 1;
        }
      }
      i = text.indexOf('"', j + 1);
    }
    return last === 0 ? text : out + text.slice(last);
  }

  /** parseJson()'s second step: v with its objects' marked keys unmarked, in their order. */
  function unmark(v) {
    if (v === null || typeof v !== 'object') return v;
    if (Array.isArray(v)) {
      for (let i = 0; i < v.length; i++) {
        const x = v[i];
        if (x !== null && typeof x === 'object') v[i] = unmark(x);
      }
      return v;
    }
    let marks = false;
    for (const k in v) {
      if (k.charCodeAt(0) === 0) marks = true;
      const x = v[k];
      if (x !== null && typeof x === 'object') v[k] = unmark(x);
    }
    if (!marks) return v;
    const out = {};
    for (const k of Object.keys(v)) setKey(out, k.charCodeAt(0) === 0 ? k.slice(1) : k, v[k]);
    return out;
  }

  function isPlainObject(v) {
    if (v === null || typeof v !== 'object' || Array.isArray(v)) return false;
    if (v.constructor === Object) return true;
    const proto = Object.getPrototypeOf(v);
    return proto === Object.prototype || proto === null;
  }

  function isArrayLike(v) {
    return Array.isArray(v) || isPlainObject(v);
  }

  /** Whether a number can be a PHP int: a float it must be when it has a fraction, is -0 or is past PHP_INT_MAX. */
  const isIntNumber = (v) => Number.isInteger(v) && !Object.is(v, -0) && Math.abs(v) < 9223372036854775808;

  function typeName(v) {
    if (v === null || v === undefined) return 'null';
    if (typeof v === 'boolean') return 'bool';
    if (typeof v === 'number') return isIntNumber(v) ? 'int' : 'float';
    if (typeof v === 'string') return 'string';
    if (isArrayLike(v)) return 'array';
    return typeof v;
  }

  const NUMERIC_RE = /^[ \t\n\r\v\f]*[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?[ \t\n\r\v\f]*$/;
  const LEADING_NUMERIC_RE = /^[ \t\n\r\v\f]*[+-]?(\d+(\.\d*)?|\.\d+)([eE][+-]?\d+)?/;

  function isNumericString(s) {
    return typeof s === 'string' && NUMERIC_RE.test(s);
  }

  /** PHP's key for a JS one: '10' and '-3' are the integers 10 and -3; '010', '1.5' and 'a' stay strings. */
  const phpKey = (k) => (/^(0|-?[1-9]\d*)$/.test(k) && Number.isSafeInteger(Number(k)) ? Number(k) : k);

  function keysOf(v) {
    const r = raw(v);
    if (Array.isArray(r)) {
      const keys = [];
      r.forEach((_, i) => keys.push(i));
      return keys;
    }
    return ownKeys(r).map(phpKey);
  }

  function valuesOf(v) {
    if (v === null || v === undefined) return [];
    const r = raw(v);
    if (Array.isArray(r)) {
      return r.length === Object.keys(r).length ? r.slice() : Object.values(r);
    }
    if (isPlainObject(r)) return r[ORDER] ? ownKeys(r).map((k) => r[k]) : Object.values(r);
    return [];
  }

  function entriesOf(v) {
    if (v === null || v === undefined) return [];
    const r = raw(v);
    if (Array.isArray(r)) {
      const out = new Array(r.length);
      for (let i = 0; i < r.length; i++) out[i] = [i, r[i]];
      return out;
    }
    if (isPlainObject(r)) {
      return ownKeys(r).map((k) => [phpKey(k), r[k]]);
    }
    return [];
  }

  function fromEntries(entries, preserveKeys) {
    if (!preserveKeys) return entries.map(([, v]) => v);
    const isList = entries.every(([k], i) => k === i);
    if (isList) return entries.map(([, v]) => v);
    return orderedObject(entries);
  }

  /** PHP's array key for a value: true is 1, false 0, null '', a float its integer part, '10' the integer 10. */
  function castKey(k) {
    if (k === true) return 1;
    if (k === false) return 0;
    if (k === null || k === undefined) return '';
    if (typeof k === 'number') return Number.isFinite(k) ? Math.trunc(k) : 0;
    return phpKey(String(k));
  }

  function formatFloat(v) {
    if (Number.isNaN(v)) return 'NAN';
    if (v === Infinity) return 'INF';
    if (v === -Infinity) return '-INF';
    // A whole number is written as an int: JSON gives the browser the same number for PHP's 2 and 2.0. One no int
    // can be (-0, or past PHP_INT_MAX) is a float, written as PHP writes one.
    if (Number.isInteger(v) && Math.abs(v) < 9223372036854775808 && !Object.is(v, -0)) return String(v);
    if (Object.is(v, -0)) return '-0';
    // Other numbers as PHP writes a float (its precision setting, 14): 14 significant digits, so 0.1 + 0.2 is
    // "0.3", in exponent form below 0.0001 and from 1e14 on ("1.5E-7")
    const [mant, e] = v.toExponential(13).split('e');
    const exp = Number(e);
    if (exp >= -4 && exp < 14) return String(Number(mant + 'e' + exp));
    const digits = mant.replace(/\.?0+$/, '');
    return (digits.includes('.') ? digits : digits + '.0') + 'E' + (exp < 0 ? '-' : '+') + Math.abs(exp);
  }

  function utf8Length(s) {
    let n = 0;
    for (const ch of s) {
      const c = ch.codePointAt(0);
      n += c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
    }
    return n;
  }

  function toNumber(v, op) {
    if (typeof v === 'number') return v;
    if (v === null || v === undefined || v === false) return 0;
    if (v === true) return 1;
    if (typeof v === 'string') {
      if (NUMERIC_RE.test(v)) return Number(v.trim());
      const m = v.match(LEADING_NUMERIC_RE);
      if (m) return Number(m[0].trim());
      throw new TypeError('Unsupported operand types: non-numeric string "' + v + '"' + (op ? ' ' + op + ' number' : ''));
    }
    throw new TypeError('Unsupported operand types: ' + typeName(v) + (op ? ' ' + op + ' number' : ''));
  }

  const php = {
    // --- conversion and comparison (used by compiled operators)
    bool(v) {
      if (v === null || v === undefined || v === false) return false;
      if (v === true) return true;
      if (typeof v === 'number') return v !== 0;
      if (typeof v === 'string') return v !== '' && v !== '0';
      const r = raw(v);
      if (Array.isArray(r)) return r.length > 0;
      if (isPlainObject(r)) {
        for (const k in r) return true;
        return false;
      }
      return true;
    },
    strval(v) {
      if (typeof v === 'string') return v;
      if (v === null || v === undefined || v === false) return '';
      if (v === true) return '1';
      if (typeof v === 'number') return formatFloat(v);
      if (isArrayLike(v)) return 'Array';
      return String(v);
    },
    intval(v, base) {
      if (typeof v === 'number') return Number.isFinite(v) ? Math.trunc(v) : 0;
      if (typeof v === 'string') {
        const b = base === undefined ? 10 : base;
        let s = v.trim();
        if (b === 10) {
          const m = s.match(LEADING_NUMERIC_RE);
          return m ? Math.trunc(Number(m[0])) : 0;
        }
        // Prefixes as PHP reads them: 0x with base 16, 0b with base 2, and with base 0 those and a leading 0 (octal)
        let radix = b;
        if ((b === 0 || b === 16) && /^[+-]?0x/i.test(s)) { s = s.replace(/0x/i, ''); radix = 16; }
        else if ((b === 0 || b === 2) && /^[+-]?0b/i.test(s)) { s = s.replace(/0b/i, ''); radix = 2; }
        else if (b === 0) radix = /^[+-]?0/.test(s) ? 8 : 10;
        const n = parseInt(s, radix);
        return n || 0; // not NaN or -0
      }
      if (v === true) return 1;
      if (isArrayLike(v)) return php.bool(v) ? 1 : 0;
      return 0;
    },
    floatval(v) {
      if (typeof v === 'number') return v;
      if (typeof v === 'string') {
        const m = v.match(LEADING_NUMERIC_RE);
        return m ? Number(m[0].trim()) : 0;
      }
      return php.intval(v);
    },
    boolval(v) { return php.bool(v); },
    toArray(v) {
      if (v === null || v === undefined) return [];
      if (isArrayLike(v)) return v;
      return [v];
    },
    add(a, b) {
      if (typeof a === 'number' && typeof b === 'number') return a + b;
      if (isArrayLike(a) && isArrayLike(b)) {
        if (Array.isArray(a) && Array.isArray(b)) return a.length >= b.length ? a.slice() : a.concat(b.slice(a.length));
        const out = orderedObject(entriesOf(a));
        for (const [k, v] of entriesOf(b)) {
          if (!hasOwn(out, k)) setKey(out, k, v);
        }
        return out;
      }
      return toNumber(a, '+') + toNumber(b, '+');
    },
    eq(a, b) {
      if (a === undefined) a = null;
      if (b === undefined) b = null;
      if (a === b) return true;
      const ta = typeName(a);
      const tb = typeName(b);
      if (ta === 'null' && tb === 'string') return b === '';
      if (tb === 'null' && ta === 'string') return a === '';
      if (ta === 'bool' || tb === 'bool' || ta === 'null' || tb === 'null') return php.bool(a) === php.bool(b);
      const na = ta === 'int' || ta === 'float';
      const nb = tb === 'int' || tb === 'float';
      if (na && nb) return a === b;
      if (na && tb === 'string') return isNumericString(b) ? a === Number(b.trim()) : php.strval(a) === b;
      if (nb && ta === 'string') return isNumericString(a) ? b === Number(a.trim()) : php.strval(b) === a;
      if (ta === 'string' && tb === 'string') {
        return isNumericString(a) && isNumericString(b) ? Number(a.trim()) === Number(b.trim()) : false;
      }
      if (ta === 'array' && tb === 'array') {
        const ea = entriesOf(a);
        const eb = new Map(entriesOf(b).map(([k, v]) => [String(k), v]));
        if (ea.length !== eb.size) return false;
        return ea.every(([k, v]) => eb.has(String(k)) && php.eq(v, eb.get(String(k))));
      }
      return false;
    },
    same(a, b) {
      if (a === b) return true;
      if (a === undefined) a = null;
      if (b === undefined) b = null;
      if (a === b) return true;
      if (typeof a !== 'object' || typeof b !== 'object' || a === null || b === null) return false;
      if (isArrayLike(a) && isArrayLike(b)) {
        const ea = entriesOf(a);
        const eb = entriesOf(b);
        if (ea.length !== eb.length) return false;
        return ea.every(([k, v], i) => String(k) === String(eb[i][0]) && php.same(v, eb[i][1]));
      }
      return false;
    },
    cmp(a, b) {
      if (a === undefined) a = null;
      if (b === undefined) b = null;
      const sign = (x) => (x < 0 ? -1 : x > 0 ? 1 : 0);
      const ta = typeName(a);
      const tb = typeName(b);
      if (ta === 'null' && tb === 'string') return b === '' ? 0 : -1;
      if (tb === 'null' && ta === 'string') return a === '' ? 0 : 1;
      if (ta === 'bool' || tb === 'bool' || ta === 'null' || tb === 'null') return sign(Number(php.bool(a)) - Number(php.bool(b)));
      const na = ta === 'int' || ta === 'float';
      const nb = tb === 'int' || tb === 'float';
      if (na && nb) return sign(a - b);
      if (na && tb === 'string') return isNumericString(b) ? sign(a - Number(b.trim())) : (php.strval(a) < b ? -1 : php.strval(a) > b ? 1 : 0);
      if (nb && ta === 'string') return isNumericString(a) ? sign(Number(a.trim()) - b) : (a < php.strval(b) ? -1 : a > php.strval(b) ? 1 : 0);
      if (ta === 'string' && tb === 'string') {
        if (isNumericString(a) && isNumericString(b)) return sign(Number(a.trim()) - Number(b.trim()));
        return a < b ? -1 : a > b ? 1 : 0;
      }
      if (ta === 'array' && tb === 'array') {
        const ea = entriesOf(a);
        const eb = new Map(entriesOf(b).map(([k, v]) => [String(k), v]));
        if (ea.length !== eb.size) return sign(ea.length - eb.size);
        for (const [k, v] of ea) {
          if (!eb.has(String(k))) return 1;
          const c = php.cmp(v, eb.get(String(k)));
          if (c !== 0) return c;
        }
        return 0;
      }
      if (ta === 'array') return 1;
      if (tb === 'array') return -1;
      return 0;
    },
    elvis(a, fallback) { return php.bool(a) ? a : fallback(); },
    // $a[$k] in browser code: the array's own key only (see hasOwn), so $a['__proto__'] or $a['constructor'] is
    // null as in PHP, not one of JavaScript's objects. opt: inside isset() or ??, where a missing array is null
    at(o, k, opt) {
      if (o === null || o === undefined) return opt ? undefined : o[k]; // o[k] throws, as reading into null did
      if (typeof o !== 'object') return o[k]; // a string's characters
      if (typeof k !== 'string' && !Number.isInteger(k)) k = castKey(k); // $a[true], $a[1.5] and $a[null] read keys 1, 1 and ''
      return hasOwn(o, k) && !(k === 'length' && Array.isArray(o)) ? o[k] : undefined;
    },
    // PHP arrays are values: assigning one copies it, so changing the copy leaves the original alone
    copy(v) {
      if (v === null || typeof v !== 'object') return v;
      v = raw(v); // copy state's own objects, without wrapping each one in a proxy on the way
      if (Array.isArray(v)) {
        const len = v.length;
        const out = new Array(len);
        for (let i = 0; i < len; i++) {
          const x = v[i];
          out[i] = x !== null && typeof x === 'object' ? php.copy(x) : x;
        }
        return out;
      }
      if (isPlainObject(v)) {
        const out = {};
        const keys = ownKeys(v);
        if (v[ORDER]) hide(out, ORDER, new Map(keys.map((k) => [k, 1])));
        for (const k of keys) {
          const x = v[k];
          if (k === '__proto__') setKey(out, k, x !== null && typeof x === 'object' ? php.copy(x) : x);
          else out[k] = x !== null && typeof x === 'object' ? php.copy(x) : x;
        }
        if (v[NEXT] !== undefined) hide(out, NEXT, v[NEXT]);
        return out;
      }
      return v;
    },
    // $local[] = $value: in place when the array is a list (the compiler uses it only for a function's own variables)
    push(arr, value) {
      if (Array.isArray(arr)) {
        arr.push(value);
        return arr;
      }
      return php.append(arr, value);
    },
    append(arr, value) {
      if (arr === null || arr === undefined) return [value];
      const r = raw(arr);
      if (Array.isArray(r)) return r.concat([value]);
      if (isPlainObject(r)) {
        const out = php.copy(r);
        setKey(out, nextIndex(r), value);
        return out;
      }
      throw new TypeError('Cannot use [] on a value of type ' + typeName(arr));
    },
    // $a[k1][k2]... = value on a function's own array (onlyIfNull: ??=). A list takes a key at or below its
    // length; any other key (a string, or one past its end) turns it into a map, as PHP's arrays work. Returns the
    // array, which is a new object when the outermost list became a map.
    put(root, keys, value, onlyIfNull) {
      const set = (obj, i) => {
        if (obj === null || obj === undefined) obj = [];
        if (typeof obj !== 'object') throw new TypeError('Cannot use a scalar value as an array');
        // PHP's keys: true is 1, false is 0, null is '', 1.5 is 1
        const key = typeof keys[i] === 'string' || Number.isInteger(keys[i]) ? keys[i] : castKey(keys[i]);
        const last = i === keys.length - 1;
        const cur = hasOwn(obj, key) ? obj[key] : undefined;
        if (last && onlyIfNull && cur !== null && cur !== undefined) return obj;
        const v = last ? value : set(cur, i + 1);
        if (Array.isArray(obj)) {
          const k = typeof key === 'number' ? key : (INDEX.test(String(key)) ? Number(key) : -1);
          if (Number.isInteger(k) && k >= 0 && k <= obj.length) {
            obj[k] = v;
            return obj;
          }
          const map = { ...obj };
          setKey(map, key, v);
          return map;
        }
        setKey(obj, key, v);
        return obj;
      };
      return set(root, 0);
    },
    // The array without obj[key]: a map is changed in place (it may be state's), a list gives a new map
    unset(obj, key) {
      if (obj === null || typeof obj !== 'object') return obj;
      const r = raw(obj);
      const k = String(castKey(key));
      if (Array.isArray(r)) {
        if (!INDEX.test(k) || Number(k) >= r.length) return obj;
        // A map with the other keys, as in PHP: [2, 1] without key 0 is [1 => 1], not [null, 1]. Without its last
        // item too, as the key it gave out isn't given again: $a[] = ... next takes key 3 in [1, 2] left by [1, 2, 3].
        const out = {};
        r.forEach((v, i) => { if (i !== Number(k)) out[i] = v; });
        hide(out, NEXT, r.length);
        return out;
      }
      if (!hasOwn(r, k)) return obj;
      if (/^(0|-?[1-9]\d*)$/.test(k)) hide(r, NEXT, nextIndex(r));
      if (r !== obj) delete obj[k]; // through state's proxy, which re-renders
      else delKey(r, k);
      return obj;
    },
    /**
     * An array literal with keys: [[key, value], ...] in order, a null key meaning the next integer one (as
     * ['a', 'k' => 'b', 'c']). Keys are cast as PHP casts them; a later duplicate key keeps the first one's place.
     */
    lit(pairs) {
      const out = {};
      let next = 0;
      let anyInt = false;
      for (const [key, v] of pairs) {
        const k = key === null ? next : castKey(key);
        if (typeof k === 'number' && (!anyInt || k >= next)) next = k + 1; // after [-5 => 'a'] comes -4 (PHP 8.3)
        if (typeof k === 'number') anyInt = true;
        setKey(out, k, v);
      }
      // keys 0, 1, 2... in that order: a list
      return keysOf(out).every((k, j) => k === j) ? valuesOf(out) : out;
    },
    /** $a % $b as PHP computes it: on the integer parts of both (7.5 % 2 is 1), an error for % 0, never -0. */
    mod(a, b) {
      const x = php.intval(toNumber(a, '%'));
      const y = php.intval(toNumber(b, '%'));
      if (y === 0) {
        const e = new Error('Modulo by zero');
        e.name = 'DivisionByZeroError';
        throw e;
      }
      return (x % y) + 0;
    },
    /** $v++ and ++$v: the new value. A string that isn't a number counts on as PHP's does ('a9' to 'b0', 'Zz' to 'AAa'). */
    inc(v) {
      if (typeof v === 'number') return v + 1;
      if (v === null || v === undefined) return 1;
      if (typeof v !== 'string') return v; // (a bool doesn't change)
      if (v === '') return '1';
      if (NUMERIC_RE.test(v)) return toNumber(v) + 1;
      const out = v.split('');
      let i = out.length - 1;
      for (; i >= 0; i--) {
        const c = out[i];
        if (c === 'z') out[i] = 'a';
        else if (c === 'Z') out[i] = 'A';
        else if (c === '9') out[i] = '0';
        else {
          if (/[a-yA-Y0-8]/.test(c)) out[i] = String.fromCharCode(c.charCodeAt(0) + 1);
          return out.join(''); // (any other character ends it, unchanged)
        }
      }
      // Carried past the first character: one more of its kind in front
      const first = v.charAt(0);
      return (first === 'z' ? 'a' : first === 'Z' ? 'A' : '1') + out.join('');
    },
    /** $v-- and --$v: the new value (null and a string that isn't a number stay as they are, as in PHP). */
    dec(v) {
      if (typeof v === 'number') return v - 1;
      if (typeof v !== 'string') return v === undefined ? null : v;
      if (v === '') return -1;
      return NUMERIC_RE.test(v) ? toNumber(v) - 1 : v;
    },
    /** The value of $v++ (the first argument; the second did the increment). */
    post(old) {
      return old === undefined ? null : old;
    },
    /** ...$array inside an array literal: its pairs, with integer keys renumbered and string keys kept (PHP 8.1). */
    spread(arr) {
      if (!isArrayLike(arr)) throw new TypeError('Only arrays and Traversables can be unpacked');
      return entriesOf(arr).map(([k, v]) => [typeof k === 'number' ? null : k, v]);
    },
    entries: entriesOf,
    values: valuesOf,
    keys: keysOf,
    // For the other modules and languages' runtimes: maps in insertion order (see ORDER)
    ownKeys: (obj) => ownKeys(raw(obj)),
    // (through state's proxy, whose traps keep the order, so the change re-renders)
    setKey: (obj, key, value) => { if (raw(obj) !== obj) obj[key] = value; else setKey(obj, key, value); },
    delKey: (obj, key) => (raw(obj) !== obj ? delete obj[key] : delKey(obj, key)),
    object: orderedObject,
    nextIndex,
    castKey,
    json: toJson,
    parseJson,
    raise(error) { throw error; },
    unhandledMatch(v) {
      const err = new Error('Unhandled match case ' + JSON.stringify(v));
      err.name = 'UnhandledMatchError';
      throw err;
    },
  };

  // PHP functions (strlen, array_map, ...) aren't defined here: each page brings the ones its components call,
  // from runtime/php.js, by calling php.extend() before its components (see Lyn\Runtime\BrowserFunctions).
  // Functions already defined are kept, so pages, hot reloads and navigations can bring them again.
  php.extend = (factory) => {
    const defs = factory({ php, global, entriesOf, fromEntries, isArrayLike, isNumericString, isPlainObject, keysOf, raw, setKey, toNumber, typeName, utf8Length, valuesOf, ownKeys, delKey, orderedObject, nextIndex, castKey, toJson, parseJson, isIntNumber, ORDER, NEXT, hide });
    for (const name of Object.keys(defs)) if (!(name in php)) php[name] = defs[name];
  };

  // ---------------------------------------------------------------------------------------------
  // Reactive state

  /** Wraps state so any change, however deeply nested, schedules one re-render. */
  // Every proxy reactive() made: another island's (or a context's) proxy is used as it is, so changes made
  // through it notify its owner
  // (proxy => the raw object it wraps)
  const allProxies = new WeakMap();
  /** The object a state proxy wraps (anything else as it is): read it without the proxy's bookkeeping. */
  const raw = (v) => (v !== null && typeof v === 'object' && allProxies.get(v)) || v;

  // When state objects last changed, so a list can keep the rows whose item didn't (see blocks.js): each change
  // ticks the clock and stamps the object written and the ones it was reached through, and their proxies (markup
  // reads shared state through them), so a list asks once per row (object => tick)
  let clock = 0;
  const stamps = new WeakMap();
  const parentOf = new WeakMap(); // raw object => the raw object it was last read from
  function stamp(obj, proxies) {
    clock++;
    for (let o = obj; o !== undefined && stamps.get(o) !== clock; o = parentOf.get(o)) {
      stamps.set(o, clock);
      const proxy = proxies.get(o); // (each object on the way has one: it was reached through it)
      if (proxy !== undefined) stamps.set(proxy, clock);
    }
  }
  /** The clock's tick, and whether obj (a state object or its proxy) changed after the given tick. */
  const writes = {
    now: () => clock,
    since: (obj, tick) => stamps.get(obj) > tick
  };

  // A PHP array is a list or a map; JSON gives the browser an Array for a list (and for []), so the first
  // non-numeric key turns it into an object, as PHP's $a['name'] = ... on a list would keep both
  const INDEX = /^(0|[1-9][0-9]*)$/;

  /**
   * @param onRoot called with the replacement when target itself turns from a list into an object
   */
  function reactive(target, onChange, onRoot) {
    const proxies = new WeakMap();
    const raws = new WeakMap();
    const parents = new WeakMap(); // raw list => { obj: raw parent, key }
    const wrap = (obj) => {
      if (obj === null || typeof obj !== 'object' || raws.has(obj) || allProxies.has(obj)) return obj;
      if (!Array.isArray(obj) && !isPlainObject(obj)) return obj; // leave DOM nodes, dates and the like alone
      let proxy = proxies.get(obj);
      if (proxy) return proxy;
      proxy = new Proxy(obj, {
        get(t, key) {
          // Only the array's own keys (see hasOwn): never Object.prototype, or a function to reach it through
          if ((key === '__proto__' || key === 'constructor' || key === 'prototype') && !hasOwn(t, key)) return undefined;
          const value = t[key];
          if (value === null || typeof value !== 'object') return value;
          if (Array.isArray(value) && typeof key === 'string') parents.set(value, { obj: t, key });
          parentOf.set(value, t);
          return wrap(value);
        },
        set(t, key, value) {
          const rawValue = typeof value === 'object' && value !== null ? (raws.get(value) || value) : value;
          if (Array.isArray(t) && typeof key === 'string' && key !== 'length' && !INDEX.test(key)) {
            const map = { ...t };
            setKey(map, key, rawValue);
            const parent = parents.get(t);
            if (parent) {
              parent.obj[parent.key] = map;
              stamp(parent.obj, proxies);
              onChange();
              return true;
            }
            if (t === target && onRoot) {
              onRoot(map);
              return true;
            }
          }
          if (hasOwn(t, key) && t[key] === rawValue && key !== 'length') return true;
          setKey(t, key, rawValue);
          stamp(t, proxies);
          onChange();
          return true;
        },
        deleteProperty(t, key) {
          if (!Object.prototype.hasOwnProperty.call(t, key)) return true;
          const ok = Array.isArray(t) ? Reflect.deleteProperty(t, key) : delKey(t, key);
          stamp(t, proxies);
          onChange();
          return ok;
        }
      });
      proxies.set(obj, proxy);
      raws.set(proxy, obj);
      allProxies.set(proxy, obj);
      return proxy;
    };
    return wrap(target);
  }

  // ---------------------------------------------------------------------------------------------
  // Islands

  /** What a text binding shows, as the server writes it (Html::text): nothing for a bool, an array's values. */
  const NUMBER = /^\s*[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?\s*$/;

  /**
   * Whether hydration keeps the server's text a where the browser would write b: the same text or number written
   * another way, or any text with lyn.keepServerText set. As runtime/blocks.js decides it for text in blocks (see
   * sameNumber() there).
   */
  function keepsServerText(a, b) {
    if (a === b || lyn.keepServerText === true) return true;
    if (!NUMBER.test(a) || !NUMBER.test(b)) return false;
    const x = Number(a);
    const y = Number(b);
    if (x === y || php.strval(x) === b) return true;
    if (!(Math.abs(y) > Number.MAX_SAFE_INTEGER)) return false;
    const digits = a.trim().split(/[eE]/)[0].replace(/[-+.]/g, '').replace(/^0+/, '').length;
    return digits >= 15 && digits <= 100 && Number(y.toPrecision(digits)) === x;
  }

  function textOf(v) {
    if (typeof v === 'boolean') return '';
    return v !== null && typeof v === 'object' && isArrayLike(v) ? valuesOf(v).map(textOf).join('') : php.strval(v);
  }

  /**
   * el.closest(selector) and node.parentElement as the browser defines them. A <form> answers el.closest or
   * el.parentElement with the control of that name, so <form><input name="closest"></form> in html={...} content
   * would otherwise throw here, or send a walk up the tree round in circles.
   */
  const nativeClosest = global.Element && global.Element.prototype.closest;
  const nativeParent = global.Node && (Object.getOwnPropertyDescriptor(global.Node.prototype, 'parentElement') || {}).get;

  const closestOf = (el, selector) => (nativeClosest ? nativeClosest.call(el, selector) : el.closest(selector));
  const parentElementOf = (node) => (nativeParent ? nativeParent.call(node) : node.parentElement);

  /**
   * Whether node is inside html={...} content. Island markers there (data-pe-id, data-pe-e, data-pe-h, comments) came
   * with that HTML, which sanitizers keep, not from Lyn: taken for real ones, they would hydrate a component or attach
   * a handler wherever the HTML's author put them.
   */
  function inHtml(node) {
    const parent = parentElementOf(node);
    return !!parent && closestOf(parent, '[data-pe-html]') !== null;
  }

  function findStateScript(id) {
    const sel = 'script[type="application/json"][data-pe-state="' + escCss(id) + '"]';
    return document.querySelector(sel);
  }

  function hydrateIsland(rootEl, def, compName) {
    if (rootEl.__peHydrated) {
      return;
    }
    rootEl.__peHydrated = true;

    const id = rootEl.getAttribute('data-pe-id');
    const stateScript = findStateScript(id);
    let initial = { state: {}, props: {} };
    if (stateScript) {
      try {
        initial = parseJson(stateScript.textContent);
      } catch (err) {
        report(err, compName, 'reading the server state (the island stays static)');
        return;
      }
    }

    const props = { ...(initial.props || {}) };
    // Results of server functions its markup calls, as the server rendered them (see the server module)
    if (initial.calls) {
      const server = need('server', compName);
      if (server) server.seed(initial.calls);
    }
    let scheduled = false;
    const schedule = () => {
      if (scheduled) return;
      scheduled = true;
      queueMicrotask(() => {
        scheduled = false;
        update();
      });
    };
    const target = { ...(initial.state || {}) };
    const shared = def.context ? need('context', compName) : null;
    if (shared) shared.bind(target, def.context, rootEl, schedule);
    const state = reactive(target, schedule);
    rootEl.__peState = state;
    if (initial.live) {
      const liveMod = need('live', compName);
      if (liveMod) liveMod.bind(state, initial.live, rootEl);
    }
    const callCtrl = def.calls ? (() => {
      const callMod = need('call', compName);
      return callMod ? callMod.bind(state, target, props, def.calls, rootEl, compName) : null;
    })() : null;

    // Elements owned by this island (not by nested islands)
    const elementsById = new Map();
    if (rootEl.hasAttribute('data-pe-e')) {
      elementsById.set(rootEl.getAttribute('data-pe-e'), rootEl);
    }
    rootEl.querySelectorAll('[data-pe-e]').forEach((el) => {
      if (!inHtml(el) && closestOf(el, '[data-pe-id]') === rootEl) {
        elementsById.set(el.getAttribute('data-pe-e'), el);
      }
    });

    const mounts = [];
    for (const ev of def.events || []) {
      const target = elementsById.get(String(ev.el));
      if (!target) continue;
      if (ev.event === 'mount') {
        mounts.push([target, (el) => runHandler(ev.fn, [state, props, el], compName, 'onMount')]);
      } else {
        target.addEventListener(ev.event, (e) => runHandler(ev.fn, [state, props, e], compName, ev.event + ' handler'));
      }
    }

    // Handlers this island passed to child components as props: the children mark the elements they
    // attach to with data-pe-h="<island id>:<handler id>:<event>"
    if (def.handlers) {
      const marked = Array.from(rootEl.querySelectorAll('[data-pe-h]')).filter((el) => !inHtml(el));
      if (rootEl.hasAttribute('data-pe-h')) marked.push(rootEl);
      for (const el of marked) {
        for (const token of el.getAttribute('data-pe-h').split(/\s+/)) {
          const parts = token.split(':');
          if (parts.length !== 3 || parts[0] !== id) continue;
          // The compiler gives def.handlers every handler id this island's markup marks elements with
          const fn = def.handlers[parts[1]];
          el.addEventListener(parts[2], (e) => runHandler(fn, [state, props, e], compName, parts[2] + ' handler'));
        }
      }
    }

    // Comment markers owned by this island
    const textSlots = new Map();
    const blockStarts = new Map();
    const blockSlots = new Map();

    const walker = document.createTreeWalker(rootEl, NodeFilter.SHOW_COMMENT);
    let comment;
    while ((comment = walker.nextNode())) {
      const parentEl = parentElementOf(comment);
      if (parentEl && (inHtml(comment) || closestOf(parentEl, '[data-pe-id]') !== rootEl)) {
        continue;
      }
      const text = comment.nodeValue;
      if (text.startsWith('pe:t:')) {
        const slotId = text.slice(5);
        let next = comment.nextSibling;
        if (!next || next.nodeType !== Node.TEXT_NODE) {
          const tn = document.createTextNode('');
          comment.parentNode.insertBefore(tn, next);
          next = tn;
        }
        textSlots.set(slotId, next);
      } else if (text.startsWith('pe:b:')) {
        blockStarts.set(text.slice(5), comment);
      } else if (text.startsWith('/pe:b:')) {
        const slotId = text.slice(6);
        const start = blockStarts.get(slotId);
        if (start) {
          blockSlots.set(slotId, { start, end: comment });
        }
      }
    }

    // The text each binding last computed: an update writes a binding's node only when that text changes, so the
    // text the server wrote that hydration keeps (see keepsServerText) stays until the binding's value changes
    const shownTexts = new Map();

    /** On hydration: the bindings whose server text is kept. Others (a page out of date) are written on the next update. */
    function seedTexts() {
      if (!def.texts) return;
      for (const [slotId, fn] of Object.entries(def.texts)) {
        const node = textSlots.get(slotId);
        if (!node) continue;
        try {
          const str = textOf(fn(state, props));
          if (keepsServerText(node.nodeValue, str)) shownTexts.set(slotId, str);
        } catch (err) {
          // (reported when it updates)
        }
      }
    }

    function updateTexts() {
      if (!def.texts) return;
      for (const [slotId, fn] of Object.entries(def.texts)) {
        const node = textSlots.get(slotId);
        if (!node) continue;
        try {
          const str = textOf(fn(state, props));
          if (shownTexts.get(slotId) !== str) {
            if (node.nodeValue !== str) node.nodeValue = str;
            shownTexts.set(slotId, str);
          }
        } catch (err) {
          report(err, compName, 'updating text binding ' + slotId);
        }
      }
    }

    function updateAttrs() {
      if (!def.attrs) return;
      for (const item of def.attrs) {
        const el = elementsById.get(String(item.el));
        if (!el) continue;
        try {
          applyAttr(el, item.attr, item.fn(state, props));
        } catch (err) {
          report(err, compName, 'updating attribute ' + item.attr);
        }
      }
    }

    const blocks = def.blocks && Object.keys(def.blocks).length > 0 ? need('blocks', compName) : null;
    function updateBlocks() {
      return blocks ? blocks.update(def.blocks, blockSlots, state, props, compName, target) : false;
    }

    const pageSlots = (def.page || []).map(() => ({ nodes: [] }));
    function updatePage() {
      if (!def.page) return;
      for (let i = 0; i < def.page.length; i++) {
        const item = def.page[i];
        const slot = pageSlots[i];
        try {
          const val = item.fn(state, props);
          if (item.kind === 'title') {
            if (val !== null && val !== undefined && val !== false) {
              if (slot.saved === undefined) slot.saved = document.title;
              const next = php.strval(val);
              if (document.title !== next) document.title = next;
            } else if (slot.saved !== undefined) {
              document.title = slot.saved;
              slot.saved = undefined;
            }
          } else if (item.kind === 'head') {
            applyHead(val, slot);
          } else if (item.kind === 'redirect') {
            if (val !== null && val !== undefined && val !== false && val !== '') {
              const dest = php.strval(val);
              if (slot.last !== dest) {
                slot.last = dest;
                lyn.navigate(dest, { replace: true, sameOrigin: true });
              }
            } else {
              slot.last = undefined;
            }
          }
        } catch (err) {
          report(err, compName, 'updating Page::' + item.kind);
        }
      }
    }

    // While it renders, the island is lyn.rendering: a server function its markup calls updates it when its
    // value arrives (see the server module)
    const renderer = { update: schedule, name: compName };
    function rendering(fn) {
      const prev = lyn.rendering;
      lyn.rendering = renderer;
      try {
        return fn();
      } finally {
        lyn.rendering = prev;
      }
    }

    function update() {
      let blocksChanged = false;
      try {
        blocksChanged = rendering(() => {
          updateTexts();
          updatePage();
          updateAttrs();
          return updateBlocks();
        });
      } catch (err) {
        report(err, compName, 'updating');
      }
      if (blocksChanged) hydrateAll();
    }

    rootEl.__peUpdate = update;

    // Blocks are rendered by the browser on mount so their elements get event handlers
    rendering(() => {
      seedTexts();
      return updateBlocks();
    });
    if (def.page) {
      for (let i = 0; i < def.page.length; i++) {
        if (def.page[i].kind === 'head') {
          try {
            seedHead(def.page[i].fn(state, props), pageSlots[i]);
          } catch (err) {
            report(err, compName, 'seeding Page::head');
          }
        }
      }
    }
    if (def.nav && typeof document.addEventListener === 'function') {
      const onNav = () => schedule();
      document.addEventListener('lyn:navigated', onNav);
      mounts.push([rootEl, () => () => document.removeEventListener('lyn:navigated', onNav), 'nav']);
    }
    if (callCtrl) {
      mounts.push([rootEl, () => { callCtrl.start(); return callCtrl.stop; }, 'call']);
    }
    for (const [el, fn, key] of mounts) mount(el, fn, key);
  }

  /**
   * Hydrates every island on the page that has its component registered and isn't hydrated yet. Each one on its
   * own: one that throws is reported with its component's name and stays as the server rendered it, and the
   * others still hydrate.
   */
  function hydrateAll() {
    const roots = document.querySelectorAll('[data-pe-id]');
    roots.forEach((root) => {
      if (inHtml(root)) return;
      const compName = root.getAttribute('data-pe-comp');
      if (compName && registry.has(compName)) {
        try {
          hydrateIsland(root, registry.get(compName), compName);
        } catch (err) {
          report(err, compName, 'hydrating');
        }
      }
    });
  }

  /** A module an island needs; a missing one means the page left out code it uses, so say which. */
  function need(name, compName) {
    if (!modules[name]) report(new Error('the "' + name + '" runtime module is not on the page'), compName, 'hydrating');
    return modules[name] || null;
  }

  /** Runs fn once the document is parsed (now, if it already is). */
  function whenReady(fn) {
    if (typeof document !== 'undefined' && document.readyState === 'loading' && typeof document.addEventListener === 'function') {
      document.addEventListener('DOMContentLoaded', fn);
    } else if (typeof document !== 'undefined') {
      fn();
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Server functions: where calls go (the server module makes them; navigation leaves this URL alone)

  /**
   * href as a URL navigate() may go to, or null (reported): one a link could go to (see safeUrl), or this page's own
   * scheme on its origin. A javascript: URL would run as script on the page, and a handler that calls
   * Page::redirect($next) with ?next= from a link someone sent is how one gets there. With sameOrigin (what
   * Page::redirect() asks for unless external: true), only this page's origin: no open redirect either.
   */
  function pageUrl(href, sameOrigin) {
    const here = new URL(global.location.href);
    const url = new URL(href, here.href);
    if (sameOrigin && url.origin !== here.origin) {
      report(new Error('Page::redirect() to another site (' + url.origin + '): pass external: true when that is meant'), null, 'navigate()');
      return null;
    }
    if (safeUrl(url.href) === url.href || (url.protocol === here.protocol && url.origin === here.origin)) return url;
    report(new Error('a ' + url.protocol + ' URL is not a page to go to'), null, 'navigate()');
    return null;
  }

  function rpcUrl() {
    if (lyn.rpcUrl) return lyn.rpcUrl;
    if (typeof document !== 'undefined' && typeof document.querySelector === 'function') {
      const meta = document.querySelector('meta[name="lyn-rpc"]');
      if (meta && meta.getAttribute('content')) return meta.getAttribute('content');
    }
    return '/_lyn/rpc';
  }

  const lyn = {
    /** Overrides the RPC endpoint (default: <meta name="lyn-rpc">, then /_lyn/rpc). */
    rpcUrl: null,
    // The island whose markup is being rendered: { update, name }
    rendering: null,
    register(name, def) {
      if (def === null || typeof def !== 'object') {
        report(new TypeError('its browser code is not a component definition'), name, 'registering');
        return;
      }
      registry.set(name, def);
      if (document.readyState !== 'loading') {
        hydrateAll();
      }
    },
    /**
     * Runs fn, the browser code of one component (its helpers and its register() call), so that an exception in it
     * is reported with the component's name instead of stopping the code of the components after it.
     */
    guard(name, fn) {
      try {
        fn();
      } catch (err) {
        report(err, name, 'registering');
      }
    },
    /** Reports an error as the runtime does (console.error and a "lyn:error" event). */
    report,
    hydrateAll,
    /** Runs the onMount cleanups of root and the elements inside it, before root leaves the page. */
    unmount,
    /**
     * Adds a module: factory gets the runtime's internals and returns what other modules may use. A module
     * already added is kept, so pages, hot reloads and navigations can bring it again.
     */
    extend(name, factory) {
      if (modules[name]) return;
      // A module that fails to load is reported, and left out: the islands that need it say so (see need())
      try {
        modules[name] = factory({ global, lyn, php, modules, report, runHandler, applyAttr, isPlainObject, reactive, raw, writes, hydrateAll, rpcUrl, pageUrl, whenReady, mount, unmount, inHtml, closestOf, parentElementOf }) || {};
      } catch (err) {
        report(err, null, 'loading the "' + name + '" runtime module');
      }
    },
    // Shows another page of the app: a normal page load, done in place by the nav module on 'spa' pages.
    // With { shallow: true } on the same origin, updates the URL via the History API without loading.
    navigate(href, options) {
      const opts = options || {};
      const here = new URL(global.location.href);
      const url = pageUrl(href, opts.sameOrigin);
      if (!url) return;
      if (opts.shallow && !opts.reload && url.origin === here.origin && global.history) {
        const state = Object.assign({}, global.history.state || {}, { lyn: true, shallow: true });
        if (opts.replace) global.history.replaceState(state, '', url.href);
        else global.history.pushState(state, '', url.href);
        if (opts.title != null) document.title = String(opts.title);
        if (typeof document.dispatchEvent === 'function' && typeof global.CustomEvent === 'function') {
          document.dispatchEvent(new global.CustomEvent('lyn:navigated', { detail: { url: url.href, status: 200, shallow: true } }));
        }
        return;
      }
      if (opts.replace) global.location.replace(url.href); else global.location.assign(url.href);
    },
    /** Updates or appends <head> elements (used by Page::head() inside event handlers). */
    head(html) {
      applyHead(html, null);
    },
    // 'push' or 'poll' with the hmr module: how this page hears about changes (null when hot reloading is off)
    hmrMode: () => null,
    // How fetched pages are parsed; replaceable for tests
    parseHtml(html) {
      return new DOMParser().parseFromString(html, 'text/html');
    },
    evalScript: null,
    // How navigation loads a script file the new page has and this one doesn't (a runtime module), as
    // loadScript(src) returning a promise; replaceable for tests (null: a <script src> element)
    loadScript: null,
    // Hydration keeps all the text the server wrote until its value changes (not only numbers written another
    // way): for a server whose formatting the browser can't always match; set before the components' code runs
    keepServerText: false
  };

  global.__lyn = lyn;
  global.__pe = Object.assign(global.__pe || {}, { php, rust: php, fn: (global.__pe && global.__pe.fn) || {} });

  whenReady(hydrateAll);
})(typeof window !== 'undefined' ? window : globalThis);
