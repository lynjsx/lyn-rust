/*
 * Lyn DevTools: the part that runs in the inspected page. The panel evaluates this file there once, then calls
 * window.__LYN_DEVTOOLS__ (panel.js: call()). It reads what the runtime leaves on the page:
 *
 *  - an island is an element with data-pe-id: its component in data-pe-comp, its state in el.__peState, its
 *    props in the page's <script data-pe-state> (runtime/lyn.js)
 *  - a component with state that the browser renders has its Instance in its root element's __lynC
 *    (runtime/components.js)
 *  - errors are "lyn:error" events on window
 *
 * Values go to the panel encoded (enc), since a PHP array is a list or a map and props hold functions.
 */
(function () {
  'use strict';
  const VERSION = 1; // (panel.js: AGENT_VERSION)
  if (window.__LYN_DEVTOOLS__ && window.__LYN_DEVTOOLS__.v === VERSION) return true;

  const MAX_ITEMS = 500;
  const MAX_STRING = 20000;
  const MAX_DEPTH = 24;
  const MAX_ERRORS = 200;

  const ids = new WeakMap(); // an island's element or a component's Instance => id
  let nextId = 0;
  let nodes = new Map(); // id => { kind, el, inst } as of the last scan
  const islandProps = new WeakMap();
  const errors = [];
  let errorSeq = 0;
  let overlay = null;
  let picking = false;
  let picked = null;
  const session = Date.now().toString(36) + Math.random().toString(36).slice(2); // this load of the page

  function idOf(obj) {
    let id = ids.get(obj);
    if (!id) ids.set(obj, (id = ++nextId));
    return id;
  }

  /** The island or component whose root element is el, or null. */
  function nodeAt(el) {
    const inst = el.__lynC;
    if (inst && inst.owner && inst.owner.el === el && inst.ctx) return { kind: 'component', el, inst, obj: inst };
    if (el.hasAttribute('data-pe-id') && el.hasAttribute('data-pe-comp')) return { kind: 'island', el, inst: null, obj: el };
    return null;
  }

  function propsOfIsland(el) {
    if (islandProps.has(el)) return islandProps.get(el);
    let props = {};
    const id = el.getAttribute('data-pe-id');
    for (const script of document.querySelectorAll('script[type="application/json"][data-pe-state]')) {
      if (script.getAttribute('data-pe-state') !== id) continue;
      try {
        props = JSON.parse(script.textContent).props || {};
      } catch (_) { /* the runtime reports it */ }
      break;
    }
    islandProps.set(el, props);
    return props;
  }

  const stateOf = (n) => (n.kind === 'island' ? n.el.__peState : n.inst.ctx.state);
  const propsOf = (n) => (n.kind === 'island' ? propsOfIsland(n.el) : n.inst.ctx.props);

  /**
   * A value for the panel: a string, number, boolean or null as it is; ['l', items, length] for a list;
   * ['m', [[key, value]...], size] for a map; ['x', label] for what has no JSON form (a handler, markup).
   */
  function enc(v, depth) {
    if (v === null || v === undefined) return null;
    const t = typeof v;
    if (t === 'boolean') return v;
    if (t === 'string') return v.length > MAX_STRING ? ['x', 'string of ' + v.length + ' characters: ' + v.slice(0, 200) + '…'] : v;
    if (t === 'number') return Number.isFinite(v) ? v : ['x', String(v)];
    if (t === 'function') return ['x', 'function'];
    if (t !== 'object') return ['x', String(v)];
    if (depth > MAX_DEPTH) return ['x', '…'];
    if (Array.isArray(v)) {
      const out = [];
      for (let i = 0; i < v.length && i < MAX_ITEMS; i++) out.push(enc(v[i], depth + 1));
      return ['l', out, v.length];
    }
    const proto = Object.getPrototypeOf(v);
    if (proto === Object.prototype || proto === null) {
      const keys = Object.keys(v);
      const out = [];
      for (let i = 0; i < keys.length && i < MAX_ITEMS; i++) out.push([keys[i], enc(v[keys[i]], depth + 1)]);
      return ['m', out, keys.length];
    }
    if (typeof Node !== 'undefined' && v instanceof Node) return ['x', '<' + v.nodeName.toLowerCase() + '>'];
    if ('tag' in v && 'attrs' in v) return ['x', 'markup'];
    return ['x', (v.constructor && v.constructor.name) || 'object'];
  }

  function encTop(v) {
    try {
      return enc(v === undefined || v === null ? {} : v, 0);
    } catch (err) {
      return ['x', 'could not be read: ' + (err && err.message)];
    }
  }

  function scan() {
    const list = [];
    const next = new Map();
    const walk = (el, parent) => {
      if (el === overlay) return;
      const n = nodeAt(el);
      if (n) {
        const id = idOf(n.obj);
        next.set(id, n);
        const key = n.inst ? n.inst.owner.key : undefined;
        list.push({
          id,
          parent,
          kind: n.kind,
          name: n.kind === 'island' ? el.getAttribute('data-pe-comp') : String(n.inst.ctx.component),
          key: key === undefined || key === null ? null : String(key),
          tag: el.tagName.toLowerCase(),
          hydrated: n.kind === 'island' ? el.__peHydrated === true : true
        });
        parent = id;
      }
      for (let c = el.firstElementChild; c; c = c.nextElementSibling) walk(c, parent);
    };
    walk(document.documentElement, 0);
    nodes = next;
    return list;
  }

  // ---------------------------------------------------------------------------------------------
  // Showing a node on the page

  function rectOf(el) {
    let r = el.getBoundingClientRect();
    if (r.width > 0 || r.height > 0) return r;
    // A component with several roots is in a display:contents wrapper: what its children cover
    let box = null;
    for (const child of el.children) {
      r = child.getBoundingClientRect();
      if (r.width === 0 && r.height === 0) continue;
      box = box === null
        ? { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
        : { left: Math.min(box.left, r.left), top: Math.min(box.top, r.top), right: Math.max(box.right, r.right), bottom: Math.max(box.bottom, r.bottom) };
    }
    return box === null ? null : { left: box.left, top: box.top, width: box.right - box.left, height: box.bottom - box.top };
  }

  function shortName(name) {
    return name.slice(name.lastIndexOf('\\') + 1);
  }

  function highlight(id) {
    const n = id ? nodes.get(id) : null;
    const rect = n && n.el.isConnected ? rectOf(n.el) : null;
    if (!rect) {
      if (overlay) overlay.remove();
      return;
    }
    if (!overlay) {
      overlay = document.createElement('div');
      overlay.setAttribute('data-lyn-devtools', '');
      overlay.setAttribute('style', 'position:fixed;z-index:2147483647;pointer-events:none;box-sizing:border-box;'
        + 'background:rgba(130,170,255,.28);border:1px solid rgba(60,110,230,.9);margin:0;padding:0');
      const label = document.createElement('div');
      label.setAttribute('style', 'position:absolute;left:-1px;font:11px/16px ui-monospace,Menlo,Consolas,monospace;'
        + 'padding:0 5px;background:#2d4f9e;color:#fff;white-space:nowrap;border-radius:2px');
      overlay.appendChild(label);
    }
    overlay.style.left = rect.left + 'px';
    overlay.style.top = rect.top + 'px';
    overlay.style.width = rect.width + 'px';
    overlay.style.height = rect.height + 'px';
    const label = overlay.firstChild;
    const name = n.kind === 'island' ? n.el.getAttribute('data-pe-comp') : String(n.inst.ctx.component);
    label.textContent = '<' + shortName(name) + '> ' + Math.round(rect.width) + ' × ' + Math.round(rect.height);
    // The label goes above the box, or inside it at the top of the window
    label.style.top = rect.top >= 18 ? '-18px' : '0';
    if (overlay.parentNode !== document.documentElement) document.documentElement.appendChild(overlay);
  }

  // ---------------------------------------------------------------------------------------------
  // Picking a component by clicking it on the page

  function idAt(target) {
    for (let el = target; el && el.nodeType === 1; el = el.parentElement) {
      const n = nodeAt(el);
      if (n) {
        const id = idOf(n.obj);
        nodes.set(id, n);
        return id;
      }
    }
    return null;
  }

  function swallow(e) {
    e.preventDefault();
    e.stopImmediatePropagation();
  }

  function onPickMove(e) {
    highlight(idAt(e.target));
  }

  function onPickClick(e) {
    swallow(e);
    picked = idAt(e.target);
    pick(false);
  }

  function onPickKey(e) {
    if (e.key !== 'Escape') return;
    swallow(e);
    pick(false);
  }

  const SWALLOWED = ['mousedown', 'mouseup', 'pointerdown', 'pointerup', 'touchstart', 'touchend'];

  function pick(on) {
    on = !!on;
    if (on === picking) return picking;
    picking = on;
    const set = on ? 'addEventListener' : 'removeEventListener';
    window[set]('mousemove', onPickMove, true);
    window[set]('click', onPickClick, true);
    window[set]('keydown', onPickKey, true);
    for (const type of SWALLOWED) window[set](type, swallow, true);
    if (!on) highlight(null);
    return picking;
  }

  // ---------------------------------------------------------------------------------------------
  // Errors the runtime reports

  window.addEventListener('lyn:error', (e) => {
    const d = e.detail || {};
    const err = d.error;
    errors.push({
      n: ++errorSeq,
      time: Date.now(),
      component: d.component || null,
      where: String(d.where || ''),
      name: (err && err.name) || 'Error',
      message: String((err && err.message) || err),
      stack: err && err.stack ? String(err.stack) : null,
      fn: err && err.fn ? String(err.fn) : null,
      status: err && typeof err.status === 'number' ? err.status : null
    });
    if (errors.length > MAX_ERRORS) errors.shift();
  });

  // ---------------------------------------------------------------------------------------------

  window.__LYN_DEVTOOLS__ = {
    v: VERSION,

    /**
     * The page's islands and components in document order (each with its parent's id), the state and props of
     * the selected one, the errors after number sinceError, and the node picked on the page since the last call.
     */
    snapshot(selected, sinceError) {
      const list = scan();
      const n = selected ? nodes.get(selected) : null;
      const was = picked;
      picked = null;
      return JSON.stringify({
        session,
        lyn: typeof window.__lyn === 'object' && window.__lyn !== null,
        url: location.href,
        nodes: list,
        selected: n ? { id: selected, state: encTop(stateOf(n)), props: encTop(propsOf(n)) } : null,
        errors: errors.filter((e) => e.n > sinceError),
        picking,
        picked: was
      });
    },

    /** Sets state[path...] of a node to the JSON value; returns '' or why it couldn't. */
    set(id, path, json) {
      const n = nodes.get(id);
      if (!n) return 'This component is no longer on the page';
      try {
        let obj = stateOf(n);
        for (let i = 0; i < path.length - 1; i++) obj = obj[path[i]];
        if (obj === null || typeof obj !== 'object') return 'That value is no longer there';
        obj[path[path.length - 1]] = JSON.parse(json);
        return '';
      } catch (err) {
        return String((err && err.message) || err);
      }
    },

    highlight(id) {
      highlight(id);
      return true;
    },

    pick,

    /** A node's root element: inspect(__LYN_DEVTOOLS__.el(id)) shows it in the Elements panel. */
    el(id) {
      const n = nodes.get(id);
      return n ? n.el : null;
    },

    /** Puts a node in window.$lyn ({ component, state, props, el }) and logs it, to work with in the console. */
    log(id) {
      const n = nodes.get(id);
      if (!n) return false;
      const name = n.kind === 'island' ? n.el.getAttribute('data-pe-comp') : String(n.inst.ctx.component);
      window.$lyn = { component: name, state: stateOf(n), props: propsOf(n), el: n.el };
      console.log('%c<' + shortName(name) + '>%c is $lyn:', 'color:#2d4f9e;font-weight:bold', '', window.$lyn);
      return true;
    }
  };
  return true;
})();
