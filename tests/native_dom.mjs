// A page of an app, without a browser: its HTML as a tree, and the JavaScript the compiler wrote for it run on the
// island's state. `show(state)` is what the browser would show; the real runtime (runtime/dist/lyn.js) brings the
// helpers that code calls.
import { readFileSync } from 'node:fs';
import vm from 'node:vm';

const lynJs = readFileSync(new URL('../runtime/dist/lyn.js', import.meta.url), 'utf8');
const VOID = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
const BOOLS = new Set(['disabled', 'checked', 'selected', 'readonly', 'required', 'multiple', 'hidden', 'open', 'autofocus', 'novalidate']);
const decode = (s) => s.replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&#39;/g, "'").replace(/&amp;/g, '&');

function parse(html) {
  const root = { tag: '#root', attrs: {}, kids: [] };
  const open = [root];
  let i = 0;
  const top = () => open[open.length - 1];
  while (i < html.length) {
    if (html.startsWith('<!--', i)) {
      const e = html.indexOf('-->', i);
      top().kids.push({ comment: html.slice(i + 4, e) });
      i = e + 3;
    } else if (html.startsWith('</', i)) {
      const e = html.indexOf('>', i);
      open.pop();
      i = e + 1;
    } else if (html[i] === '<' && /[a-z!]/i.test(html[i + 1])) {
      const m = /^<([a-z!][\w-]*)((?:\s+[^\s=>/]+(?:="[^"]*")?)*)\s*\/?>/i.exec(html.slice(i));
      const el = { tag: m[1], attrs: {}, kids: [] };
      for (const a of m[2].matchAll(/([^\s=]+)(?:="([^"]*)")?/g)) el.attrs[a[1]] = a[2] === undefined ? '' : decode(a[2]);
      top().kids.push(el);
      i += m[0].length;
      if (el.tag === 'script' || el.tag === 'style') {
        const e = html.indexOf('</' + el.tag, i);
        el.code = html.slice(i, e);
        i = html.indexOf('>', e) + 1;
      } else if (!VOID.has(el.tag) && el.tag[0] !== '!') {
        open.push(el);
      }
    } else {
      let e = html.indexOf('<', i + 1);
      if (e < 0) e = html.length;
      top().kids.push({ text: decode(html.slice(i, e)) });
      i = e;
    }
  }
  return root;
}

const walk = (n, f) => { f(n); for (const k of n.kids || []) walk(k, f); };

export class Page {
  constructor(html, rpc, fetchFrom) {
    this.html = html;
    this.root = parse(html);
    this.defs = {};
    this.islands = [];
    const server = { callServer: async (fn, args) => rpc(fn, args) };
    const sandbox = { console, queueMicrotask, setTimeout, URL, URLSearchParams, AbortController, fetch: fetchFrom, location: { pathname: '/', search: '', href: 'http://x/' } };
    sandbox.window = sandbox;
    vm.createContext(sandbox);
    vm.runInContext(lynJs, sandbox);
    Object.assign(sandbox.__lyn, server);
    const add = sandbox.__lyn.extend;
    // (markup as plain objects: the blocks module needs a document)
    sandbox.__pe.h = (tag, attrs, ...kids) => ({ tag, attrs: attrs || {}, kids: flat(kids) });
    sandbox.__pe.frag = (...kids) => flat(kids);
    const flat = (v) => (Array.isArray(v) ? v.flatMap(flat) : v === null || v === undefined || typeof v === 'boolean' ? [] : typeof v === 'object' && v.tag ? [v] : [{ text: sandbox.__pe.php.strval(v) }]);
    this.flat = flat;
    const factories = {};
    sandbox.__lyn.extend = (name, f) => { factories[name] = factories[name] || f; };
    sandbox.__lyn.register = (name, def) => { this.defs[name] = def; };
    this.sandbox = sandbox;
    walk(this.root, (n) => { if (n.tag === 'script' && 'data-lyn-components' in n.attrs) vm.runInContext(n.code, sandbox); });
    sandbox.__lyn.extend = add;
    this.starts = [];
    walk(this.root, (n) => {
      if (n.tag === 'script' && n.attrs['data-pe-state']) {
        const data = JSON.parse(n.code);
        let el;
        walk(this.root, (x) => { if (x.attrs && x.attrs['data-pe-id'] === n.attrs['data-pe-state']) el = x; });
        const isl = { el, state: data.state, props: data.props, def: this.defs[el.attrs['data-pe-comp']] };
        this.islands.push(isl);
        if (isl.def && isl.def.calls) {
          const call = factories.call({ php: sandbox.__pe.php, report: () => {} });
          this.starts.push(call.bind(isl.state, isl.state, isl.props, isl.def.calls, null, '').start);
        }
      }
    });
  }

  /** Makes the requests a page makes when it is loaded. */
  start() {
    for (const f of this.starts) f();
  }

  /** What an element with these attributes' new values looks like. */
  attr(name, v) {
    const php = this.sandbox.__pe.php;
    if (v === null || v === undefined || v === false) return null;
    if (BOOLS.has(name)) return php.bool(v) ? '' : null;
    if (v === true) return '';
    if (name === 'style' && typeof v === 'object') return Object.entries(v).filter(([, x]) => x !== null && x !== false).map(([k, x]) => k + ':' + php.strval(x)).join(';');
    if (typeof v === 'object') return Object.entries(v).filter(([, x]) => php.bool(x)).map(([k]) => k).join(' ');
    return php.strval(v);
  }

  /** The tree as the browser would have it: with each island's code run on its state. */
  tree() {
    const islandOf = new Map(this.islands.map((i) => [i.el, i]));
    const go = (n, isl) => {
      if (n.kids === undefined) return n;
      isl = islandOf.get(n) || isl;
      const def = isl && isl.def;
      const out = { tag: n.tag, attrs: { ...n.attrs }, kids: [], on: {}, isl };
      const id = n.attrs && n.attrs['data-pe-e'];
      if (def && id !== undefined) {
        for (const a of def.attrs || []) if (String(a.el) === id) out.attrs[a.attr] = this.attr(a.attr, a.fn(isl.state, isl.props));
        for (const e of def.events || []) if (String(e.el) === id) out.on[e.event] = e.fn;
      }
      for (let i = 0; i < n.kids.length; i++) {
        const k = n.kids[i];
        const m = k.comment !== undefined && def && /^pe:([tb]):(\d+)$/.exec(k.comment);
        if (m && m[1] === 't' && def.texts && def.texts[m[2]]) {
          out.kids.push(...this.flat(def.texts[m[2]](isl.state, isl.props)));
          if (n.kids[i + 1] && n.kids[i + 1].text !== undefined) i++;
        } else if (m && m[1] === 'b') {
          const end = n.kids.findIndex((x, j) => j > i && x.comment === '/pe:b:' + m[2]);
          out.kids.push(...this.flat(def.blocks[m[2]](isl.state, isl.props)).map((v) => vnode(v, isl)));
          i = end;
        } else {
          out.kids.push(go(k, isl));
        }
      }
      return out;
    };
    const vnode = (v, isl) => {
      if (v.text !== undefined) return v;
      const out = { tag: v.tag, attrs: {}, kids: v.kids.map((k) => vnode(k, isl)), on: {}, isl };
      for (const [k, x] of Object.entries(v.attrs)) {
        if (typeof x === 'function') out.on[k.slice(2).toLowerCase()] = x;
        else if (k !== 'key') out.attrs[k] = this.attr(k, x);
      }
      return out;
    };
    return go(this.root, null);
  }

  find(id, root = this.tree()) {
    let el = null;
    walk(root, (n) => { if (n.attrs && n.attrs.id === id) el = el || n; });
    return el;
  }

  text(id) {
    if (id === 'title') return this.title();
    const el = this.find(id);
    if (!el) return null;
    let s = '';
    walk(el, (n) => { if (n.text !== undefined) s += n.text; });
    return s;
  }

  title() {
    for (const i of this.islands) {
      for (const p of (i.def && i.def.page) || []) if (p.kind === 'title') return p.fn(i.state, i.props) ?? '';
    }
    return /<title>([^<]*)/.exec(this.html)[1];
  }

  /** Clicks an element (or types in it: ['id', 'text']). */
  async act(what) {
    const [id, value] = Array.isArray(what) ? what : [what];
    const el = this.find(id);
    if (!el) throw new Error('there is no #' + id);
    const fn = el.on[value === undefined ? 'click' : 'input'];
    if (!fn) throw new Error('#' + id + ' has no handler');
    const before = JSON.stringify(el.isl.state);
    await fn(el.isl.state, el.isl.props, { target: { value }, preventDefault() {} });
    // A context is one value for every island that names it
    for (const [name, key] of Object.entries(el.isl.def.context || {})) {
      if (JSON.stringify(el.isl.state) !== before) {
        for (const o of this.islands) for (const [n, k] of Object.entries((o.def && o.def.context) || {})) if (k === key) o.state[n] = el.isl.state[name];
      }
    }
  }
}

/** A tree as text to compare: no markers, no ids of Lyn's, texts next to each other as one. */
export function plain(n) {
  const go = (n) => {
    if (n.comment !== undefined || n.tag === 'script') return '';
    if (n.text !== undefined) return n.text.replace(/[<&]/g, (c) => (c === '<' ? '&lt;' : '&amp;'));
    const attrs = Object.entries(n.attrs).filter(([k, v]) => v !== null && !k.startsWith('data-pe-') && !(k === 'class' && v === '')).map(([k, v]) => ` ${k}="${v}"`).sort().join('');
    return `<${n.tag}${attrs}>${n.kids.map(go).join('')}</${n.tag}>`;
  };
  return go(n);
}

export { parse, walk };
