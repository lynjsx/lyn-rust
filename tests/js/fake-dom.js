'use strict';

// A small DOM good enough to hydrate Lyn islands in Node: elements, text, comments, fragments,
// events, and an HTML parser for server-rendered pages (no entities beyond the five Lyn emits).

class FakeNode {
  constructor(nodeType) {
    this.nodeType = nodeType;
    this.parentNode = null;
    this.childNodes = [];
  }
  get nextSibling() {
    if (!this.parentNode) return null;
    const siblings = this.parentNode.childNodes;
    const idx = siblings.indexOf(this);
    return idx >= 0 && idx + 1 < siblings.length ? siblings[idx + 1] : null;
  }
  get firstChild() {
    return this.childNodes[0] || null;
  }
  get lastChild() {
    return this.childNodes[this.childNodes.length - 1] || null;
  }
  get parentElement() {
    return this.parentNode && this.parentNode.nodeType === 1 ? this.parentNode : null;
  }
  get isConnected() {
    let root = this;
    while (root.parentNode) root = root.parentNode;
    const doc = global.document;
    return !!doc && (root === doc || root === doc.body); // (fake-browser.js: a document above <html>)
  }
  contains(node) {
    for (let cur = node; cur; cur = cur.parentNode) if (cur === this) return true;
    return false;
  }
  remove() {
    if (this.parentNode) this.parentNode.removeChild(this);
  }
  appendChild(node) {
    return this.insertBefore(node, null);
  }
  insertBefore(node, ref) {
    if (node.nodeType === 11) {
      for (const c of [...node.childNodes]) this.insertBefore(c, ref);
      return node;
    }
    if (node.parentNode) node.parentNode.removeChild(node);
    node.parentNode = this;
    const idx = ref ? this.childNodes.indexOf(ref) : -1;
    if (idx < 0) this.childNodes.push(node);
    else this.childNodes.splice(idx, 0, node);
    return node;
  }
  replaceChild(node, old) {
    this.insertBefore(node, old);
    return this.removeChild(old);
  }
  removeChild(node) {
    const idx = this.childNodes.indexOf(node);
    if (idx >= 0) {
      // As in a browser: taking the focused element (or what holds it) out of the page, even to move it, blurs it
      const doc = global.document;
      if (doc && doc.activeElement && doc.activeElement !== doc.body && node.contains(doc.activeElement)) doc.activeElement = doc.body;
      this.childNodes.splice(idx, 1);
      node.parentNode = null;
    }
    return node;
  }
  cloneNode(deep) {
    let copy;
    if (this.nodeType === 3) copy = new FakeText(this.nodeValue);
    else if (this.nodeType === 8) copy = new FakeComment(this.nodeValue);
    else if (this.nodeType === 11) copy = new FakeFragment();
    else {
      copy = new FakeElement(this.tagName, this.namespaceURI);
      for (const [k, v] of this.attrs) copy.attrs.set(k, v);
      if (this.tagName !== 'TEXTAREA' && this.tagName !== 'INPUT') copy.value = this.value;
      else if (this.dirty) copy.value = this.value;
      copy.disabled = this.disabled;
      if (this.tagName !== 'INPUT') copy.checked = this.checked;
      else if (this.dirtyChecked) copy.checked = this.checked;
    }
    if (deep) for (const c of this.childNodes) copy.appendChild(c.cloneNode(true));
    return copy;
  }
  get textContent() {
    return this.childNodes.map((c) => (c.nodeType === 3 ? c.nodeValue : (c.nodeType === 1 || c.nodeType === 11 ? c.textContent : ''))).join('');
  }
}
FakeNode.ELEMENT_NODE = 1;
FakeNode.TEXT_NODE = 3;
FakeNode.COMMENT_NODE = 8;
FakeNode.DOCUMENT_FRAGMENT_NODE = 11;

class FakeText extends FakeNode {
  constructor(v) { super(3); this.nodeValue = v; }
  // As in a browser: this node keeps the text before offset, a new one after it gets the rest
  splitText(offset) {
    const rest = new FakeText(this.nodeValue.slice(offset));
    this.nodeValue = this.nodeValue.slice(0, offset);
    if (this.parentNode) this.parentNode.insertBefore(rest, this.nextSibling);
    return rest;
  }
}
class FakeComment extends FakeNode { constructor(v) { super(8); this.nodeValue = v; } }
class FakeFragment extends FakeNode { constructor() { super(11); } }

