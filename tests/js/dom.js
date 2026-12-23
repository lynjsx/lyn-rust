// A small browser for the tests of the shared pages (src/Dev/ui): enough of the DOM to run them, click, type and read
// what they show. No package is needed, so every CI job runs them.
//
//   const page = open(html, { fetch, globals }); await page.idle(); page.click('#x'); page.text('main')
'use strict';
const vm = require('node:vm');

const VOID = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
const RAW = new Set(['script', 'style', 'textarea', 'title']);
const NAMED = { amp: '&', lt: '<', gt: '>', quot: '"', apos: "'", nbsp: '\u00a0', mdash: '—', ndash: '–', hellip: '…', rarr: '→', larr: '←', middot: '·', copy: '©' };
const decode = s => s.replace(/&(?:#x([0-9a-f]+)|#(\d+)|([a-z]+));/gi, (m, hex, dec, name) =>
  hex ? String.fromCodePoint(parseInt(hex, 16)) : dec ? String.fromCodePoint(+dec) : (NAMED[name] ?? m));

class Event {
  constructor(type, init = {}) { Object.assign(this, { type, bubbles: true, defaultPrevented: false, stopped: false }, init); }
  preventDefault() { this.defaultPrevented = true; }
  stopPropagation() { this.stopped = true; }
}

class Node {
  constructor(doc) { this.ownerDocument = doc; this.parentNode = null; this.childNodes = []; this.listeners = {}; }
  get isConnected() { return this.ownerDocument.contains(this); }
  get parentElement() { return this.parentNode instanceof Element ? this.parentNode : null; }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  contains(other) { for (let n = other; n; n = n.parentNode) if (n === this) return true; return false; }
  remove() {
    const active = this.ownerDocument.activeElement;
    if (this.parentNode) this.parentNode.childNodes = this.parentNode.childNodes.filter(c => c !== this);
    this.parentNode = null;
    if (active && this.contains(active)) this.ownerDocument.focused = null;
  }
  replaceWith(other) {
    other.remove();
    const all = this.parentNode.childNodes;
    all[all.indexOf(this)] = other;
    other.parentNode = this.parentNode;
    this.parentNode = null;
  }
  appendChild(child) { child.remove(); child.parentNode = this; this.childNodes.push(child); return child; }
  dispatchEvent(ev) {
    ev.target ||= this;
    for (let n = this; n && !ev.stopped; n = ev.bubbles ? n.parentNode : null) {
      ev.currentTarget = n;
      const inline = n instanceof Element && n.getAttribute('on' + ev.type);
      if (typeof n['on' + ev.type] === 'function') n['on' + ev.type](ev);
      else if (inline) this.ownerDocument.window.run(`(function (event) {${inline}\n})`).call(n, ev);
      for (const fn of n.listeners[ev.type] || []) fn.call(n, ev);
    }
    if (ev.bubbles && !ev.stopped) for (const fn of this.ownerDocument.window.listeners[ev.type] || []) fn(ev);
    return !ev.defaultPrevented;
  }
}
class Text extends Node {
  constructor(doc, data) { super(doc); this.data = data; }
  get textContent() { return this.data; }
  get outerHTML() { return RAW.has(this.parentNode.tag) ? this.data : this.data.replace(/[&<>]/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;' }[c])); }
}

class Element extends Node {
  constructor(doc, tag) { super(doc); this.tag = tag; this.attrs = new Map(); this.props = {}; this.style = {}; }
  get tagName() { return this.tag.toUpperCase(); }
  get localName() { return this.tag; }
  getAttributeNames() { return [...this.attrs.keys()]; }
  getAttribute(name) { return this.attrs.has(name) ? this.attrs.get(name) : null; }
  setAttribute(name, value) { this.attrs.set(name, String(value)); }
  removeAttribute(name) { this.attrs.delete(name); }
  hasAttribute(name) { return this.attrs.has(name); }
  get children() { return this.childNodes.filter(c => c instanceof Element); }
  get dataset() {
    const names = el => [...el.attrs.keys()].filter(k => k.startsWith('data-')).map(k => k.slice(5).replace(/-([a-z])/g, (m, c) => c.toUpperCase()));
    return new Proxy(this, {
      ownKeys: el => [...new Set([...names(el), ...Reflect.ownKeys(el)])],
      getOwnPropertyDescriptor: (el, key) => names(el).includes(key) ? { value: el.getAttribute('data-' + key.replace(/[A-Z]/g, c => '-' + c.toLowerCase())), enumerable: true, configurable: true } : { ...Reflect.getOwnPropertyDescriptor(el, key), enumerable: false },
      get: (el, key) => el.getAttribute('data-' + String(key).replace(/[A-Z]/g, c => '-' + c.toLowerCase())) ?? undefined,
      set: (el, key, value) => { el.setAttribute('data-' + key.replace(/[A-Z]/g, c => '-' + c.toLowerCase()), value); return true; },
      deleteProperty: (el, key) => { el.removeAttribute('data-' + key.replace(/[A-Z]/g, c => '-' + c.toLowerCase())); return true; },
    });
  }
  get classList() {
    const all = () => (this.getAttribute('class') || '').split(/\s+/).filter(Boolean);
    const put = list => this.setAttribute('class', list.join(' '));
    return {
      contains: c => all().includes(c),
      add: c => { if (!all().includes(c)) put([...all(), c]); },
      remove: c => put(all().filter(x => x !== c)),
      toggle: (c, on = !all().includes(c)) => { put([...all().filter(x => x !== c), ...(on ? [c] : [])]); return on; },
    };
  }
  get textContent() { return this.childNodes.map(c => c.textContent).join(''); }
  set textContent(text) { [...this.childNodes].forEach(c => c.remove()); this.childNodes = []; if (text !== '') this.appendChild(new Text(this.ownerDocument, String(text))); }
  get innerHTML() { return this.source ?? ''; }
  set innerHTML(html) {
    [...this.childNodes].forEach(c => c.remove());
    this.source = String(html);
    parse(this.ownerDocument, this.source, this);
  }
  get outerHTML() {
    const attrs = [...this.attrs].map(([k, v]) => ` ${k}="${v.replace(/&/g, '&amp;').replace(/"/g, '&quot;')}"`).join('');
    return `<${this.tag}${attrs}>` + (VOID.has(this.tag) ? '' : this.childNodes.map(c => c.outerHTML).join('') + `</${this.tag}>`);
  }
  insertAdjacentHTML(where, html) {
    const box = new Element(this.ownerDocument, 'div');
    parse(this.ownerDocument, html, box);
    const inside = where === 'afterbegin' || where === 'beforeend';
    const parent = inside ? this : this.parentNode;
    const at = { afterbegin: 0, beforeend: parent.childNodes.length, beforebegin: parent.childNodes.indexOf(this), afterend: parent.childNodes.indexOf(this) + 1 }[where];
    parent.childNodes.splice(at, 0, ...box.childNodes);
    for (const c of box.childNodes) c.parentNode = parent;
  }
  matches(selector) { return selector.split(/,\s*/).some(one => matchesChain(this, one.trim().split(/\s+(?![^[]*\])/))); }
  closest(selector) { for (let n = this; n instanceof Element; n = n.parentNode) if (n.matches(selector)) return n; return null; }
  querySelectorAll(selector) { return [...descendants(this)].filter(el => el.matches(selector)); }
  querySelector(selector) { for (const el of descendants(this)) if (el.matches(selector)) return el; return null; }
  get value() {
    if ('value' in this.props) return this.props.value;
    if (this.tag === 'textarea') return this.textContent;
    if (this.tag === 'select') {
      const options = this.querySelectorAll('option');
      const chosen = options.find(o => o.hasAttribute('selected')) || options[0];
      return chosen ? chosen.value : '';
    }
    return this.getAttribute('value') ?? (this.tag === 'option' ? this.textContent : '');
  }
  set value(v) { this.props.value = String(v); }
  get selectedIndex() { const all = this.querySelectorAll('option'); return this.props.index ?? Math.max(0, all.findIndex(o => o.hasAttribute('selected'))); }
  set selectedIndex(i) { this.props.index = i; const o = this.querySelectorAll('option')[i]; if (o) this.props.value = o.value; }
  get defaultValue() { return this.tag === 'textarea' ? this.textContent : this.getAttribute('value') ?? ''; }
  get defaultChecked() { return this.hasAttribute('checked'); }
  get checked() { return this.props.checked ?? this.hasAttribute('checked'); }
  set checked(v) { this.props.checked = !!v; }
  focus() {
    const doc = this.ownerDocument, before = doc.activeElement;
    if (before === this || !focusable(this)) return;
    doc.focused = this;
    if (before && before !== doc.body) before.dispatchEvent(new Event('focusout', { relatedTarget: this }));
    this.dispatchEvent(new Event('focusin', { relatedTarget: before }));
  }
  click() { if (!this.disabled) this.dispatchEvent(new Event('click')); }
  setSelectionRange(from, to) { this.selectionStart = from; this.selectionEnd = to; }
  scrollIntoView() {}
  select() {}
  getBoundingClientRect() { return { x: 0, y: 0, left: 0, top: 0, width: 800, height: 600 }; }
}
// Properties that are their attribute
for (const name of ['hidden', 'disabled', 'inert']) {
  Object.defineProperty(Element.prototype, name, {
    get() { return this.hasAttribute(name); },
    set(on) { if (on) this.setAttribute(name, ''); else this.removeAttribute(name); },
  });
}
for (const name of ['id', 'href', 'src', 'title', 'type', 'name', 'className', 'method']) {
  const attr = name === 'className' ? 'class' : name;
  Object.defineProperty(Element.prototype, name, { get() { return this.getAttribute(attr) || ''; }, set(v) { this.setAttribute(attr, v); } });
}

function* descendants(root) { for (const c of root.childNodes) if (c instanceof Element) { yield c; yield* descendants(c); } }

function matchesChain(el, parts) {
  if (!matchesOne(el, parts[parts.length - 1])) return false;
  if (parts.length === 1) return true;
  for (let n = el.parentNode; n instanceof Element; n = n.parentNode) if (matchesChain(n, parts.slice(0, -1))) return true;
  return false;
}
function matchesOne(el, simple) {
  const re = /^([a-zA-Z][\w-]*|\*)|#([\w-]+)|\.([\w-]+)|\[([\w-]+)(?:(\^?)=(?:"([^"]*)"|([^\]]*)))?\]|:not\(([^)]*)\)|:checked/y;
  let m, at = 0;
  while (at < simple.length) {
    re.lastIndex = at;
    m = re.exec(simple);
    if (!m) throw new Error('This selector is not supported here: ' + simple);
    at = re.lastIndex;
    const [all, tag, id, cls, attr, starts, quoted, bare, not] = m;
    let ok;
    if (tag) ok = tag === '*' || el.tag === tag.toLowerCase();
    else if (id) ok = el.id === id;
    else if (cls) ok = el.classList.contains(cls);
    else if (attr) ok = el.hasAttribute(attr) && (quoted ?? bare) === undefined || (starts ? (el.getAttribute(attr) ?? '').startsWith(quoted ?? bare) && el.hasAttribute(attr) : el.getAttribute(attr) === (quoted ?? bare));
    else if (not) ok = !matchesOne(el, not);
    else if (all === ':checked') ok = el.checked;
    if (!ok) return false;
  }
  return true;
}

// Whether something can be seen: neither it nor what it is in is hidden (every page has [hidden]{display:none!important})
const visible = el => { for (let n = el; n instanceof Element; n = n.parentNode) if (n.hidden || /display:\s*none/.test(n.getAttribute('style') || '') || n.style.display === 'none') return false; return true; };
function focusable(el) {
  if (!visible(el) || el.disabled) return false;
  for (let n = el; n instanceof Element; n = n.parentNode) if (n.inert) return false;
  return ['button', 'input', 'select', 'textarea', 'summary'].includes(el.tag) || (el.tag === 'a' && el.hasAttribute('href')) || el.hasAttribute('tabindex');
}

// The HTML parser: a browser's rules for text, attributes, comments and elements without an end tag
function parse(doc, html, into) {
  const stack = [into];
  let at = 0;
  const text = data => { if (data !== '') { const t = new Text(doc, decode(data)); t.parentNode = stack[stack.length - 1]; stack[stack.length - 1].childNodes.push(t); } };
  while (at < html.length) {
    const lt = html.indexOf('<', at);
    if (lt < 0) { text(html.slice(at)); break; }
    text(html.slice(at, lt));
    if (html.startsWith('<!--', lt)) { const end = html.indexOf('-->', lt); at = end < 0 ? html.length : end + 3; continue; }
    if (html[lt + 1] === '!') { at = html.indexOf('>', lt) + 1 || html.length; continue; }
    const close = /^<\/([a-zA-Z][^\s/>]*)[^>]*>/.exec(html.slice(lt, lt + 200));
    if (close) {
      const open = stack.map(e => e.tag).lastIndexOf(close[1].toLowerCase());
      if (open > 0) stack.length = open;
      at = lt + close[0].length;
      continue;
    }
    if (!/[a-zA-Z]/.test(html[lt + 1] || '')) { text('<'); at = lt + 1; continue; }
    let i = lt + 1;
    while (i < html.length && !/[\s/>]/.test(html[i])) i++;
    const el = new Element(doc, html.slice(lt + 1, i).toLowerCase());
    let closed = false;
    for (;;) {
      while (i < html.length && /[\s/]/.test(html[i])) { closed = html[i] === '/'; i++; }
      if (i >= html.length || html[i] === '>') { i++; break; }
      let j = i + 1;
      while (j < html.length && !/[\s/>=]/.test(html[j])) j++;
      const name = html.slice(i, j).toLowerCase();
      let value = '';
      let k = j;
      while (/\s/.test(html[k] || '')) k++;
      if (html[k] === '=') {
        k++;
        while (/\s/.test(html[k] || '')) k++;
        const quote = html[k] === '"' || html[k] === "'" ? html[k] : '';
        let end = quote ? html.indexOf(quote, k + 1) : k;
        if (quote && end < 0) end = html.length;
        if (!quote) while (end < html.length && !/[\s>]/.test(html[end])) end++;
        value = decode(html.slice(quote ? k + 1 : k, end));
        j = quote ? end + 1 : end;
      }
      if (!el.attrs.has(name)) el.attrs.set(name, value);
      i = j;
      closed = false;
    }
    el.parentNode = stack[stack.length - 1];
    el.parentNode.childNodes.push(el);
    at = i;
    if (RAW.has(el.tag)) {
      const end = new RegExp(`</${el.tag}\\s*>`, 'i').exec(html.slice(at));
      let inner = html.slice(at, end ? at + end.index : html.length);
      if (el.tag === 'textarea') inner = inner.replace(/^(?:\r\n?|\n)/, ''); // the first line break isn't part of it
      const t = new Text(doc, el.tag === 'script' || el.tag === 'style' ? inner : decode(inner));
      t.parentNode = el;
      el.childNodes.push(t);
      at = end ? at + end.index + end[0].length : html.length;
    } else if (!VOID.has(el.tag) && !closed) stack.push(el);
  }
}

class Document extends Node {
  constructor(window) { super(null); this.ownerDocument = this; this.window = window; this.focused = null; }
  get documentElement() { return this.childNodes.find(c => c instanceof Element); }
  get body() { return this.documentElement?.children.find(c => c.tag === 'body'); }
  get head() { return this.documentElement.children.find(c => c.tag === 'head'); }
  get activeElement() { return this.focused || this.body; }
  getElementById(id) { for (const el of descendants(this)) if (el.id === id) return el; return null; }
  querySelectorAll(s) { return Element.prototype.querySelectorAll.call(this, s); }
  querySelector(s) { return Element.prototype.querySelector.call(this, s); }
  createElement(tag) { return new Element(this, tag.toLowerCase()); }
  createElementNS(ns, tag) { return new Element(this, tag); }
}

// new DOMParser().parseFromString(): the same parser, in a document of its own. (Not a browser's: what a mail's HTML
// can hide from one that takes it apart is tested with jsdom, see activity.js)
class DOMParser {
  parseFromString(html) {
    const doc = new Document({ listeners: {} });
    const [root, head, body, all] = ['html', 'head', 'body', 'div'].map(tag => new Element(doc, tag));
    doc.appendChild(root); root.appendChild(head); root.appendChild(body);
    parse(doc, html, all);
    const put = nodes => { for (const n of [...nodes]) if (['html', 'head', 'body'].includes(n.tag)) put(n.childNodes); else body.appendChild(n); };
    put(all.childNodes);
    return doc;
  }
}

// Opens a page. `fetch(url, options)` gives {status, body} (body: text, or data to send as JSON), or throws
function open(html, { fetch, hash = '', globals = {} } = {}) {
  const errors = [], calls = [], storage = new Map();
  let busy = 0;
  const window = { listeners: {}, isSecureContext: true };
  window.addEventListener = (type, fn) => { (window.listeners[type] ||= []).push(fn); };
  const document = new Document(window);
  const context = vm.createContext(Object.assign(window, {
    window, document, console, performance, URLSearchParams, DOMParser, FormData, File, Blob, setTimeout, clearTimeout,
    navigator: { clipboard: { writeText: async t => { window.copied = t; } } },
    matchMedia: () => ({ matches: false }),
    localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, String(v)) },
    location: { hash, href: '' },
    history: { replaceState(state, title, url) { window.location.hash = String(url); } },
    fetch: async (url, options = {}) => {
      busy++;
      try {
        const call = { url: String(url), method: options.method || 'GET', headers: options.headers || {}, body: options.body };
        calls.push(call);
        await null;
        const { status = 200, body = {} } = await fetch(call.url, call) || {};
        const text = typeof body === 'string' ? body : JSON.stringify(body);
        return { status, ok: status >= 200 && status < 300, text: async () => text, json: async () => JSON.parse(text) };
      } finally {
        busy--;
      }
    },
  }, globals));
  window.run = code => vm.runInContext(code, context);
  parse(document, html, document);
  const failed = e => errors.push(e);
  process.setMaxListeners(0);
  process.on('unhandledRejection', failed);
  for (const script of document.querySelectorAll('script')) window.run(script.textContent);

  const find = target => typeof target === 'string' ? document.querySelector(target) : target;
  const need = target => { const el = find(target); if (!el) throw new Error('Not on the page: ' + target); return el; };
  const page = {
    window, document, calls, errors, run: window.run,
    find, all: s => document.querySelectorAll(s), visible: s => { const el = find(s); return !!el && visible(el); },
    text: s => need(s).textContent.replace(/\s+/g, ' ').trim(),
    // Until nothing is being fetched any more
    async idle() {
      for (let quiet = 0; quiet < 3; quiet = busy ? 0 : quiet + 1) await new Promise(done => setImmediate(done));
      if (errors.length) throw errors[0];
    },
    submit(target) { need(target).dispatchEvent(new Event('submit')); },
    async click(target) {
      const el = need(target);
      if (!visible(el)) throw new Error('It can\'t be seen: ' + target);
      el.focus();
      el.click();
      if (el.tag === 'button' && el.type === 'submit' && !el.disabled && el.closest('form')) el.closest('form').dispatchEvent(new Event('submit'));
      await page.idle();
    },
    // The button (or link) that says this
    button: (label, within = 'body') => { const b = need(within).querySelectorAll('button, a').find(x => visible(x) && x.textContent.replace(/\s+/g, ' ').trim() === label); if (!b) throw new Error('No button says: ' + label); return b; },
    async type(target, value) { const el = need(target); el.value = value; el.dispatchEvent(new Event('input')); el.dispatchEvent(new Event('change')); await page.idle(); },
    // A key where the focus is. Tab goes to the next element that takes the focus, as a browser does
    key(name, shiftKey = false) {
      const at = document.activeElement;
      const go = at.dispatchEvent(new Event('keydown', { key: name, shiftKey }));
      if (!go) return;
      if (name === 'Tab') {
        const at = document.activeElement; // (a listener may have moved it)
        const stops = [...descendants(document)].filter(el => focusable(el) && el.getAttribute('tabindex') !== '-1');
        const order = [...descendants(document)];
        const next = shiftKey ? stops.filter(el => order.indexOf(el) < order.indexOf(at)).pop() : stops.find(el => order.indexOf(el) > order.indexOf(at));
        if (next) next.focus(); else document.focused = null;
      } else if ((name === 'Enter' || name === ' ') && at.tag === 'button') at.click();
    },
    get focus() { return document.activeElement; },
    stops: () => [...descendants(document)].filter(el => focusable(el) && el.getAttribute('tabindex') !== '-1'),
    close: () => process.off('unhandledRejection', failed),
  };
  return page;
}

module.exports = { open };
