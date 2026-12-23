/*
 * Lyn runtime module: blocks. Markup the browser builds (a {$cond ? <p>...</p> : null}, a list from foreach or
 * array_map). __pe.h / __pe.frag describe it (VNode); each render is compared with the last one and only what
 * changed touches the DOM. The first render adopts the server's HTML between the block's <!--pe:b:N-->
 * markers. A page brings this module with its components when one of them has such markup (see
 * Lyn\Runtime\BrowserRuntime).
 */
__lyn.extend('blocks', ({ global, lyn, php, report, runHandler, applyAttr, isPlainObject, raw, writes, mount, unmount, closestOf, parentElementOf }) => {
  const VOID_TAGS = new Set([
    'area', 'base', 'br', 'col', 'embed', 'hr', 'img', 'input',
    'link', 'meta', 'param', 'source', 'track', 'wbr'
  ]);

  const EVENT_ALIASES = { doubleclick: 'dblclick' };
  // An element's attributes are the map's own keys: never ones every object inherits (see hasOwn in lyn.js)
  const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

  // The island whose block is rendering: elements described now call their handlers with its state
  let activeContext = null;
  // Set when non-template elements or html= are created/patched so hydrateAll() only runs when needed
  let sawNewDom = false;

  /**
   * An element (tag), a text (tag null, text), an existing DOM node (tag '#node', el) or a component with state
   * (tag '#comp': its props in attrs, the component in tpl, its Instance in vals; see runtime/components.js).
   */
  function VNode(tag, attrs, children, key, text, ctx) {
    this.tag = tag;
    this.attrs = attrs;
    this.children = children;
    this.key = key;
    this.text = text;
    this.ctx = ctx;
    this.el = null;
    this.tpl = null; // tag '#tpl': its Template, values, the elements and holes its parts point at, and the holes' markup
    this.vals = null;
    this.nodes = null;
    this.holes = null;
  }

  /** Flattens what markup produced (lists, PHP arrays, scalars) into VNodes. */
  function add(out, value) {
    if (value === null || value === undefined || typeof value === 'boolean') return;
    if (value instanceof VNode) {
      out.push(value);
    } else if (value instanceof ListDesc) {
      const vnodes = listToVNodes(value);
      for (let i = 0; i < vnodes.length; i++) out.push(vnodes[i]);
    } else if (Array.isArray(value)) {
      for (let i = 0; i < value.length; i++) add(out, value[i]);
    } else if (value instanceof Node) { // an element a handler kept in state
      const v = new VNode('#node', null, null, undefined, null, null);
      v.el = value;
      out.push(v);
    } else if (isPlainObject(value)) {
      for (const item of php.values(value)) add(out, item);
    } else {
      out.push(new VNode(null, null, null, undefined, php.strval(value), null));
    }
  }

  // Elements never made here, whatever gives their name, in any case and in SVG too: a <script> made and added
  // runs its text as code, and a <base> sends the page's relative URLs (the RPC endpoint, the scripts navigation
  // loads) to another site. The rest stay: what could run in them (srcdoc, on* attributes, javascript: and data:
  // URLs) is already left out by applyAttr(), as the server does, and <style> text is CSS, which the server renders
  // too. Compiled markup names its tags in its source, but a port could pass one from data: such an element renders
  // nothing, and is reported once.
  const REFUSED_TAGS = new Set(['script', 'base']);
  const refusals = new Set();
  const allowedTags = new Set(); // the names already checked and fine (h() is called for every element)

  /** Whether tag is no element to make here (see REFUSED_TAGS, or not a tag name at all); reports it the first time. */
  function refused(tag) {
    if (allowedTags.has(tag)) return false;
    const name = typeof tag === 'string' ? tag.toLowerCase() : '';
    const local = name.slice(name.lastIndexOf(':') + 1); // svg:script is an SVG script
    if (local !== '' && local.charAt(0) !== '#' && !REFUSED_TAGS.has(local)) {
      allowedTags.add(tag);
      return false;
    }
    const comp = activeContext ? activeContext.component : null;
    const seen = (comp || '') + ' ' + name;
    if (!refusals.has(seen)) {
      refusals.add(seen);
      const what = REFUSED_TAGS.has(local)
        ? 'a <' + local + '> element made in the browser could run data as code, so it is not rendered'
        : String(tag) + ' is not a tag name, so nothing is rendered for it';
      report(new Error(what), comp, 'rendering <' + String(tag) + '>');
    }
    return true;
  }

  // The only maker of element VNodes: a refused tag gives none (null renders nothing)
  const h = function (tag, attrs) {
    if (refused(tag)) return null;
    const children = [];
    for (let i = 2; i < arguments.length; i++) add(children, arguments[i]);
    const key = attrs && attrs.key !== undefined && attrs.key !== null ? attrs.key : undefined;
    return new VNode(tag, attrs, children, key, null, activeContext);
  };

  const frag = function () {
    const out = [];
    for (let i = 0; i < arguments.length; i++) add(out, arguments[i]);
    return out;
  };

  // ---------------------------------------------------------------------------------------------
  // Templates: markup of a fixed shape, built once and cloned; a re-render compares only its values

  const templates = new Map();
  const svgTemplates = new Map(); // the same markup, built for a place inside an <svg>
  let nextTplId = 0;

  // SVG: elements made for a place inside an <svg> (not inside its <foreignObject>) must be made as SVG
  // elements, or the browser doesn't draw them. svgNs says whether create() is building for such a place.
  const SVG_NS = 'http://www.w3.org/2000/svg';
  let svgNs = false;

  /** Whether elements put in parent must be SVG elements. */
  function inSvg(parent) {
    return parent.namespaceURI === SVG_NS && parent.nodeName !== 'foreignObject';
  }

  function stepGet(idx) {
    if (idx === 0) return (n) => n.firstChild;
    if (idx === 1) return (n) => n.firstChild.nextSibling;
    if (idx === 2) return (n) => n.firstChild.nextSibling.nextSibling;
    return (n) => {
      n = n.firstChild;
      for (let j = idx; j > 0; j--) n = n.nextSibling;
      return n;
    };
  }

  function compilePath(path) {
    const len = path.length;
    if (len === 0) return (n) => n;
    if (len === 1) return stepGet(path[0]);
    if (len === 2) {
      if (path[0] === 0 && path[1] === 0) return (n) => n.firstChild.firstChild;
      if (path[0] === 1 && path[1] === 0) return (n) => n.firstChild.nextSibling.firstChild;
      const a = stepGet(path[0]);
      const b = stepGet(path[1]);
      return (n) => b(a(n));
    }
    if (len === 3) {
      if (path[0] === 1 && path[1] === 0 && path[2] === 0) return (n) => n.firstChild.nextSibling.firstChild.firstChild;
      const a = stepGet(path[0]);
      const b = stepGet(path[1]);
      const c = stepGet(path[2]);
      return (n) => c(b(a(n)));
    }
    return (n) => {
      for (let i = 0; i < len; i++) {
        n = n.firstChild;
        for (let j = path[i]; j > 0; j--) n = n.nextSibling;
      }
      return n;
    };
  }

  function Template(src, svg) {
    const d = JSON.parse(src);
    this.id = nextTplId++;
    this.src = src;
    this.svg = svg;
    this.root = build(d.tree, svg);
    this.parts = d.parts; // [path, kind (0 attribute, 1 handler, 2 hole), name]
    this.gets = d.parts.map((p) => compilePath(p[0]));
    // A class on an HTML element is set through className (kind 0); an SVG element's className can't be
    // assigned, so there it's an attribute like any other (kind 1)
    this.pKinds = d.parts.map((p, i) => (p[1] === 0
      ? ((p[2] === 'class' || p[2] === 'className') && this.gets[i](this.root).namespaceURI !== SVG_NS ? 0 : 1)
      : (p[1] === 1 ? 3 : 2)));
    this.pNames = d.parts.map((p) => p[2]);
    this.holes = d.parts.some((p) => p[1] === 2);
    // A hole's markup goes in before its placeholder, moving the nodes after it: when parts sit after a hole under
    // the same parent, their paths only hold in the bare template, so a row keeps its nodes from when it was made
    this.shifts = d.parts.some((h) => h[1] === 2 && d.parts.some((p) => p !== h && p[0].length >= h[0].length
      && h[0].every((x, i) => i === h[0].length - 1 ? p[0][i] > x : p[0][i] === x)));
    this.tmp = new Array(d.parts.length);
    this.events = d.events || null; // [[path, eventName], ...]
    this.evGets = this.events ? this.events.map((ev) => compilePath(ev[0])) : null;
    this.eventTypes = null;
    this.fullSrc = null;
    if (this.events) {
      const types = new Set();
      for (let i = 0; i < this.events.length; i++) {
        const ev = this.events[i][1];
        types.add(ev);
        const el = this.evGets[i](this.root);
        const prev = el.getAttribute('data-pe-re');
        const token = ev + ':' + this.id + ':' + i;
        el.setAttribute('data-pe-re', prev ? prev + ' ' + token : token);
      }
      this.eventTypes = Array.from(types);
    }
  }

  /** The template of src, built for a place inside an <svg> or not. */
  function getTpl(src, svg) {
    const map = svg ? svgTemplates : templates;
    let tpl = map.get(src);
    if (tpl === undefined) map.set(src, (tpl = new Template(src, svg)));
    return tpl;
  }

  function build(node, svg) {
    if (typeof node === 'string') return document.createTextNode(node);
    if (node === 0) return document.createTextNode(''); // a hole
    const tag = node[0];
    if (refused(tag)) {
      // A <template> in its place keeps the template's shape (its parts' paths) and never renders or runs
      const inert = document.createElement('template');
      for (let i = 2; i < node.length; i++) inert.appendChild(build(node[i], false));
      return inert;
    }
    const ns = svg || tag === 'svg';
    const el = ns ? document.createElementNS(SVG_NS, tag) : document.createElement(tag);
    const attrs = node[1];
    for (const name of Object.keys(attrs)) applyAttr(el, name, attrs[name]);
    for (let i = 2; i < node.length; i++) el.appendChild(build(node[i], ns && tag !== 'foreignObject'));
    return el;
  }

  const t = function (src, key, vals) {
    const tpl = getTpl(src);
    const v = new VNode('#tpl', null, null, key !== undefined && key !== null ? key : undefined, null, activeContext);
    v.tpl = tpl;
    v.vals = vals;
    return v;
  };

  /** What a hole shows as text, or null when it holds markup (elements, lists). */
  function holeText(val) {
    if (val === null || val === undefined || typeof val === 'boolean') return '';
    if (typeof val === 'string') return val;
    if (typeof val === 'number') return Number.isInteger(val) && Math.abs(val) < 1e15 ? '' + val : php.strval(val);
    return null;
  }

  /**
   * What a hole's text node shows after a render with val: its text, or nothing when it held markup. Patches compare
   * with this rather than read nodeValue: reading text the page set makes the browser copy it into a new string
   * each time, which costs more than the write it would save.
   */
  function shownText(val) {
    const text = holeText(val);
    return text === null ? '' : text;
  }

  function createTpl(v, mounts) {
    let tpl = v.tpl;
    if (tpl.svg !== svgNs) v.tpl = tpl = getTpl(tpl.src, svgNs);
    const el = (v.el = tpl.root.cloneNode(true));
    const parts = tpl.parts;
    const gets = tpl.gets;
    const vals = v.vals;
    const nodes = (v.nodes = new Array(parts.length));
    const holes = (v.holes = tpl.holes ? new Array(parts.length) : null);
    for (let i = 0; i < parts.length; i++) nodes[i] = gets[i](el); // before any hole's markup moves them
    for (let i = 0; i < parts.length; i++) {
      const part = parts[i];
      const node = nodes[i];
      const val = vals[i];
      if (part[1] === 0) {
        // A new element has none of these attributes yet
        if (val === null || val === undefined || val === false || (val === '' && part[2] === 'class')) continue;
        applyAttr(node, part[2], val);
      } else if (part[1] === 1) {
        setHandler(node, part[2], val, v.ctx); // handlers in markup are always arrow functions
      } else {
        const text = holeText(val);
        if (text !== null) {
          if (text !== '') node.nodeValue = text;
          holes[i] = null;
        } else {
          const list = [];
          add(list, val);
          insertAll(node.parentNode, list, node, mounts);
          holes[i] = list;
        }
      }
    }
    return el;
  }

  function patchTpl(old, v, mounts) {
    v.el = old.el;
    v.tpl = old.tpl; // built for where it is: inside an <svg> or not
    const parts = v.tpl.parts;
    const nodes = (v.nodes = old.nodes);
    const holes = (v.holes = old.holes);
    const a = old.vals;
    const b = v.vals;
    for (let i = 0; i < parts.length; i++) {
      const val = b[i];
      const prev = a[i];
      const part = parts[i];
      if (part[1] === 0) {
        if (val !== prev || (val !== null && typeof val === 'object')) applyAttr(nodes[i], part[2], val);
      } else if (part[1] === 1) {
        setHandler(nodes[i], part[2], val, v.ctx);
      } else if (val !== prev || (val !== null && typeof val === 'object')) {
        const node = nodes[i];
        const text = holeText(val);
        const list = holes[i];
        if (text !== null) {
          if (list) {
            for (let j = 0; j < list.length; j++) remove(node.parentNode, list[j]);
            holes[i] = null;
          }
          if (text !== shownText(prev)) node.nodeValue = text;
        } else {
          const next = [];
          add(next, val);
          if (list) {
            patchChildren(node.parentNode, list, next, node, node, mounts);
          } else {
            node.nodeValue = '';
            insertAll(node.parentNode, next, node, mounts);
          }
          holes[i] = next;
        }
      }
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Handlers live in el.__lynOn, called by one listener per event, so patching an element swaps them

  function isEvent(name, val) {
    return typeof val === 'function' && name.length > 2 && name[0] === 'o' && name[1] === 'n' && name[2] >= 'A' && name[2] <= 'Z';
  }

  const eventNames = new Map(); // onClick => click
  function eventName(name) {
    let ev = eventNames.get(name);
    if (ev === undefined) {
      ev = name.slice(2).toLowerCase();
      ev = EVENT_ALIASES[ev] || ev;
      eventNames.set(name, ev);
    }
    return ev;
  }

  // Markup is only built while an island renders its blocks, so every handler has that island's context
  function call(el, fn, arg, where) {
    const ctx = el.__lynCtx;
    return runHandler(fn, [ctx.state, ctx.props, arg], ctx.component, where);
  }

  function dispatch(e) {
    const el = e.currentTarget;
    const fn = el.__lynOn[e.type]; // null once a re-render took the handler away
    return fn ? call(el, fn, e, e.type + ' handler') : undefined;
  }

  function setHandler(el, name, fn, ctx) {
    el.__lynCtx = ctx;
    if (name === 'onMount') {
      el.__lynMount = fn; // run once the element is in the page
      return;
    }
    const ev = eventName(name);
    const on = el.__lynOn || (el.__lynOn = {});
    if (!(ev in on)) el.addEventListener(ev, dispatch);
    on[ev] = fn;
  }

  function dropHandler(el, name) {
    if (name === 'onMount') return;
    el.__lynOn[eventName(name)] = null;
  }

  function runMounts(mounts) {
    for (let i = 0; i < mounts.length; i++) {
      const el = mounts[i];
      mount(el, (target) => call(el, el.__lynMount, target, 'onMount'));
    }
  }

  // ---------------------------------------------------------------------------------------------
  // Building, adopting and patching elements

  function isSelect(v) {
    return v.tag === 'select' || v.tag === 'SELECT';
  }

  /** Whether v is a <textarea value={...}>: its value is its text, as on the server, and children don't count. */
  function isFilledTextarea(v) {
    return (v.tag === 'textarea' || v.tag === 'TEXTAREA') && v.attrs && own(v.attrs, 'value');
  }

  /** What value={val} shows (see applyAttr in lyn.js). */
  function valueText(val) {
    return val === null || val === undefined || val === false ? '' : php.strval(val);
  }

  /**
   * Whether the server wrote this <input> for the same value (or checked) as val: then it stays as it is, with what
   * a visitor typed or chose before this, or the browser filled in after a reload.
   */
  function servedInput(node, name, val) {
    if (node.tagName !== 'INPUT') return false;
    if (name === 'checked') return node.defaultChecked === php.bool(val);
    return name === 'value' && !hasChoice(node) && node.defaultValue === valueText(val);
  }

  /** Whether an <input> is a checkbox or a radio button: a visitor changes its checked, not its value. */
  function hasChoice(node) {
    return node.type === 'checkbox' || node.type === 'radio';
  }

  function create(v, mounts) {
    if (v.tag === null) return (v.el = document.createTextNode(v.text));
    if (v.tag === '#tpl') return createTpl(v, mounts);
    if (v.tag === '#node') return v.el;
    if (v.tag === '#comp') return api.comp.create(v, mounts);
    const tag = v.tag;
    const svg = svgNs || tag === 'svg';
    const el = (v.el = svg ? document.createElementNS(SVG_NS, tag) : document.createElement(tag));
    const attrs = v.attrs;
    let selectValue;
    if (attrs) {
      if (own(attrs, 'data-pe-id') || own(attrs, 'html')) sawNewDom = true;
      for (const name of Object.keys(attrs)) {
        const val = attrs[name];
        if (name === 'key') continue;
        if (isEvent(name, val)) setHandler(el, name, val, v.ctx);
        else if (name === 'value' && isSelect(v)) selectValue = val; // once its options are there
        else applyAttr(el, name, val);
      }
    }
    const children = v.children;
    if (children.length > 0 && !VOID_TAGS.has(tag.toLowerCase()) && !isFilledTextarea(v)) {
      const outer = svgNs;
      svgNs = svg && tag !== 'foreignObject';
      for (let i = 0; i < children.length; i++) el.appendChild(create(children[i], mounts));
      svgNs = outer;
    }
    if (selectValue !== undefined) applyAttr(el, 'value', selectValue);
    if (el.__lynMount) mounts.push(el);
    return el;
  }

  /** create(v), for a place in parent. */
  function createIn(parent, v, mounts) {
    const outer = svgNs;
    svgNs = inSvg(parent);
    const el = create(v, mounts);
    svgNs = outer;
    return el;
  }

  function canAdopt(node, v) {
    if (v.tag === null) return node.nodeType === 3;
    if (node.nodeType !== 1) return false;
    if (v.tag === '#comp') return node.hasAttribute('data-pe-s'); // (see ComponentContext::wrapPlain)
    if (node.tagName.toUpperCase() !== v.tag.toUpperCase()) return false; // never for '#tpl' and '#node'
    const type = v.attrs && v.attrs.type !== undefined && v.attrs.type !== null ? php.strval(v.attrs.type) : '';
    return (node.getAttribute('type') || '') === type;
  }

  /** Where the focused element is inside node (child element positions), or null if it isn't in there. */
  function focusPath(node) {
    const active = document.activeElement;
    if (!active || active === document.body || !node.contains(active)) return null;
    const path = [];
    for (let el = active; el !== node; el = el.parentElement) {
      let i = 0;
      for (let sib = el.previousElementSibling; sib; sib = sib.previousElementSibling) i++;
      path.unshift(i);
    }
    return path;
  }

  /** Focuses the element at path in node, the one that took the place of the focused one (if there is one). */
  function refocus(node, path) {
    let el = node && node.nodeType === 1 ? node : null; // not a row that's gone, nor text where the element was
    for (let i = 0; i < path.length && el; i++) el = el.children[path[i]];
    if (el) el.focus();
  }

  /** The first render: makes a server-rendered node match v, keeping it (and its focus, caret, scroll). */
  function adopt(node, v, mounts) {
    if (v.tag === '#comp') {
      api.comp.adopt(node, v, mounts);
      return;
    }
    v.el = node;
    if (v.tag === null) {
      if (!keepsServerText(node.nodeValue, v.text)) node.nodeValue = v.text;
      return;
    }
    const attrs = v.attrs || {};
    for (const { name } of Array.from(node.attributes)) {
      // (data-pe-html: the server's mark of html={...}, as applyAttr makes it)
      if (!own(attrs, name) && !(name === 'data-pe-html' && own(attrs, 'html'))) node.removeAttribute(name);
    }
    // The text of a filled <textarea> is its value until something sets one: it stays, and so does what a visitor
    // typed before this, when the server wrote the text for the same value
    const filled = isFilledTextarea(v);
    let selectValue;
    for (const name of Object.keys(attrs)) {
      const val = attrs[name];
      if (name === 'key') continue;
      if (isEvent(name, val)) {
        setHandler(node, name, val, v.ctx);
      } else if (name === 'value' && isSelect(v)) {
        selectValue = val;
      } else if (name === 'value' && filled) {
        node.__lynAttr_value = true;
        if (node.defaultValue !== valueText(val).replace(/\r\n?/g, '\n')) applyAttr(node, name, val);
      } else if (name === 'html') {
        node.__lynHtml = valueText(val); // the server put it in
      } else {
        // The server writes value and checked as attributes: keep those in step on later patches too
        if ((name === 'value' || name === 'checked') && node.hasAttribute(name)) node['__lynAttr_' + name] = true;
        if (!servedInput(node, name, val)) applyAttr(node, name, val);
      }
    }
    if (attrs.html === undefined && !filled && !VOID_TAGS.has(v.tag.toLowerCase())) {
      adoptChildren(node, null, null, v.children, mounts);
    }
    if (selectValue !== undefined) applyAttr(node, 'value', selectValue);
    if (node.__lynMount) mounts.push(node);
  }

  /** Matches the nodes of parent between after and end (exclusive) with vnodes, by position. */
  function adoptChildren(parent, after, end, vnodes, mounts) {
    let cur = after ? after.nextSibling : parent.firstChild;
    for (let i = 0; i < vnodes.length; i++) {
      const v = vnodes[i];
      if (v.tag === null) {
        let to = i + 1;
        while (to < vnodes.length && vnodes[to].tag === null) to++;
        cur = adoptText(parent, cur, end, vnodes, i, to);
        i = to - 1;
      } else if (cur && cur !== end && canAdopt(cur, v)) {
        const next = cur.nextSibling; // (a component may put its own node in cur's place)
        adopt(cur, v, mounts);
        cur = next;
      } else if (cur && cur !== end) {
        const next = cur.nextSibling;
        const focus = focusPath(cur);
        const el = createIn(parent, v, mounts);
        if (v.tag === '#tpl') keepServed([cur], [el]); // (as adoptList keeps it in its rows)
        parent.replaceChild(el, cur);
        unmount(cur);
        if (focus) refocus(el, focus);
        cur = next;
      } else {
        parent.insertBefore(createIn(parent, v, mounts), end);
      }
    }
    while (cur && cur !== end) {
      const next = cur.nextSibling;
      parent.removeChild(cur);
      unmount(cur);
      cur = next;
    }
  }

  /**
   * Matches the text vnodes from to to (exclusive), next to each other, with the server's node cur. The server
   * writes them as one text node, or none when they are all empty: each vnode gets a node of its own, split from
   * it, so a later change patches only its piece. The pieces keep the server's text as serverPieces() says.
   * Returns the node after theirs.
   */
  function adoptText(parent, cur, end, vnodes, from, to) {
    const texts = [];
    for (let i = from; i < to; i++) texts.push(vnodes[i].text);
    if (cur && cur !== end && cur.nodeType === 3) {
      const server = cur.nodeValue;
      const pieces = serverPieces(server, texts) || texts;
      const shown = pieces.join('');
      if (shown !== server) cur.nodeValue = shown;
      let node = cur;
      for (let i = from; i < to - 1; i++) {
        vnodes[i].el = node;
        node = node.splitText(pieces[i - from].length);
      }
      vnodes[to - 1].el = node;
      return node.nextSibling;
    }
    for (let i = from; i < to; i++) parent.insertBefore(create(vnodes[i], null), cur);
    // Text where the server wrote an element (a page out of date): the text takes the element's place
    if (texts.join('') === '' || !cur || cur === end) return cur;
    const next = cur.nextSibling;
    parent.removeChild(cur);
    unmount(cur);
    return next;
  }

  function same(a, b) {
    if (a.tag !== b.tag || a.key !== b.key) return false;
    if (a.tag === null) return true;
    if (a.tag === '#node') return a.el === b.el;
    if (a.tag === '#tpl') return a.tpl.src === b.tpl.src; // b's may be built for elsewhere (see createTpl)
    if (a.tag === '#comp') return a.tpl.name === b.tpl.name; // (a hot reload brings new code for the same one)
    // What a <textarea> shows once a value was set isn't its children any more: without value={...} it is another one
    if (!isFilledTextarea(a) !== !isFilledTextarea(b)) return false;
    const ta = a.attrs && a.attrs.type !== undefined ? a.attrs.type : undefined;
    const tb = b.attrs && b.attrs.type !== undefined ? b.attrs.type : undefined;
    return ta === tb;
  }

  /** Makes old's element look like v describes, touching only what changed since old. */
  function patch(old, v, mounts) {
    const el = (v.el = old.el);
    if (v.tag === null) {
      if (old.text !== v.text) el.nodeValue = v.text;
      return;
    }
    if (v.tag === '#node') return;
    if (v.tag === '#tpl') {
      patchTpl(old, v, mounts);
      return;
    }
    if (v.tag === '#comp') {
      api.comp.patch(old, v, mounts);
      return;
    }
    const a = old.attrs;
    const b = v.attrs;
    let selectValue;
    let props = false;
    if (b) {
      if (own(b, 'data-pe-id') || own(b, 'html')) sawNewDom = true;
      for (const name of Object.keys(b)) {
        const val = b[name];
        if (name === 'key') continue;
        if (isEvent(name, val)) {
          setHandler(el, name, val, v.ctx);
        } else if (name === 'value' || name === 'checked') {
          props = true; // after the children, and compared with the DOM, so typing isn't disturbed
          if (name === 'value' && isSelect(v)) selectValue = val;
        } else if (val !== null && typeof val === 'object') {
          applyAttr(el, name, val); // a style or class map: a new object each render
        } else if (!a || a[name] !== val) {
          applyAttr(el, name, val);
        }
      }
    }
    if (a) {
      for (const name of Object.keys(a)) {
        if (name === 'key' || (b && own(b, name))) continue;
        if (isEvent(name, a[name])) dropHandler(el, name);
        else applyAttr(el, name, null);
        if (name === 'html') el.removeAttribute('data-pe-html'); // its children are the component's again
      }
    }
    // With html={...} the string is the content; without it (again), the children are
    if (!(b && b.html !== undefined) && !isFilledTextarea(v)) patchChildren(el, old.children, v.children, null, null, mounts);
    if (props) {
      if (selectValue !== undefined) {
        applyAttr(el, 'value', selectValue);
      } else if (own(b, 'value')) {
        applyAttr(el, 'value', b.value);
        if (el.__lynAttr_value) {
          const next = valueText(b.value);
          if (isFilledTextarea(v)) {
            if (el.defaultValue !== next) el.defaultValue = next; // what a form's reset brings back
          } else if (el.getAttribute('value') !== next) {
            el.setAttribute('value', next);
          }
        }
      }
      if (own(b, 'checked')) {
        applyAttr(el, 'checked', b.checked);
        if (el.__lynAttr_checked && !php.bool(b.checked)) el.removeAttribute('checked');
      }
    }
  }

  function remove(parent, v) {
    parent.removeChild(v.el);
    unmount(v.el);
  }

  /**
   * Updates the children of parent from oldCh to newCh. A block's list sits between two markers (start and
   * before); an element's children fill it (start and before null).
   */
  function patchChildren(parent, oldCh, newCh, start, before, mounts) {
    if (newCh.length === 0) {
      clear(parent, oldCh, start, before);
      return;
    }
    if (oldCh.length === 0) {
      insertAll(parent, newCh, before, mounts);
      return;
    }
    if (hasKeys(oldCh) || hasKeys(newCh)) {
      if (keepingFocus(parent, () => patchKeyed(parent, oldCh, newCh, start, before, mounts))) return;
    }
    // By position
    const common = Math.min(oldCh.length, newCh.length);
    for (let i = 0; i < common; i++) {
      const o = oldCh[i];
      const n = newCh[i];
      if (same(o, n)) {
        patch(o, n, mounts);
      } else {
        parent.replaceChild(createIn(parent, n, mounts), o.el);
        unmount(o.el);
      }
    }
    for (let i = common; i < newCh.length; i++) parent.insertBefore(createIn(parent, newCh[i], mounts), before);
    for (let i = common; i < oldCh.length; i++) remove(parent, oldCh[i]);
  }

  /** Removes all of oldCh: one DOM operation when the list fills its parent. */
  function clear(parent, oldCh, start, before) {
    if (oldCh.length === 0) return;
    const fills = start ? (parent.firstChild === start && parent.lastChild === before) : true;
    if (fills && oldCh.length > 8) {
      for (let i = 0; i < oldCh.length; i++) unmount(oldCh[i].el);
      parent.textContent = '';
      if (start) {
        parent.appendChild(start);
        parent.appendChild(before);
      }
      return;
    }
    for (let i = 0; i < oldCh.length; i++) remove(parent, oldCh[i]);
  }

  /** Builds newCh off the page and puts it before before (null: at the end). */
  function insertAll(parent, newCh, before, mounts) {
    const outer = svgNs;
    svgNs = inSvg(parent);
    if (newCh.length > 1) {
      const f = document.createDocumentFragment();
      for (let i = 0; i < newCh.length; i++) f.appendChild(create(newCh[i], mounts));
      parent.insertBefore(f, before);
    } else {
      for (let i = 0; i < newCh.length; i++) parent.insertBefore(create(newCh[i], mounts), before);
    }
    svgNs = outer;
  }

  function hasKeys(list) {
    for (let i = 0; i < list.length; i++) {
      if (list[i].key !== undefined) return true;
    }
    return false;
  }

  /**
   * Runs fn, which moves rows inside parent, keeping the focus where it was. A browser takes the focus away from an
   * element that is moved (or that a moved row holds), and a keyed row keeps its focus and caret when it moves.
   */
  function keepingFocus(parent, fn) {
    const active = document.activeElement;
    if (!active || active === document.body || typeof parent.contains !== 'function' || !parent.contains(active)) return fn();
    let caret = null;
    try {
      if (typeof active.selectionStart === 'number') caret = [active.selectionStart, active.selectionEnd, active.selectionDirection];
    } catch (_) { /* (an input type without a caret) */ }
    try {
      return fn();
    } finally {
      // Not a row that went away: nothing else takes its focus
      if (document.activeElement !== active && active.isConnected && typeof active.focus === 'function') {
        active.focus({ preventScroll: true });
        if (caret && typeof active.setSelectionRange === 'function') {
          try {
            active.setSelectionRange(caret[0], caret[1], caret[2] || undefined);
          } catch (_) { /* (as above) */ }
        }
      }
    }
  }

  /** key={...} lists: rows keep their elements and move with their data. False if keys repeat. */
  function patchKeyed(parent, oldCh, newCh, start, before, mounts) {
    // Children without a key are matched by their position among the others
    const keyOf = (v, i) => (v.key !== undefined ? v.key : '\u0000' + i);
    let os = 0;
    let ns = 0;
    let oe = oldCh.length - 1;
    let ne = newCh.length - 1;
    while (os <= oe && ns <= ne && keyOf(oldCh[os], os) === keyOf(newCh[ns], ns) && same(oldCh[os], newCh[ns])) {
      patch(oldCh[os++], newCh[ns++], mounts);
    }
    while (os <= oe && ns <= ne && keyOf(oldCh[oe], oe) === keyOf(newCh[ne], ne) && same(oldCh[oe], newCh[ne])) {
      patch(oldCh[oe--], newCh[ne--], mounts);
    }
    const refAfter = (j) => (j + 1 < newCh.length ? newCh[j + 1].el : before);
    if (os > oe) {
      const ref = refAfter(ne);
      for (let i = ns; i <= ne; i++) parent.insertBefore(createIn(parent, newCh[i], mounts), ref);
      return true;
    }
    if (ns > ne) {
      for (let i = os; i <= oe; i++) remove(parent, oldCh[i]);
      return true;
    }

    const keyToNew = new Map();
    for (let i = ns; i <= ne; i++) {
      const k = keyOf(newCh[i], i);
      if (keyToNew.has(k)) return false;
      keyToNew.set(k, i);
    }
    if (os === 0 && oe === oldCh.length - 1) {
      let kept = false;
      for (let i = os; i <= oe && !kept; i++) kept = keyToNew.has(keyOf(oldCh[i], i));
      if (!kept) {
        // Every row is new: drop the old ones at once and build the new ones off the page
        clear(parent, oldCh, start, before);
        insertAll(parent, newCh, before, mounts);
        return true;
      }
    }
    const count = ne - ns + 1;
    const newToOld = new Int32Array(count).fill(-1);
    let moved = false;
    let last = 0;
    for (let i = os; i <= oe; i++) {
      const o = oldCh[i];
      const j = keyToNew.get(keyOf(o, i));
      if (j === undefined || newToOld[j - ns] !== -1 || !same(o, newCh[j])) {
        remove(parent, o);
        continue;
      }
      newToOld[j - ns] = i;
      if (j < last) moved = true;
      else last = j;
      patch(o, newCh[j], mounts);
    }
    const stay = moved ? increasing(newToOld) : null;
    let s = stay ? stay.length - 1 : -1;
    for (let i = count - 1; i >= 0; i--) {
      const j = i + ns;
      const v = newCh[j];
      if (newToOld[i] === -1) {
        parent.insertBefore(createIn(parent, v, mounts), refAfter(j));
      } else if (moved) {
        if (s >= 0 && stay[s] === i) s--;
        else parent.insertBefore(v.el, refAfter(j));
      }
    }
    return true;
  }

  /** Positions of a longest increasing run of a (entries of -1 skipped): the rows that don't have to move. */
  function increasing(a) {
    const prev = new Int32Array(a.length);
    const tails = [];
    for (let i = 0; i < a.length; i++) {
      const x = a[i];
      if (x === -1) continue;
      let lo = 0;
      let hi = tails.length;
      while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (a[tails[mid]] < x) lo = mid + 1;
        else hi = mid;
      }
      prev[i] = lo > 0 ? tails[lo - 1] : -1;
      tails[lo] = i;
    }
    const out = new Array(tails.length);
    let k = tails[tails.length - 1]; // called only when rows moved, so some were kept
    for (let i = tails.length - 1; i >= 0; i--) {
      out[i] = k;
      k = prev[k];
    }
    return out;
  }

  // ---------------------------------------------------------------------------------------------
  // Keyed lists: compiled row templates with flat value diffs and delegated row events

  /**
   * deps: what the rows read from outside themselves, or null when a row can show something else for the same
   * values; same(a, b): whether two items hold the same values where the rows read them (null: anywhere).
   */
  function ListDesc(src, items, keyFn, fillFn, handlers, ctx, deps, same) {
    this.src = src;
    this.items = items;
    this.keyFn = keyFn;
    this.fillFn = fillFn;
    this.handlers = handlers;
    this.ctx = ctx;
    this.deps = deps;
    this.same = same;
  }

  const l = function (src, items, keyFn, fillFn, handlers, deps, same) {
    return new ListDesc(src, items, keyFn, fillFn, handlers, activeContext, deps ? deps() : null, same || null);
  };

  /** Whether two state values hold the same thing (state is JSON: lists, maps and scalars). */
  function equal(a, b) {
    if (a === b) return true;
    if (a === null || b === null || typeof a !== 'object' || typeof b !== 'object') return false;
    if (Array.isArray(a)) {
      if (!Array.isArray(b) || a.length !== b.length) return false;
      for (let i = 0; i < a.length; i++) {
        if (!equal(a[i], b[i])) return false;
      }
      return true;
    }
    if (!isPlainObject(a) || !isPlainObject(b)) return false; // (any other object: only itself)
    const ka = Object.keys(a);
    const kb = Object.keys(b);
    if (ka.length !== kb.length) return false;
    for (let i = 0; i < ka.length; i++) {
      if (ka[i] !== kb[i] || !equal(a[ka[i]], b[ka[i]])) return false;
    }
    return true;
  }

  /**
   * Whether next shows what prev showed at tick `at`: the same value, unchanged since, or a copy of prev as it
   * was then (a handler's $rows = array_filter(...) and a server's answer bring copies of the rows they keep).
   */
  function unchanged(next, prev, at, same) {
    if (next === prev) return next === null || typeof next !== 'object' || !writes.since(next, at);
    return next !== null && typeof next === 'object' && prev !== null && typeof prev === 'object'
      && !writes.since(prev, at) && (same ? same(next, prev) : equal(next, prev));
  }

  /** Whether the values rows read from outside (deps) are the ones of the render at tick `at`, unchanged since. */
  function sameDeps(prev, next, at) {
    if (!prev || next === null || prev.length !== next.length) return false; // (none yet: the first render)
    for (let i = 0; i < next.length; i++) {
      if (!unchanged(next[i], prev[i], at, null)) return false;
    }
    return true;
  }

  /**
   * Notes the render of a list, and whether its rows can keep their nodes when their item shows what it showed
   * (see keep()): when nothing else they read changed, and the same code renders them.
   */
  function startRender(slot, list) {
    slot.prevAt = slot.at;
    slot.at = writes.now();
    slot.same = sameDeps(slot.deps, list.deps, slot.prevAt);
    slot.deps = list.deps;
    slot.sameItem = list.same;
  }

  /** Whether a row can stay as it is: item shows what the one it showed (prev) showed at the last render. */
  function keep(slot, item, prev) {
    return slot.same && unchanged(item, prev, slot.prevAt, slot.sameItem);
  }

  /**
   * A list's items as an array. State is read without its proxy: rows only read their item (a handler copies it
   * before writing to it), and a proxy costs a trap and a lookup for each row on every render.
   */
  function normalizeItems(listed) {
    const items = raw(listed);
    if (Array.isArray(items)) return items;
    return isPlainObject(items) ? php.values(items) : []; // a PHP array with keys (in their order), or nothing to list
  }

  function listToVNodes(list) {
    const tpl = getTpl(list.src);
    if (!tpl.fullSrc) {
      const d = JSON.parse(list.src);
      if (d.events) {
        for (let i = 0; i < d.events.length; i++) {
          const ev = d.events[i][1];
          d.parts.push([d.events[i][0], 1, 'on' + ev[0].toUpperCase() + ev.slice(1)]);
        }
        delete d.events;
      }
      tpl.fullSrc = JSON.stringify(d);
    }
    const fullTpl = getTpl(tpl.fullSrc);
    const items = normalizeItems(list.items);
    const K = tpl.parts.length;
    const H = tpl.events ? tpl.events.length : 0;
    const out = new Array(items.length);
    const tmp = tpl.tmp;
    for (let i = 0; i < items.length; i++) {
      const item = items[i];
      if (list.fillFn) list.fillFn(item, tmp, 0);
      const vals = new Array(K + H);
      for (let k = 0; k < K; k++) vals[k] = tmp[k];
      for (let h = 0; h < H; h++) {
        const fn = list.handlers[h];
        vals[K + h] = (s, p, e) => fn(s, p, e, item);
      }
      const k = list.keyFn(item);
      const v = new VNode('#tpl', null, null, k !== undefined && k !== null ? k : undefined, null, list.ctx);
      v.tpl = fullTpl;
      v.vals = vals;
      out[i] = v;
    }
    return out;
  }

  const NON_BUBBLING = new Set([
    'focus', 'blur', 'mouseenter', 'mouseleave', 'pointerenter', 'pointerleave',
    'scroll', 'load', 'error'
  ]);

  // The listener is only added with its map, and an event's target and the nodes above it are elements.
  // data-pe-re inside html={...} content came with that HTML, which sanitizers keep, not from Lyn: the walk starts at
  // the outermost element that holds such content, or a click there could run any handler of the row (its delete)
  function delegatedDispatch(e) {
    const parent = e.currentTarget;
    const map = parent.__lynDel.get(e.type);
    let cur = e.target;
    for (let up = closestOf(cur, '[data-pe-html]'); up && up !== parent && parent.contains(up);) {
      cur = up;
      const above = parentElementOf(up);
      up = above ? closestOf(above, '[data-pe-html]') : null;
    }
    while (cur && cur !== parent && !e.cancelBubble) {
      const attr = cur.getAttribute('data-pe-re');
      if (attr) {
        if (attr.indexOf(' ') < 0) {
          const c1 = attr.indexOf(':');
          if (attr.slice(0, c1) === e.type) {
            const c2 = attr.indexOf(':', c1 + 1);
            const slots = map.get(Number(attr.slice(c1 + 1, c2)));
            if (slots) invokeRowHandler(parent, cur, slots, Number(attr.slice(c2 + 1)), e);
          }
        } else {
          const tokens = attr.split(' ');
          for (let i = 0; i < tokens.length && !e.cancelBubble; i++) {
            const p = tokens[i].split(':');
            if (p[0] === e.type) {
              const slots = map.get(Number(p[1]));
              if (slots) invokeRowHandler(parent, cur, slots, Number(p[2]), e);
            }
          }
        }
      }
      cur = parentElementOf(cur);
    }
  }

  /** Runs the handler of the row targetEl is in: of the list (slots showing this template here) that has it. */
  function invokeRowHandler(parent, targetEl, slots, hIdx, e) {
    let rowEl = targetEl;
    while (parentElementOf(rowEl) !== parent) rowEl = parentElementOf(rowEl);
    for (let i = 0; i < slots.length; i++) {
      const slot = slots[i];
      const idx = slot.els ? slot.els.indexOf(rowEl) : -1; // els is null once the block shows something else
      if (idx < 0) continue;
      const ctx = slot.ctx;
      runHandler(slot.handlers[hIdx], [ctx.state, ctx.props, e, slot.items[idx]], ctx.component, e.type + ' handler');
      return;
    }
  }

  function ensureDelegated(parent, tpl, slot) {
    let del = parent.__lynDel;
    if (!del) del = parent.__lynDel = new Map();
    const types = tpl.eventTypes;
    for (let i = 0; i < types.length; i++) {
      const ev = types[i];
      let byTpl = del.get(ev);
      if (!byTpl) {
        byTpl = new Map();
        del.set(ev, byTpl);
        parent.addEventListener(ev, delegatedDispatch, NON_BUBBLING.has(ev));
      }
      // Two lists of the same row markup can share a parent: each keeps its own rows and handlers
      const slots = byTpl.get(tpl.id);
      if (!slots) byTpl.set(tpl.id, [slot]);
      else if (slots.indexOf(slot) < 0) slots.push(slot);
    }
  }

  /** The nodes of a row's parts, found once (call it before a hole's markup goes in). */
  function rowNodesOf(slot, rowIdx, el, tpl) {
    if (!slot.rowNodes) slot.rowNodes = new Array(slot.els.length).fill(null);
    return slot.rowNodes[rowIdx] || (slot.rowNodes[rowIdx] = tpl.gets.map((g) => g(el)));
  }

  function setRowHole(slot, rowIdx, el, tpl, k, list) {
    if (!slot.holes) slot.holes = new Array(slot.els.length).fill(null);
    let rowHoles = slot.holes[rowIdx];
    if (!rowHoles) rowHoles = slot.holes[rowIdx] = {};
    rowHoles[k] = list;
    rowNodesOf(slot, rowIdx, el, tpl);
  }

  function createRow(tpl, item, rowIdx, fillFn, vals, off, slot, mounts) {
    const el = tpl.root.cloneNode(true);
    const K = tpl.parts.length;
    if (K > 0) {
      fillFn(item, vals, off);
      const gets = tpl.gets;
      const pKinds = tpl.pKinds;
      const pNames = tpl.pNames;
      let rn = tpl.shifts ? rowNodesOf(slot, rowIdx, el, tpl) : null;
      for (let k = 0; k < K; k++) {
        const v = vals[off + k];
        const kind = pKinds[k];
        if (kind === 0) {
          // Kind 0 is a class on an HTML element (see Template), whose className is a string
          if (typeof v === 'string') {
            if (v !== '') (rn ? rn[k] : gets[k](el)).className = v;
          } else if (v !== null && v !== undefined && v !== false) {
            applyAttr(rn ? rn[k] : gets[k](el), 'class', v);
          }
        } else if (kind === 1) {
          if (v !== null && v !== undefined && v !== false) {
            applyAttr(rn ? rn[k] : gets[k](el), pNames[k], v);
          }
        } else {
          if (typeof v === 'string') {
            if (v !== '') (rn ? rn[k] : gets[k](el)).nodeValue = v;
          } else if (typeof v === 'number') {
            (rn ? rn[k] : gets[k](el)).nodeValue = Number.isInteger(v) && Math.abs(v) < 1e15 ? '' + v : php.strval(v);
          } else if (v !== null && v !== undefined && typeof v !== 'boolean') {
            // Markup (elements, lists): what's left once text, numbers and empty values are out
            const node = rn ? rn[k] : gets[k](el);
            setRowHole(slot, rowIdx, el, tpl, k, null);
            rn = slot.rowNodes[rowIdx];
            const list = [];
            add(list, v);
            insertAll(node.parentNode, list, node, mounts);
            slot.holes[rowIdx][k] = list;
          }
        }
      }
    }
    return el;
  }

  function patchRowAt(el, rowIdx, tpl, item, fillFn, vals, tmp, slot, mounts) {
    const K = tpl.parts.length;
    if (K === 0) return;
    fillFn(item, tmp, 0);
    const off = rowIdx * K;
    const gets = tpl.gets;
    const pKinds = tpl.pKinds;
    const pNames = tpl.pNames;
    let rn = slot.rowNodes ? slot.rowNodes[rowIdx] : null;
    for (let k = 0; k < K; k++) {
      const v = tmp[k];
      const prev = vals[off + k];
      if (v === prev && (v === null || typeof v !== 'object')) continue;
      vals[off + k] = v;
      const kind = pKinds[k];
      if (kind === 0) {
        const n = rn ? rn[k] : gets[k](el);
        if (typeof v === 'string') {
          if (v === '') n.removeAttribute('class');
          else n.className = v;
        } else {
          applyAttr(n, 'class', v);
        }
      } else if (kind === 1) {
        applyAttr(rn ? rn[k] : gets[k](el), pNames[k], v);
      } else {
        const node = rn ? rn[k] : gets[k](el);
        const rowHoles = slot.holes && slot.holes[rowIdx];
        const oldList = rowHoles ? rowHoles[k] : null;
        if (typeof v === 'string') {
          if (oldList) {
            for (let j = 0; j < oldList.length; j++) remove(node.parentNode, oldList[j]);
            rowHoles[k] = null;
          }
          if (v !== shownText(prev)) node.nodeValue = v; // (see shownText())
        } else if (typeof v === 'number') {
          if (oldList) {
            for (let j = 0; j < oldList.length; j++) remove(node.parentNode, oldList[j]);
            rowHoles[k] = null;
          }
          const t = Number.isInteger(v) && Math.abs(v) < 1e15 ? '' + v : php.strval(v);
          if (t !== shownText(prev)) node.nodeValue = t;
        } else {
          const text = holeText(v);
          if (text !== null) {
            if (oldList) {
              for (let j = 0; j < oldList.length; j++) remove(node.parentNode, oldList[j]);
              rowHoles[k] = null;
            }
            if (text !== shownText(prev)) node.nodeValue = text;
          } else {
            setRowHole(slot, rowIdx, el, tpl, k, null); // records the row's nodes, before its markup moves them
            rn = slot.rowNodes[rowIdx];
            const next = [];
            add(next, v);
            if (oldList) {
              patchChildren(node.parentNode, oldList, next, node, node, mounts);
            } else {
              node.nodeValue = '';
              insertAll(node.parentNode, next, node, mounts);
            }
            slot.holes[rowIdx][k] = next;
          }
        }
      }
    }
  }

  function swapRowData(vals, K, a, b, holes, rowNodes) {
    if (K > 0) {
      const oa = a * K;
      const ob = b * K;
      for (let k = 0; k < K; k++) {
        const t = vals[oa + k];
        vals[oa + k] = vals[ob + k];
        vals[ob + k] = t;
      }
    }
    if (holes) {
      const th = holes[a];
      holes[a] = holes[b];
      holes[b] = th;
    }
    if (rowNodes) {
      const tn = rowNodes[a];
      rowNodes[a] = rowNodes[b];
      rowNodes[b] = tn;
    }
  }

  function clearBetween(parent, start, end, els) {
    const fills = parent.firstChild === start && parent.lastChild === end;
    if (fills && els && els.length > 8) {
      for (let i = 0; i < els.length; i++) unmount(els[i]);
      parent.textContent = '';
      parent.appendChild(start);
      parent.appendChild(end);
      return;
    }
    let cur = start.nextSibling;
    while (cur && cur !== end) {
      const next = cur.nextSibling;
      parent.removeChild(cur);
      unmount(cur);
      cur = next;
    }
  }

  function fillNewList(parent, slot, tpl, items, keyFn, fillFn, mounts) {
    const len = items.length;
    const K = tpl.parts.length;
    const els = (slot.els = new Array(len));
    const keys = (slot.keys = new Array(len));
    const vals = (slot.vals = new Array(len * K));
    const keptItems = (slot.items = new Array(len));
    slot.holes = null;
    slot.rowNodes = null;

    const fills = parent.firstChild === slot.start && parent.lastChild === slot.end;
    const host = fills && len > 500 && parent.parentNode;
    if (host) {
      const next = parent.nextSibling;
      parent.remove();
      for (let i = 0; i < len; i++) {
        const item = items[i];
        keys[i] = keyFn(item);
        keptItems[i] = item;
        const el = (els[i] = createRow(tpl, item, i, fillFn, vals, i * K, slot, mounts));
        parent.insertBefore(el, slot.end);
      }
      host.insertBefore(parent, next);
    } else if (len > 1) {
      const f = document.createDocumentFragment();
      for (let i = 0; i < len; i++) {
        const item = items[i];
        keys[i] = keyFn(item);
        keptItems[i] = item;
        const el = (els[i] = createRow(tpl, item, i, fillFn, vals, i * K, slot, mounts));
        f.appendChild(el);
      }
      parent.insertBefore(f, slot.end);
    } else {
      for (let i = 0; i < len; i++) {
        const item = items[i];
        keys[i] = keyFn(item);
        keptItems[i] = item;
        const el = (els[i] = createRow(tpl, item, i, fillFn, vals, i * K, slot, mounts));
        parent.insertBefore(el, slot.end);
      }
    }
  }

  function fallbackToVNodes(parent, slot, list, mounts) {
    const vnodes = listToVNodes(list);
    slot.deps = null;
    const oldVnodes = new Array(slot.els.length);
    for (let i = 0; i < slot.els.length; i++) {
      const v = new VNode('#node', null, null, slot.keys[i], null, null);
      v.el = slot.els[i];
      oldVnodes[i] = v;
    }
    slot.list = false;
    slot.els = null;
    slot.keys = null;
    slot.vals = null;
    slot.items = null;
    slot.holes = null;
    slot.rowNodes = null;
    slot.tpl = null;
    patchChildren(parent, oldVnodes, vnodes, slot.start, slot.end, mounts);
    slot.vnodes = vnodes;
  }

  function adoptList(parent, slot, list, mounts) {
    const tpl = getTpl(list.src, inSvg(parent));
    const items = normalizeItems(list.items);
    slot.list = true;
    slot.tpl = tpl;
    slot.handlers = list.handlers;
    slot.ctx = list.ctx;
    startRender(slot, list);
    slot.els = [];
    slot.keys = [];
    slot.vals = [];
    slot.items = [];
    slot.holes = null;
    slot.rowNodes = null;
    if (tpl.eventTypes) ensureDelegated(parent, tpl, slot);
    // The server's rows are replaced by the template's: the focused element's row and place in it, to focus its copy
    let focusRow = -1;
    let focus = null;
    // (the server writes rows next to each other: each node is a row)
    const served = [];
    for (let cur = slot.start.nextSibling, i = 0; cur !== slot.end; cur = cur.nextSibling, i++) {
      served.push(cur);
      if (focusRow < 0 && (focus = focusPath(cur))) focusRow = i;
    }
    if (slot.start.nextSibling !== slot.end) clearBetween(parent, slot.start, slot.end, null);
    if (items.length > 0) fillNewList(parent, slot, tpl, items, list.keyFn, list.fillFn, mounts);
    // Each row shows the text the server wrote, as adopt() keeps it, until its values change
    if (served.length === slot.els.length) keepServed(served, slot.els);
    if (focus) refocus(slot.els[focusRow], focus); // (nothing to focus when the row is gone)
  }

  const NUMBER = /^\s*[-+]?(?:\d+\.?\d*|\.\d+)(?:[eE][-+]?\d+)?\s*$/;

  /**
   * Whether the server's text a and the browser's b are the same, or the same number written another way: PHP's
   * 1.0E+25 for 1e+25, an integer past 2^53 the browser holds rounded, a number the browser writes as b, or one
   * past 2^53 written with 15 significant digits or more (Perl's 9.00719925474099e+15). Hydration keeps the
   * server's text then, so the page doesn't change on load; text that differs otherwise (a page cached before a
   * change) is brought up to date.
   */
  function sameNumber(a, b) {
    if (a === b) return true;
    if (!NUMBER.test(a) || !NUMBER.test(b)) return false;
    const x = Number(a);
    const y = Number(b);
    if (x === y || php.strval(x) === b) return true;
    if (!(Math.abs(y) > Number.MAX_SAFE_INTEGER)) return false;
    const digits = a.trim().split(/[eE]/)[0].replace(/[-+.]/g, '').replace(/^0+/, '').length;
    return digits >= 15 && digits <= 100 && Number(y.toPrecision(digits)) === x;
  }

  const NUMBER_PIECE = '([-+]?(?:\\d+\\.?\\d*|\\.\\d+)(?:[eE][-+]?\\d+)?)';

  /**
   * The text for each of texts, the browser's text nodes where the server wrote the one text node server (mixed
   * text, like <b>{$a} {$b}</b>): texts when they join up to server; else the server's own piece for each, where
   * keepsServerText() keeps it, when server splits into pieces that line up with texts (each one that isn't a
   * number the same, a number in each number's place); else null (texts, as they don't line up). A lone text keeps
   * the server's when keepsServerText() says so. A number right before another one ({$a}{$b}) must be the same:
   * where one ends in the server's text can't be told.
   */
  function serverPieces(server, texts) {
    const n = texts.length;
    if (n === 1) return [keepsServerText(server, texts[0]) ? server : texts[0]];
    if (texts.join('') === server) return texts;
    let src = '^';
    let after = false; // whether a number comes next (past empty texts)
    const pats = new Array(n);
    for (let i = n - 1; i >= 0; i--) {
      const num = NUMBER.test(texts[i]);
      pats[i] = num && !after ? NUMBER_PIECE : '(' + texts[i].replace(/[.*+?^${}()|[\]\\]/g, '\\$&') + ')';
      if (texts[i] !== '') after = num;
    }
    src += pats.join('');
    const m = new RegExp(src + '$').exec(server);
    if (m === null) return null;
    const out = new Array(n);
    for (let i = 0; i < n; i++) out[i] = keepsServerText(m[i + 1], texts[i]) ? m[i + 1] : texts[i];
    return out;
  }

  /**
   * Whether hydration keeps the server's text a where the browser would write b. With lyn.keepServerText set (a
   * server whose formatting the browser can't always match sets it before the components' code), always: the
   * text changes only when its value does. Otherwise only for the same number (see sameNumber()).
   */
  function keepsServerText(a, b) {
    return lyn.keepServerText === true || sameNumber(a, b);
  }

  /** Copies what the server's nodes show, and what a visitor typed or chose in them, into their copies (see adopt). */
  function keepServed(served, copies) {
    const radios = []; // [server's radio button, its copy]
    for (let i = 0; i < served.length; i++) keepText(served[i], copies[i], radios);
    // Checking one unchecks the others: only in a group the server wrote for the same choice, else the state's counts
    const changed = new Set();
    for (const [from, to] of radios) if (from.defaultChecked !== to.checked) changed.add(to.name);
    for (const [from, to] of radios) if (!changed.has(to.name)) to.checked = from.checked;
  }

  /** The same for an <input>, of the same value or checked. Radio buttons are left to keepServed(). */
  function keepInput(from, to, radios) {
    if (from.type !== to.type || from.type === 'file') return; // (a script can't choose a file)
    if (from.type === 'radio') {
      radios.push([from, to]);
    } else if (hasChoice(from)) {
      if (from.defaultChecked === to.checked) to.checked = from.checked;
    } else {
      const untouched = from.cloneNode(false);
      untouched.value = from.defaultValue; // as this type shows it: a range without a value is in the middle
      if (untouched.value === to.value) to.value = from.value;
    }
  }

  /**
   * Copies the text of the server's row from into its copy to, where the two have the same shape. A run of text
   * nodes in the copy (mixed text) matches the one text node the server wrote for it, or none when all are empty.
   */
  function keepText(from, to, radios) {
    if (from.nodeType === 3 && to.nodeType === 3) {
      if (from.nodeValue !== to.nodeValue && keepsServerText(from.nodeValue, to.nodeValue)) to.nodeValue = from.nodeValue;
      return;
    }
    if (from.nodeType !== 1 || to.nodeType !== 1 || from.tagName !== to.tagName || from.hasAttribute('data-pe-html')) return;
    if (from.tagName === 'TEXTAREA') {
      // Of the same value: also what a visitor typed before this, and the text a form's reset brings back (see adopt)
      if (from.defaultValue === to.value) {
        to.__lynAttr_value = true;
        if (to.defaultValue !== from.defaultValue) to.defaultValue = from.defaultValue;
        if (from.value !== to.value) to.value = from.value;
      }
      return;
    }
    if (from.tagName === 'INPUT') {
      keepInput(from, to, radios);
      return;
    }
    const a = from.childNodes;
    const b = to.childNodes;
    const pairs = []; // [server node, first node of the copy, the node after]
    let i = 0;
    for (let j = 0; j < b.length;) {
      let k = j + 1;
      if (b[j].nodeType === 3) {
        while (k < b.length && b[k].nodeType === 3) k++;
        if (i < a.length && a[i].nodeType === 3) {
          pairs.push(a[i++], j, k);
        } else {
          for (let x = j; x < k; x++) if (b[x].nodeValue !== '') return;
        }
      } else if (i < a.length && a[i].nodeType !== 3) {
        pairs.push(a[i++], j, k);
      } else {
        return;
      }
      j = k;
    }
    if (i !== a.length) return;
    for (let p = 0; p < pairs.length; p += 3) {
      const node = pairs[p];
      const j = pairs[p + 1];
      const k = pairs[p + 2];
      if (node.nodeType !== 3) {
        keepText(node, b[j], radios);
        continue;
      }
      const texts = [];
      for (let x = j; x < k; x++) texts.push(b[x].nodeValue);
      const pieces = serverPieces(node.nodeValue, texts);
      if (pieces === null) continue;
      for (let x = j; x < k; x++) if (pieces[x - j] !== texts[x - j]) b[x].nodeValue = pieces[x - j];
    }
  }

  function patchList(parent, slot, list, mounts) {
    const tpl = getTpl(list.src, inSvg(parent));
    if (slot.tpl !== tpl) {
      clearBetween(parent, slot.start, slot.end, slot.els);
      slot.tpl = tpl;
      slot.els = [];
      slot.keys = [];
      slot.vals = [];
      slot.items = [];
      slot.holes = null;
      slot.rowNodes = null;
    }
    slot.handlers = list.handlers;
    slot.ctx = list.ctx;
    startRender(slot, list);
    if (tpl.eventTypes) ensureDelegated(parent, tpl, slot);

    const items = normalizeItems(list.items);
    const oldEls = slot.els;
    const oldLen = oldEls.length;
    const newLen = items.length;
    const keyFn = list.keyFn;
    const fillFn = list.fillFn;
    const K = tpl.parts.length;

    if (newLen === 0) {
      if (oldLen > 0) {
        clearBetween(parent, slot.start, slot.end, oldEls);
        slot.els = [];
        slot.keys = [];
        slot.vals = [];
        slot.items = [];
        slot.holes = null;
        slot.rowNodes = null;
      }
      return;
    }

    if (oldLen === 0) {
      fillNewList(parent, slot, tpl, items, keyFn, fillFn, mounts);
      return;
    }

    const oldKeys = slot.keys;
    const oldVals = slot.vals;
    const oldItems = slot.items;
    const tmp = tpl.tmp;
    let s = 0;
    let ea = oldLen;
    let eb = newLen;

    for (;;) {
      while (s < ea && s < eb) {
        const item = items[s];
        if (item === oldItems[s] && oldKeys[s] != null && keep(slot, item, item)) { // (and so is its key)
          s++;
          continue;
        }
        const nk = keyFn(item);
        if (nk === undefined || nk === null || nk !== oldKeys[s]) break;
        if (!keep(slot, item, oldItems[s])) patchRowAt(oldEls[s], s, tpl, item, fillFn, oldVals, tmp, slot, mounts);
        oldItems[s] = item;
        s++;
      }
      while (ea > s && eb > s) {
        const item = items[eb - 1];
        if (item === oldItems[ea - 1] && oldKeys[ea - 1] != null && keep(slot, item, item)) {
          ea--;
          eb--;
          continue;
        }
        const nk = keyFn(item);
        if (nk === undefined || nk === null || nk !== oldKeys[ea - 1]) break;
        if (!keep(slot, item, oldItems[ea - 1])) patchRowAt(oldEls[ea - 1], ea - 1, tpl, item, fillFn, oldVals, tmp, slot, mounts);
        oldItems[ea - 1] = item;
        ea--;
        eb--;
      }
      if (ea - s > 1 && eb - s > 1) {
        const itemA = items[s];
        const itemB = items[eb - 1];
        const nkA = keyFn(itemA);
        const nkB = keyFn(itemB);
        if (nkA !== undefined && nkA !== null && nkB !== undefined && nkB !== null && nkA === oldKeys[ea - 1] && nkB === oldKeys[s]) {
          const x = oldEls[s];
          const y = oldEls[ea - 1];
          const after = y.nextSibling;
          parent.insertBefore(y, x);
          parent.insertBefore(x, after);
          oldEls[s] = y;
          oldEls[ea - 1] = x;
          oldKeys[s] = nkA;
          oldKeys[ea - 1] = nkB;
          swapRowData(oldVals, K, s, ea - 1, slot.holes, slot.rowNodes);
          if (!keep(slot, itemA, oldItems[ea - 1])) patchRowAt(y, s, tpl, itemA, fillFn, oldVals, tmp, slot, mounts);
          if (!keep(slot, itemB, oldItems[s])) patchRowAt(x, ea - 1, tpl, itemB, fillFn, oldVals, tmp, slot, mounts);
          oldItems[s] = itemA;
          oldItems[ea - 1] = itemB;
          s++;
          ea--;
          eb--;
          continue;
        }
      }
      break;
    }

    if (s === ea && s === eb) return;

    // Only removals in [s, ea)
    if (s === eb) {
      for (let i = ea - 1; i >= s; i--) {
        parent.removeChild(oldEls[i]);
        unmount(oldEls[i]);
      }
      oldEls.splice(s, ea - s);
      oldKeys.splice(s, ea - s);
      oldItems.splice(s, ea - s);
      if (K > 0) oldVals.splice(s * K, (ea - s) * K);
      if (slot.holes) slot.holes.splice(s, ea - s);
      if (slot.rowNodes) slot.rowNodes.splice(s, ea - s);
      return;
    }

    const stop = ea < oldLen ? oldEls[ea] : slot.end;

    // Only insertions in [s, eb)
    if (s === ea) {
      const addCount = eb - s;
      const append = ea === oldLen;
      const startIdx = append ? oldLen : s;
      if (append) {
        oldEls.length = oldLen + addCount;
        oldKeys.length = oldLen + addCount;
        oldItems.length = oldLen + addCount;
        if (K > 0) oldVals.length = (oldLen + addCount) * K;
        if (slot.holes) slot.holes.length = oldLen + addCount;
        if (slot.rowNodes) slot.rowNodes.length = oldLen + addCount;
        if (addCount > 1) {
          const f = document.createDocumentFragment();
          for (let i = 0; i < addCount; i++) {
            const idx = startIdx + i;
            const item = items[s + i];
            oldKeys[idx] = keyFn(item);
            oldItems[idx] = item;
            const el = (oldEls[idx] = createRow(tpl, item, idx, fillFn, oldVals, idx * K, slot, mounts));
            f.appendChild(el);
          }
          parent.insertBefore(f, stop);
        } else {
          for (let i = 0; i < addCount; i++) {
            const idx = startIdx + i;
            const item = items[s + i];
            oldKeys[idx] = keyFn(item);
            oldItems[idx] = item;
            const el = (oldEls[idx] = createRow(tpl, item, idx, fillFn, oldVals, idx * K, slot, mounts));
            parent.insertBefore(el, stop);
          }
        }
        return;
      }
      const addEls = new Array(addCount);
      const addKeys = new Array(addCount);
      const addItems = new Array(addCount);
      const addVals = new Array(addCount * K);
      const f = addCount > 1 ? document.createDocumentFragment() : null;
      // Temporarily collect holes into slot if needed by shifting first
      if (slot.holes) slot.holes.splice(s, 0, ...new Array(addCount).fill(null));
      if (slot.rowNodes) slot.rowNodes.splice(s, 0, ...new Array(addCount).fill(null));
      for (let i = 0; i < addCount; i++) {
        const item = items[s + i];
        addKeys[i] = keyFn(item);
        addItems[i] = item;
        const el = (addEls[i] = createRow(tpl, item, s + i, fillFn, addVals, i * K, slot, mounts));
        if (f) f.appendChild(el);
        else parent.insertBefore(el, stop);
      }
      if (f) parent.insertBefore(f, stop);
      oldEls.splice(s, 0, ...addEls);
      oldKeys.splice(s, 0, ...addKeys);
      oldItems.splice(s, 0, ...addItems);
      if (K > 0) oldVals.splice(s * K, 0, ...addVals);
      return;
    }

    // Middle diff
    const midNewKeys = new Array(eb - s);
    const keyToNew = new Map();
    for (let i = s; i < eb; i++) {
      const k = keyFn(items[i]);
      if (k === undefined || k === null || keyToNew.has(k)) {
        fallbackToVNodes(parent, slot, list, mounts);
        return;
      }
      midNewKeys[i - s] = k;
      keyToNew.set(k, i);
    }

    if (s === 0 && ea === oldLen) {
      let kept = false;
      for (let i = 0; i < oldLen && !kept; i++) kept = keyToNew.has(oldKeys[i]);
      if (!kept) {
        const fills = parent.firstChild === slot.start && parent.lastChild === slot.end;
        const host = fills && newLen > 500 && parent.parentNode;
        if (host) {
          const next = parent.nextSibling;
          parent.remove();
          clearBetween(parent, slot.start, slot.end, oldEls);
          fillNewList(parent, slot, tpl, items, keyFn, fillFn, mounts);
          host.insertBefore(parent, next);
        } else {
          clearBetween(parent, slot.start, slot.end, oldEls);
          fillNewList(parent, slot, tpl, items, keyFn, fillFn, mounts);
        }
        return;
      }
    }

    const count = eb - s;
    const newToOld = new Int32Array(count).fill(-1);
    const tail = oldLen - ea;
    const newEls = new Array(newLen);
    const newKeys = new Array(newLen);
    const newItems = new Array(newLen);
    const newVals = new Array(newLen * K);
    const oldHoles = slot.holes;
    const newHoles = oldHoles ? new Array(newLen).fill(null) : null;
    const oldRowNodes = slot.rowNodes;
    const newRowNodes = oldRowNodes ? new Array(newLen).fill(null) : null;

    // Copy matched prefix [0, s) and suffix [ea, oldLen) into new arrays
    for (let i = 0; i < s; i++) {
      newEls[i] = oldEls[i];
      newKeys[i] = oldKeys[i];
      newItems[i] = oldItems[i];
      if (oldHoles) newHoles[i] = oldHoles[i];
      if (oldRowNodes) newRowNodes[i] = oldRowNodes[i];
    }
    if (K > 0 && s > 0) {
      for (let i = 0; i < s * K; i++) newVals[i] = oldVals[i];
    }
    for (let i = 0; i < tail; i++) {
      const oi = ea + i;
      const ni = eb + i;
      newEls[ni] = oldEls[oi];
      newKeys[ni] = oldKeys[oi];
      newItems[ni] = oldItems[oi];
      if (oldHoles) newHoles[ni] = oldHoles[oi];
      if (oldRowNodes) newRowNodes[ni] = oldRowNodes[oi];
      if (K > 0) {
        const ob = oi * K;
        const nb = ni * K;
        for (let k = 0; k < K; k++) newVals[nb + k] = oldVals[ob + k];
      }
    }

    let moved = false;
    let last = 0;
    for (let i = s; i < ea; i++) {
      const j = keyToNew.get(oldKeys[i]);
      if (j === undefined || newToOld[j - s] !== -1) {
        parent.removeChild(oldEls[i]);
        unmount(oldEls[i]);
        continue;
      }
      newToOld[j - s] = i;
      if (j < last) moved = true;
      else last = j;
      const el = (newEls[j] = oldEls[i]);
      newKeys[j] = midNewKeys[j - s];
      newItems[j] = items[j];
      if (oldHoles) newHoles[j] = oldHoles[i];
      if (oldRowNodes) newRowNodes[j] = oldRowNodes[i];
      if (K > 0) {
        const ob = i * K;
        const nb = j * K;
        for (let k = 0; k < K; k++) newVals[nb + k] = oldVals[ob + k];
      }
    }

    slot.els = newEls;
    slot.keys = newKeys;
    slot.vals = newVals;
    slot.items = newItems;
    slot.holes = newHoles;
    slot.rowNodes = newRowNodes;

    for (let i = 0; i < count; i++) {
      if (newToOld[i] !== -1) {
        const j = i + s;
        if (!keep(slot, items[j], oldItems[newToOld[i]])) patchRowAt(newEls[j], j, tpl, items[j], fillFn, newVals, tmp, slot, mounts);
      }
    }

    const stay = moved ? increasing(newToOld) : null;
    let si = stay ? stay.length - 1 : -1;
    for (let i = count - 1; i >= 0; i--) {
      const j = i + s;
      const ref = j + 1 < newLen ? newEls[j + 1] : stop;
      if (newToOld[i] === -1) {
        const item = items[j];
        newKeys[j] = midNewKeys[i];
        newItems[j] = item;
        const el = (newEls[j] = createRow(tpl, item, j, fillFn, newVals, j * K, slot, mounts));
        parent.insertBefore(el, ref);
      } else if (moved) {
        if (si >= 0 && stay[si] === i) si--;
        else parent.insertBefore(newEls[j], ref);
      }
    }
  }

  /**
   * Renders an island's blocks again. state is what handlers get (it records changes); view, the same values
   * read without that bookkeeping, is what the markup reads.
   */
  function update(defs, slots, state, props, compName, view) {
    const prevCtx = activeContext;
    activeContext = { state, props, component: compName };
    sawNewDom = false;
    try {
      for (const slotId in defs) {
        const slot = slots.get(slotId);
        if (!slot || !slot.end.parentNode) continue;
        let res;
        try {
          res = defs[slotId](view, props);
        } catch (err) {
          report(err, compName, 'rendering block ' + slotId);
          continue; // keep the previous content
        }
        const parent = slot.end.parentNode;
        const mounts = [];
        try {
          patchSlot(parent, slot, slotId, res, mounts);
        } catch (err) {
          report(err, compName, 'updating block ' + slotId);
        }
        if (mounts.length > 0) runMounts(mounts);
      }
      return sawNewDom;
    } finally {
      activeContext = prevCtx;
    }

    /** Makes the slot show res: the rows or markup its block rendered. */
    function patchSlot(parent, slot, slotId, res, mounts) {
      if (slot.fn !== defs[slotId]) {
        slot.fn = defs[slotId]; // other code (a hot reload): every row is rendered again
        slot.deps = null;
      }
      if (res instanceof ListDesc) {
        if (slot.vnodes === undefined && !slot.list) {
          adoptList(parent, slot, res, mounts);
        } else {
          if (!slot.list) {
            clear(parent, slot.vnodes, slot.start, slot.end);
            slot.vnodes = undefined;
            slot.list = true;
            slot.els = [];
            slot.keys = [];
            slot.vals = [];
            slot.items = [];
            slot.holes = null;
            slot.rowNodes = null;
          }
          keepingFocus(parent, () => patchList(parent, slot, res, mounts));
        }
      } else {
        if (slot.list) {
          clearBetween(parent, slot.start, slot.end, slot.els);
          slot.list = false;
          slot.els = null;
          slot.keys = null;
          slot.vals = null;
          slot.items = null;
          slot.holes = null;
          slot.rowNodes = null;
          slot.tpl = null;
          slot.deps = null;
          slot.vnodes = [];
        }
        const vnodes = [];
        add(vnodes, res);
        if (slot.vnodes === undefined) {
          adoptChildren(parent, slot.start, slot.end, vnodes, mounts);
        } else {
          patchChildren(parent, slot.vnodes, vnodes, slot.start, slot.end, mounts);
        }
        slot.vnodes = vnodes;
      }
    }
  }

  lyn.h = h;
  lyn.frag = frag;
  lyn.t = t;
  lyn.l = l;
  global.__pe.h = h;
  global.__pe.frag = frag;
  global.__pe.t = t;
  global.__pe.l = l;
  global.__pe.eq = equal;
  // What the components module uses (runtime/components.js); it sets comp: how '#comp' VNodes are built,
  // adopted and patched
  const api = {
    update, VNode, add, isEvent, create, createIn, same, patch, patchChildren, canAdopt, adopt, adoptChildren, runMounts,
    comp: null,
    /** The markup rendering now: its handlers change its state. */
    context() {
      return activeContext;
    },
    /** The markup rendering now (activeContext): ctx becomes it; returns the one before. */
    swapContext(ctx) {
      const prev = activeContext;
      activeContext = ctx;
      return prev;
    },
    /** sawNewDom becomes seen; returns what it was. */
    swapNewDom(seen) {
      const prev = sawNewDom;
      sawNewDom = seen;
      return prev;
    }
  };
  return api;
});