const HTML_NS = 'http://www.w3.org/1999/xhtml';
const SVG_NS = 'http://www.w3.org/2000/svg';

/** As in a browser: a textarea shows its text until its value is set (also to the same), and from then on that one. */
function textareaValue(el) {
  let value = '';
  el.dirty = false;
  Object.defineProperty(el, 'value', {
    get: () => (el.dirty ? value : el.textContent),
    set: (v) => { el.dirty = true; value = String(v).replace(/\r\n?/g, '\n'); },
  });
  Object.defineProperty(el, 'defaultValue', { get: () => el.textContent, set: (v) => { el.textContent = v; } });
}

/**
 * As in a browser: an input shows its value attribute, and is checked when it has that attribute, until its value or
 * checked is set. (What a type makes of a value, as a number or a date, is left out.)
 */
function inputState(el) {
  let value = '';
  let checked = false;
  el.dirty = false;
  el.dirtyChecked = false;
  const attribute = (name) => ({ get: () => el.getAttribute(name) || '', set: (v) => { el.setAttribute(name, v); } });
  Object.defineProperty(el, 'type', { get: () => (el.getAttribute('type') || 'text').toLowerCase(), set: (v) => { el.setAttribute('type', v); } });
  Object.defineProperty(el, 'name', attribute('name'));
  Object.defineProperty(el, 'defaultValue', attribute('value'));
  Object.defineProperty(el, 'defaultChecked', {
    get: () => el.hasAttribute('checked'),
    set: (v) => { if (v) el.setAttribute('checked', ''); else el.removeAttribute('checked'); },
  });
  Object.defineProperty(el, 'value', {
    configurable: true, // for tests of a chosen file
    get: () => {
      if (el.type === 'checkbox' || el.type === 'radio') return el.getAttribute('value') ?? 'on';
      return el.dirty ? value : el.defaultValue;
    },
    set: (v) => {
      if (el.type === 'checkbox' || el.type === 'radio' || el.type === 'hidden') {
        el.setAttribute('value', v);
        return;
      }
      el.dirty = true;
      value = String(v).replace(/[\r\n]/g, '');
    },
  });
  Object.defineProperty(el, 'checked', {
    get: () => (el.dirtyChecked ? checked : el.defaultChecked),
    set: (v) => {
      el.dirtyChecked = true;
      checked = !!v;
      if (checked && el.type === 'radio' && el.name !== '') uncheckOthers(el);
    },
  });
}

/** Of radio buttons with the same name in a form (or outside one), only one is checked. */
function uncheckOthers(el) {
  let root = el;
  while (root.parentNode && root.tagName !== 'FORM') root = root.parentNode;
  walk(root, (n) => {
    if (n !== el && n.tagName === 'INPUT' && n.type === 'radio' && n.name === el.name && n.checked) n.checked = false;
  });
}

class FakeElement extends FakeNode {
  constructor(tagName, ns) {
    super(1);
    // As in a browser: HTML elements have upper-case tag names, SVG ones keep theirs (foreignObject)
    this.namespaceURI = ns || HTML_NS;
    this.tagName = this.namespaceURI === HTML_NS ? tagName.toUpperCase() : tagName;
    this.attrs = new Map();
    this.listeners = new Map();
    this.style = {};
    if (tagName.toLowerCase() === 'textarea') textareaValue(this);
    else if (tagName.toLowerCase() === 'input') inputState(this);
    else this.value = '';
    this.disabled = false;
    if (this.tagName !== 'INPUT') this.checked = false;
  }
  setAttribute(k, v) {
    this.attrs.set(k, String(v));
    if (k === 'disabled') this.disabled = true;
    if (this.tagName === 'INPUT') return; // (see inputState)
    if (k === 'value') this.value = String(v);
    if (k === 'checked') this.checked = true;
  }
  getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; }
  get attributes() { return [...this.attrs].map(([name, value]) => ({ name, value })); }
  hasAttribute(k) { return this.attrs.has(k); }
  removeAttribute(k) {
    this.attrs.delete(k);
    if (k === 'disabled') this.disabled = false;
  }
  set innerHTML(v) {
    this.childNodes.forEach((c) => { c.parentNode = null; });
    this.childNodes = [];
    parseHtml(String(v), this);
  }
  set textContent(v) {
    this.childNodes.forEach((c) => { c.parentNode = null; });
    this.childNodes = [];
    if (v !== '') this.appendChild(new FakeText(String(v)));
  }
  get textContent() { return super.textContent; }
  get children() { return this.childNodes.filter((c) => c.nodeType === 1); }
  get previousElementSibling() {
    const siblings = this.parentNode ? this.parentNode.childNodes : [];
    for (let i = siblings.indexOf(this) - 1; i >= 0; i--) if (siblings[i].nodeType === 1) return siblings[i];
    return null;
  }
  focus() { global.document.activeElement = this; }
  // An SVG element's className is an SVGAnimatedString, with a getter only: assigning it throws in strict code
  set className(v) {
    if (this.namespaceURI !== HTML_NS) throw new TypeError('Cannot set property className of SVGElement, which has only a getter');
    this.attrs.set('class', v);
  }
  get className() {
    const v = this.attrs.get('class') || '';
    return this.namespaceURI === HTML_NS ? v : { baseVal: v, animVal: v };
  }
  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }
  removeEventListener(type, fn) {
    const list = this.listeners.get(type) || [];
    const idx = list.indexOf(fn);
    if (idx >= 0) list.splice(idx, 1);
  }
  dispatchEvent(ev) {
    ev.target = ev.target || this;
    ev.preventDefault = ev.preventDefault || (() => { ev.defaultPrevented = true; });
    ev.stopPropagation = ev.stopPropagation || (() => { ev.cancelBubble = true; });
    for (let cur = this; cur && !ev.cancelBubble; cur = cur.parentNode) {
      if (cur.nodeType !== 1) continue;
      ev.currentTarget = cur;
      for (const fn of [...(cur.listeners.get(ev.type) || [])]) fn(ev);
    }
    return true;
  }
  click() { return this.dispatchEvent({ type: 'click' }); }
  matches(selector) { return matches(this, selector); }
  closest(selector) {
    for (let cur = this; cur; cur = cur.parentElement) {
      if (cur.nodeType === 1 && matches(cur, selector)) return cur;
    }
    return null;
  }
  querySelectorAll(selector) {
    const out = [];
    walk(this, (n) => { if (n.nodeType === 1 && matches(n, selector)) out.push(n); });
    return out;
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
}

function walk(root, visit) {
  for (const c of root.childNodes) {
    visit(c);
    if (c.nodeType === 1 || c.nodeType === 11) walk(c, visit);
  }
}

// Supports: tag, .class, [attr], [attr="v"], and compounds of them (no combinators).
function matches(el, selector) {
  return selector.split(',').some((part) => {
    const re = /^([a-zA-Z][\w-]*)?((?:\.[\w-]+)*)((?:\[[\w-]+(?:="[^"]*")?\])*)$/;
    const m = part.trim().match(re);
    if (!m) throw new Error('fake-dom: unsupported selector ' + selector);
    if (m[1] && el.tagName.toUpperCase() !== m[1].toUpperCase()) return false;
    const classes = (FakeElement.prototype.getAttribute.call(el, 'class') || '').split(/\s+/);
    for (const c of m[2].split('.').slice(1)) {
      if (!classes.includes(c)) return false;
    }
    m[2] = m[3];
    for (const a of m[2].matchAll(/\[([\w-]+)(?:="([^"]*)")?\]/g)) {
      if (!FakeElement.prototype.hasAttribute.call(el, a[1])) return false;
      if (a[2] !== undefined && FakeElement.prototype.getAttribute.call(el, a[1]) !== a[2]) return false;
    }
    return true;
  });
}

const VOID = new Set(['area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input', 'link', 'meta', 'source', 'track', 'wbr']);
const RAW = new Set(['script', 'style', 'textarea', 'title']);

function decode(s) {
  return s.replace(/&(lt|gt|quot|#039|#39|apos|amp);/g, (_, e) => ({ lt: '<', gt: '>', quot: '"', '#039': "'", '#39': "'", apos: "'", amp: '&' })[e]);
}

function parseHtml(html, root) {
  html = html.replace(/\r\n?/g, '\n'); // as a browser reads a page
  const stack = [root];
  const top = () => stack[stack.length - 1];
  let i = 0;
  while (i < html.length) {
    if (html.startsWith('<!--', i)) {
      const end = html.indexOf('-->', i + 4);
      top().appendChild(new FakeComment(html.slice(i + 4, end)));
      i = end + 3;
    } else if (html.startsWith('<!', i)) {
      i = html.indexOf('>', i) + 1;
    } else if (html.startsWith('</', i)) {
      const end = html.indexOf('>', i);
      const name = html.slice(i + 2, end).trim().toUpperCase();
      while (stack.length > 1 && stack.pop().tagName.toUpperCase() !== name) { /* close implicitly */ }
      i = end + 1;
    } else if (html[i] === '<' && /[a-zA-Z]/.test(html[i + 1] || '')) {
      const tagRe = /<([a-zA-Z][\w-]*)((?:\s+[^\s=/>]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s>]+))?)*)\s*(\/?)>/y;
      tagRe.lastIndex = i;
      const m = tagRe.exec(html);
      if (!m) throw new Error('fake-dom: cannot parse tag at ' + html.slice(i, i + 40));
      // Inside <svg> (but not inside its <foreignObject>), elements are SVG ones
      const parent = top();
      const inSvg = m[1].toLowerCase() === 'svg'
        || (parent.namespaceURI === SVG_NS && parent.tagName !== 'foreignObject');
      const el = new FakeElement(m[1], inSvg ? SVG_NS : HTML_NS);
      for (const a of m[2].matchAll(/([^\s=/>]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g)) {
        el.setAttribute(a[1], decode(a[2] ?? a[3] ?? a[4] ?? ''));
      }
      top().appendChild(el);
      i = tagRe.lastIndex;
      const name = m[1].toLowerCase();
      if (RAW.has(name)) {
        const close = html.toLowerCase().indexOf('</' + name, i);
        let text = html.slice(i, close);
        if (name === 'textarea') text = text.replace(/^(?:\r\n?|\n)/, ''); // the first line break isn't part of it
        if (text) el.appendChild(new FakeText(name === 'textarea' || name === 'title' ? decode(text) : text));
        i = html.indexOf('>', close) + 1;
      } else if (!m[3] && !VOID.has(name)) {
        stack.push(el);
      }
    } else {
      const next = html.indexOf('<', i + 1);
      const end = next < 0 ? html.length : next;
      top().appendChild(new FakeText(decode(html.slice(i, end))));
      i = end;
    }
  }
  return root;
}

/**
 * Installs window/document globals over a body built from `html`.
 * Returns { body, errors, $, $$ } where errors collects the lyn:error events.
 */
function install(html) {
  const body = parseHtml(html, new FakeElement('body'));
  const errors = [];
  const windowListeners = new Map();
  global.window = global;
  global.Node = FakeNode;
  global.NodeFilter = { SHOW_COMMENT: 128 };
  global.CSS = { escape: (s) => s };
  global.CustomEvent = class CustomEvent { constructor(type, init) { this.type = type; this.detail = init && init.detail; } };
  global.addEventListener = (type, fn) => {
    if (!windowListeners.has(type)) windowListeners.set(type, []);
    windowListeners.get(type).push(fn);
  };
  global.dispatchEvent = (ev) => {
    for (const fn of windowListeners.get(ev.type) || []) fn(ev);
    return true;
  };
  global.addEventListener('lyn:error', (ev) => errors.push(ev.detail));
  global.document = {
    readyState: 'complete',
    body,
    addEventListener: () => {},
    createElement: (t) => new FakeElement(t),
    createElementNS: (ns, t) => new FakeElement(t, ns),
    createTextNode: (v) => new FakeText(String(v)),
    createComment: (v) => new FakeComment(String(v)),
    createDocumentFragment: () => new FakeFragment(),
    querySelectorAll: (sel) => body.querySelectorAll(sel),
    querySelector: (sel) => body.querySelector(sel),
    createTreeWalker: (root) => {
      const comments = [];
      walk(root, (n) => { if (n.nodeType === 8) comments.push(n); });
      let idx = 0;
      return { nextNode: () => (idx < comments.length ? comments[idx++] : null) };
    },
  };
  return {
    body,
    errors,
    $: (sel) => body.querySelector(sel),
    $$: (sel) => body.querySelectorAll(sel),
  };
}

/** Lets queued microtasks (state updates) and pending promise callbacks run. */
function settle() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

module.exports = { install, parseHtml, settle, FakeElement, FakeText, FakeComment, FakeFragment, FakeNode };
