/*
 * Lyn DevTools: the panel. It asks the inspected page for its islands and components twice a second while it
 * is shown (agent.js runs there and answers), and listens to DevTools' network events for server function calls.
 */
(function () {
  'use strict';

  // chrome.devtools in the extension; devtools/test/harness.html gives a stand-in backed by an iframe
  const dt = (window.chrome && window.chrome.devtools) || (window.parent !== window && window.parent.__lynDevtoolsMock);
  const AGENT_VERSION = 1; // (agent.js: VERSION)
  const POLL_MS = 500;
  const MAX_LOG = 500;
  const NONE = '__lyn_none__';

  const $ = (id) => document.getElementById(id);

  function h(tag, attrs, ...children) {
    const el = document.createElement(tag);
    for (const name in attrs || {}) {
      const val = attrs[name];
      if (val === null || val === undefined || val === false) continue;
      if (name === 'class') el.className = val;
      else if (name.startsWith('on')) el.addEventListener(name.slice(2), val);
      else el.setAttribute(name, val === true ? '' : val);
    }
    for (const child of children.flat()) {
      if (child !== null && child !== undefined && child !== false) el.append(child);
    }
    return el;
  }

  const shortName = (name) => name.slice(name.lastIndexOf('\\') + 1);
  const namespaceOf = (name) => name.slice(0, Math.max(0, name.lastIndexOf('\\')));
  const clock = (ms) => new Date(ms).toTimeString().slice(0, 8);

  // ---------------------------------------------------------------------------------------------
  // Talking to the page

  let agentSource = null;

  function evalPage(expression) {
    return new Promise((resolve, reject) => {
      dt.inspectedWindow.eval(expression, (result, problem) => {
        if (problem) reject(new Error(problem.value || problem.description || problem.code || 'The page could not run the panel\'s code'));
        else resolve(result);
      });
    });
  }

  /** Calls __LYN_DEVTOOLS__.method(...args) in the page, putting agent.js there first if it isn't. */
  async function call(method, ...args) {
    const list = args.map((a) => JSON.stringify(a === undefined ? null : a)).join(',');
    const expression = `window.__LYN_DEVTOOLS__&&window.__LYN_DEVTOOLS__.v===${AGENT_VERSION}?window.__LYN_DEVTOOLS__.${method}(${list}):${JSON.stringify(NONE)}`;
    let result = await evalPage(expression);
    if (result === NONE) {
      if (agentSource === null) agentSource = await (await fetch('agent.js')).text();
      await evalPage(agentSource);
      result = await evalPage(expression);
    }
    return result;
  }

  // ---------------------------------------------------------------------------------------------
  // Values: as agent.js encodes them (enc), and the same for JSON the panel has itself

  const isList = (e) => Array.isArray(e) && e[0] === 'l';
  const isMap = (e) => Array.isArray(e) && e[0] === 'm';
  const isSpecial = (e) => Array.isArray(e) && e[0] === 'x';

  function encode(v) {
    if (v === null || v === undefined) return null;
    if (Array.isArray(v)) return ['l', v.map(encode), v.length];
    if (typeof v === 'object') {
      const keys = Object.keys(v);
      return ['m', keys.map((k) => [k, encode(v[k])]), keys.length];
    }
    return v;
  }

  /** The JSON value of an encoded one; null when part of it isn't JSON or was left out for its size. */
  function decode(e) {
    const fail = {};
    const go = (x) => {
      if (isSpecial(x)) throw fail;
      if (isList(x)) {
        if (x[2] > x[1].length) throw fail;
        return x[1].map(go);
      }
      if (isMap(x)) {
        if (x[2] > x[1].length) throw fail;
        const out = {};
        for (const [k, v] of x[1]) out[k] = go(v);
        return out;
      }
      return x;
    };
    try {
      return { value: go(e) };
    } catch (err) {
      if (err === fail) return null;
      throw err;
    }
  }

  function preview(e, room) {
    if (e === null) return 'null';
    if (typeof e === 'string') return JSON.stringify(e.length > room ? e.slice(0, room) + '…' : e);
    if (typeof e !== 'object') return String(e);
    if (isSpecial(e)) return e[1];
    const parts = [];
    let used = 0;
    for (let i = 0; i < e[1].length; i++) {
      if (used > room) {
        parts.push('…');
        break;
      }
      const item = isList(e) ? preview(e[1][i], 16) : e[1][i][0] + ': ' + preview(e[1][i][1], 16);
      used += item.length + 2;
      parts.push(item);
    }
    if (e[2] > e[1].length && parts[parts.length - 1] !== '…') parts.push('…');
    return isList(e) ? '[' + parts.join(', ') + ']' : '{' + parts.join(', ') + '}';
  }

  function valueSpan(e) {
    if (e === null || typeof e === 'boolean') return h('span', { class: 'v literal' }, String(e));
    if (typeof e === 'number') return h('span', { class: 'v number' }, String(e));
    if (typeof e === 'string') return h('span', { class: 'v string' }, JSON.stringify(e));
    if (isSpecial(e)) return h('span', { class: 'v special' }, e[1]);
    const count = e[2] + (isList(e) ? (e[2] === 1 ? ' item' : ' items') : (e[2] === 1 ? ' key' : ' keys'));
    return h('span', { class: 'v summary' }, count + '  ' + preview(e, 60));
  }

  /** What a value looked like, to tell whether it changed between two renders. */
  const signature = (e) => (e !== null && typeof e === 'object' ? e[0] + (isSpecial(e) ? e[1] : e[2]) : JSON.stringify(e));

  // Which containers are open ("<scope>/<path>"), and what each row showed last time in the detail pane
  const open = new Set();
  let shown = null;
  let showing = null;
  let editing = false;

  /**
   * The rows of a list's or a map's entries.
   * @param scope names the tree for `open` (and for flashing changes, when it is the selected component's)
   * @param edit (path, encoded, row) => void, when the values can be changed
   */
  function rows(into, e, path, scope, depth, edit) {
    const entries = isList(e) ? e[1].map((v, i) => [i, v]) : e[1];
    for (const [key, value] of entries) {
      const at = path.concat([key]);
      const id = scope + '/' + at.join('\u0001');
      const container = isList(value) || isMap(value);
      const isOpen = container && open.has(id);
      const row = h('div', { class: 'row', style: 'padding-left:' + (10 + depth * 14) + 'px' });
      row.append(h('span', { class: 'tw', onclick: container ? () => toggleOpen(id) : null }, container ? (isOpen ? '▾' : '▸') : ''));
      const label = depth === 0 && scope.startsWith('state:') ? '$' + key : String(key);
      row.append(h('span', { class: 'k' }, label + ':'));
      if (edit && typeof value === 'boolean') {
        row.append(h('input', { type: 'checkbox', checked: value, 'aria-label': label, onchange: (ev) => edit(at, value, row, ev.target.checked) }));
      }
      const span = valueSpan(value);
      row.append(span);
      if (edit && decode(value) !== null) {
        span.addEventListener('dblclick', () => edit(at, value, row));
        row.append(h('button', { class: 'edit', title: 'Change this value', onclick: () => edit(at, value, row) }, 'edit'));
      }
      if (showing !== null && scope === showing.scope) {
        const sig = signature(value);
        showing.rows.set(id, sig);
        if (shown !== null && shown.scope === scope && shown.rows.has(id) && shown.rows.get(id) !== sig) row.classList.add('flash');
      }
      into.append(row);
      if (isOpen) {
        rows(into, value, at, scope, depth + 1, edit);
        if (value[2] > value[1].length) {
          into.append(h('div', { class: 'row', style: 'padding-left:' + (36 + depth * 14) + 'px' }, h('span', { class: 'v special' }, '… ' + (value[2] - value[1].length) + ' more')));
        }
      }
    }
  }

  function toggleOpen(id) {
    if (open.has(id)) open.delete(id); else open.add(id);
    rerender();
  }

  // ---------------------------------------------------------------------------------------------
  // The page's components

  let nodes = [];
  let nodesJson = '';
  let byId = new Map();
  let ordinals = new Map(); // id => "kind|name|key|n": the same component after the page reloads
  let selected = null;
  let selectedAs = null;
  let detail = null; // { id, state, props } of the selected one
  let detailJson = '';
  let page = { lyn: false, url: '', failed: null };
  let session = null;
  let filter = '';
  const collapsed = new Set();

  function index(list) {
    byId = new Map(list.map((n) => [n.id, n]));
    const seen = new Map();
    ordinals = new Map();
    for (const n of list) {
      const base = n.kind + '|' + n.name + '|' + (n.key === null ? '' : n.key);
      const count = seen.get(base) || 0;
      seen.set(base, count + 1);
      ordinals.set(n.id, base + '|' + count);
    }
  }

  function visibleNodes() {
    const kids = new Map();
    for (const n of nodes) {
      if (!kids.has(n.parent)) kids.set(n.parent, []);
      kids.get(n.parent).push(n);
    }
    const needle = filter.trim().toLowerCase();
    let keep = null;
    if (needle !== '') {
      // Those that match, and what they are inside
      keep = new Set();
      for (const n of nodes) {
        if (!n.name.toLowerCase().includes(needle) && !(n.key !== null && ('key=' + n.key).toLowerCase().includes(needle))) continue;
        for (let p = n; p && !keep.has(p.id); p = byId.get(p.parent)) keep.add(p.id);
      }
    }
    const out = [];
    const walk = (parent, depth) => {
      for (const n of kids.get(parent) || []) {
        if (keep !== null && !keep.has(n.id)) continue;
        const has = (kids.get(n.id) || []).some((c) => keep === null || keep.has(c.id));
        const closed = keep === null && collapsed.has(n.id);
        out.push({ n, depth, has, closed });
        if (!closed) walk(n.id, depth + 1);
      }
    };
    walk(0, 0);
    return out;
  }

  function renderTree() {
    const tree = $('tree');
    const top = tree.scrollTop;
    tree.textContent = '';
    if (page.failed !== null) {
      tree.append(h('p', { class: 'empty' }, h('strong', null, 'This page can\'t be inspected'), page.failed));
    } else if (!page.lyn) {
      tree.append(h('p', { class: 'empty' }, h('strong', null, 'Lyn isn\'t running on this page'),
        'The panel shows a page\'s islands once the Lyn runtime has loaded. A page whose components have no state and no handlers is plain HTML: it has no runtime and nothing to show here.'));
    } else if (nodes.length === 0) {
      tree.append(h('p', { class: 'empty' }, h('strong', null, 'No islands on this page'),
        'Components without state or handlers are rendered on the server as plain HTML, so the browser has nothing of them.'));
    } else {
      const list = visibleNodes();
      if (list.length === 0) tree.append(h('p', { class: 'empty' }, 'No component matches "' + filter.trim() + '".'));
      for (const { n, depth, has, closed } of list) {
        const ns = namespaceOf(n.name);
        tree.append(h('div', {
          class: 'node' + (n.id === selected ? ' selected' : ''),
          role: 'treeitem',
          'aria-selected': n.id === selected ? 'true' : 'false',
          'data-id': n.id,
          style: 'padding-left:' + (6 + depth * 14) + 'px',
          title: n.name
        },
        h('span', { class: 'tw', 'data-toggle': has ? n.id : null }, has ? (closed ? '▸' : '▾') : ''),
        h('span', null, h('span', { class: 'name' }, '<' + shortName(n.name) + (n.key === null ? '>' : '')),
          n.key === null ? null : [h('span', { class: 'attr' }, ' key=' + JSON.stringify(n.key)), h('span', { class: 'name' }, '>')]),
        ns === '' ? null : h('span', { class: 'ns' }, ns),
        h('span', { class: 'kind' }, n.kind === 'island' ? (n.hydrated ? 'island' : 'island, not started') : '')));
      }
    }
    tree.scrollTop = top;
  }

  function select(id) {
    if (id === selected) return;
    selected = id;
    selectedAs = id === null ? null : ordinals.get(id) || null;
    detail = null;
    detailJson = '';
    shown = null;
    editing = false;
    renderTree();
    renderDetail();
    refresh();
  }

  function renderDetail() {
    const pane = $('detail');
    const top = pane.scrollTop;
    pane.textContent = '';
    const n = selected === null ? null : byId.get(selected);
    if (!n) {
      if (page.lyn && nodes.length > 0) {
        pane.append(h('p', { class: 'empty' }, h('strong', null, 'Select a component'),
          'Its state and props show here. State can be changed: the page re-renders as it does when a handler changes it.'));
      }
      return;
    }
    const where = n.kind === 'island'
      ? 'Island: the server rendered it, and the browser updates it.'
      : 'Component with state, rendered by the browser' + (n.key === null ? ' (no key: matched by position).' : ', key ' + JSON.stringify(n.key) + '.');
    pane.append(h('div', { class: 'detail-head' },
      h('h2', null, '<' + shortName(n.name) + '>'),
      h('p', null, n.name + ' · root element <' + n.tag + '> · ' + where),
      h('div', { class: 'actions' },
        h('button', { title: 'Show its root element in the Elements panel', onclick: () => evalPage(`inspect(window.__LYN_DEVTOOLS__.el(${n.id}))`).catch(() => {}) }, 'Show in Elements'),
        h('button', { title: 'Put it in $lyn in the console: $lyn.state, $lyn.props, $lyn.el', onclick: () => call('log', n.id).catch(() => {}) }, 'Log to console'))));
    if (detail === null || detail.id !== n.id) return;

    showing = { scope: 'state:' + n.id, rows: new Map() };
    const edit = (path, value, row, toggled) => startEdit(n.id, path, value, row, toggled);
    pane.append(section('State', 'double-click a value to change it', detail.state, 'state:' + n.id,
      n.kind === 'island' && !n.hydrated ? 'The island hasn\'t started: its code isn\'t on the page, or failed while it was read.' : 'No state.', edit));
    pane.append(n.kind === 'island'
      ? section('Props', 'the ones its code in the browser reads, as the server gave them', detail.props, 'props:' + n.id, 'None that its code in the browser reads.', null)
      : section('Props', 'from the markup that renders it', detail.props, 'props:' + n.id, 'No props.', null));
    shown = showing;
    showing = null;
    pane.scrollTop = top;
  }

  function section(title, hint, e, scope, none, edit) {
    const empty = !(isList(e) || isMap(e)) || e[1].length === 0;
    const el = h('div', { class: 'section' }, h('h3', null, title, empty ? null : h('span', null, hint)));
    if (isSpecial(e)) {
      el.append(h('p', { class: 'none' }, e[1]));
    } else if (empty) {
      el.append(h('p', { class: 'none' }, none));
    } else {
      const values = h('div', { class: 'values' });
      rows(values, e, [], scope, 0, edit);
      el.append(values);
    }
    return el;
  }

  /** Changes state[path] of a component: at once for a checkbox, otherwise in an editor in the row. */
  function startEdit(id, path, value, row, toggled) {
    const commit = async (next) => {
      const problem = await call('set', id, path, JSON.stringify(next)).catch((err) => err.message);
      if (problem !== '') return problem;
      editing = false;
      renderDetail();
      refresh();
      return '';
    };
    if (toggled !== undefined) {
      commit(toggled).then((problem) => problem !== '' && refresh());
      return;
    }
    if (editing) return;
    editing = true;
    const container = isList(value) || isMap(value);
    const text = JSON.stringify(decode(value).value, null, container ? 2 : 0);
    const problem = h('p', { class: 'problem', role: 'alert', hidden: true });
    const cancel = () => {
      editing = false;
      rerender();
    };
    const save = async () => {
      let next;
      try {
        next = JSON.parse(field.value);
      } catch (err) {
        // A string can be typed without its quotes
        if (typeof value !== 'string') {
          problem.textContent = 'Not JSON: ' + err.message + '. Write strings in double quotes, lists as [1, 2] and maps as {"key": 1}.';
          problem.hidden = false;
          return;
        }
        next = field.value;
      }
      const failed = await commit(next);
      if (failed !== '') {
        problem.textContent = failed;
        problem.hidden = false;
      }
    };
    const field = container
      ? h('textarea', { rows: Math.min(16, text.split('\n').length), spellcheck: 'false', 'aria-label': 'New value, as JSON' })
      : h('input', { type: 'text', spellcheck: 'false', 'aria-label': 'New value, as JSON' });
    field.value = text;
    field.addEventListener('keydown', (ev) => {
      if (ev.key === 'Escape') cancel();
      else if (ev.key === 'Enter' && (!container || ev.metaKey || ev.ctrlKey)) {
        ev.preventDefault();
        save();
      }
    });
    const editor = h('div', { class: 'editor' }, field,
      h('div', { class: 'buttons' },
        h('button', { onclick: save }, 'Save'),
        h('button', { onclick: cancel }, 'Cancel'),
        h('span', null, container ? 'JSON · ⌘/Ctrl+Enter saves · Esc cancels' : 'JSON · Enter saves · Esc cancels')),
      problem);
    for (const el of Array.from(row.children)) {
      if (!el.classList.contains('tw') && !el.classList.contains('k')) el.remove();
    }
    row.append(editor);
    field.focus();
    field.select();
  }

  // ---------------------------------------------------------------------------------------------
  // Server function calls: the requests DevTools sees going to the RPC endpoint (runtime/server.js)

  const calls = [];
  let callSeq = 0;

  function onRequest(entry) {
    const req = entry.request;
    if (!req || req.method !== 'POST' || !(req.headers || []).some((x) => x.name.toLowerCase() === 'x-lyn-rpc')) return;
    let body;
    try {
      body = JSON.parse(req.postData.text);
    } catch (_) {
      return;
    }
    const batch = Array.isArray(body.batch);
    const status = entry.response ? entry.response.status : 0;
    const made = (batch ? body.batch : [body]).map((c) => ({
      id: ++callSeq,
      time: Date.parse(entry.startedDateTime) || Date.now(),
      ms: Math.round(entry.time || 0),
      status,
      fn: String(c.fn),
      args: Array.isArray(c.args) ? c.args : [],
      from: batch ? 'markup' : 'handler',
      done: false,
      ok: false,
      result: null,
      error: null
    }));
    calls.push(...made);
    if (calls.length > MAX_LOG) calls.splice(0, calls.length - MAX_LOG);
    const finish = (content) => {
      let data = null;
      try {
        data = JSON.parse(content);
      } catch (_) { /* not JSON: the status says what happened */ }
      made.forEach((c, i) => {
        const r = batch ? (data && Array.isArray(data.results) ? data.results[i] : null) : data;
        c.done = true;
        c.ok = !!(r && r.ok === true);
        c.result = c.ok && r.result !== undefined ? r.result : null;
        if (!c.ok) c.error = (r && typeof r.error === 'string' && r.error) || (data && typeof data.error === 'string' && data.error) || (data && typeof data.message === 'string' && data.message) || 'HTTP ' + status;
      });
      renderCalls();
    };
    renderCalls();
    try {
      const pending = entry.getContent((content) => finish(content));
      if (pending && typeof pending.then === 'function') pending.then((r) => finish(Array.isArray(r) ? r[0] : r), () => finish(null));
    } catch (_) {
      finish(null);
    }
  }

  function renderCalls() {
    const n = calls.filter((c) => !c.divider).length;
    $('calls-count').textContent = n === 0 ? '' : String(n);
    if (view !== 'calls') return;
    const list = $('calls-list');
    const top = list.scrollTop;
    const atEnd = top + list.clientHeight >= list.scrollHeight - 4;
    list.textContent = '';
    if (n === 0) {
      list.append(h('p', { class: 'empty' }, h('strong', null, 'No server function calls yet'),
        'Calls made while DevTools is open are listed here: the ones a handler makes, and the ones markup makes when it re-renders with arguments the page doesn\'t have a value for.'));
    }
    for (const c of calls) {
      if (c.divider) {
        list.append(h('div', { class: 'divider' }, 'Page loaded: ' + c.url));
        continue;
      }
      const id = 'call:' + c.id;
      const isOpen = open.has(id);
      const args = c.args.map((a) => preview(encode(a), 24)).join(', ');
      const outcome = !c.done ? '…' : c.ok ? '→ ' + preview(encode(c.result), 60) : '✕ ' + c.error;
      const el = h('div', { class: 'entry' + (c.done && !c.ok ? ' failed' : ''), 'data-call': c.fn },
        h('div', { class: 'line', onclick: () => toggleOpen(id) },
          h('span', { class: 'tw' }, isOpen ? '▾' : '▸'),
          h('span', { class: 'time' }, clock(c.time)),
          h('span', { class: 'what', title: c.fn }, h('span', { class: 'name' }, shortName(c.fn)), '(' + args + ') ', h('span', { class: 'result' }, outcome)),
          h('span', { class: 'meta' }, 'from ' + (c.from === 'markup' ? 'markup' : 'a handler') + ' · ' + (c.status || '—') + ' · ' + c.ms + ' ms')));
      if (isOpen) {
        const body = h('div', { class: 'body' });
        body.append(h('h4', null, 'Function'), h('pre', null, c.fn));
        body.append(h('h4', null, 'Arguments'));
        const argRows = h('div', { class: 'values' });
        if (c.args.length === 0) argRows.append(h('div', { class: 'row', style: 'padding-left:10px' }, h('span', { class: 'v special' }, 'none')));
        else rows(argRows, encode(c.args), [], id + ':args', 0, null);
        body.append(argRows);
        body.append(h('h4', null, c.done && !c.ok ? 'Error' : 'Result'));
        if (c.done && !c.ok) {
          body.append(h('pre', null, c.error));
        } else {
          const res = h('div', { class: 'values' });
          rows(res, encode({ result: c.result }), [], id + ':result', 0, null);
          body.append(res);
        }
        el.append(body);
      }
      list.append(el);
    }
    list.scrollTop = atEnd ? list.scrollHeight : top;
  }

  // ---------------------------------------------------------------------------------------------
  // Errors the runtime reported ("lyn:error" events, kept by agent.js)

  const errors = [];
  let errorSeq = 0;
  let lastError = 0; // the agent's number of the last one received
  let unseen = 0;

  function renderErrors() {
    const n = errors.filter((e) => !e.divider).length;
    const count = $('errors-count');
    count.textContent = n === 0 ? '' : String(n);
    count.classList.toggle('unseen', unseen > 0);
    if (view !== 'errors') return;
    const list = $('errors-list');
    const top = list.scrollTop;
    list.textContent = '';
    if (n === 0) {
      list.append(h('p', { class: 'empty' }, h('strong', null, 'No errors reported'),
        'Errors in event handlers, in markup that updates in the browser and in server function calls are listed here, from when this panel was first opened on the page.'));
    }
    for (const e of errors) {
      if (e.divider) {
        list.append(h('div', { class: 'divider' }, 'Page loaded: ' + e.url));
        continue;
      }
      const id = 'error:' + e.id;
      const isOpen = open.has(id);
      const el = h('div', { class: 'entry failed' },
        h('div', { class: 'line', onclick: () => toggleOpen(id) },
          h('span', { class: 'tw' }, isOpen ? '▾' : '▸'),
          h('span', { class: 'time' }, clock(e.time)),
          h('span', { class: 'what' }, e.component ? h('span', { class: 'name' }, '<' + shortName(e.component) + '> ') : null, e.where.replace(/^(\S+\\)(?=\w+\(\))/, '') + ' failed: ', h('span', { class: 'result' }, e.message))));
      if (isOpen) {
        const facts = [e.name + ': ' + e.message];
        if (e.component) facts.push('Component: ' + e.component);
        if (e.fn) facts.push('Server function: ' + e.fn + '()' + (e.status ? ' (HTTP ' + e.status + ')' : ''));
        el.append(h('div', { class: 'body' }, h('pre', null, facts.join('\n')), e.stack ? h('pre', null, e.stack) : null));
      }
      list.append(el);
    }
    list.scrollTop = top;
  }

  // ---------------------------------------------------------------------------------------------
  // Asking the page, twice a second while the panel is shown

  let running = true;
  let timer = null;
  let asking = false;
  let again = false;

  function apply(s) {
    if (s.session !== session) {
      // Another page (or this one reloaded): its errors are numbered from 1 again, so ask for all of them
      const first = session === null;
      session = s.session;
      lastError = 0;
      if (!first) {
        errors.push({ divider: true, url: s.url });
        again = true;
        s.errors = [];
      }
    }
    page = { lyn: s.lyn, url: s.url, failed: null };
    const json = JSON.stringify(s.nodes);
    const treeChanged = json !== nodesJson;
    if (treeChanged) {
      nodes = s.nodes;
      nodesJson = json;
      index(nodes);
    }
    let selectionChanged = false;
    if (s.picked !== null && byId.has(s.picked)) {
      show('components');
      selected = s.picked;
      selectedAs = ordinals.get(selected);
      selectionChanged = true;
    } else if (selected !== null && !byId.has(selected)) {
      // The page was reloaded or the component rendered anew: the one in its place
      const match = nodes.find((n) => ordinals.get(n.id) === selectedAs);
      selected = match ? match.id : null;
      selectionChanged = true;
    }
    if (selectionChanged) {
      detail = null;
      detailJson = '';
      shown = null;
      editing = false;
      again = selected !== null;
    }
    $('pick').setAttribute('aria-pressed', s.picking ? 'true' : 'false');
    if (treeChanged || selectionChanged) renderTree();
    if (s.selected !== null && s.selected.id === selected) {
      const next = JSON.stringify(s.selected);
      if (next !== detailJson && !editing) {
        detail = s.selected;
        detailJson = next;
        renderDetail();
      }
    } else if (selectionChanged || treeChanged) {
      if (!editing) renderDetail();
    }
    if (s.errors.length > 0) {
      for (const e of s.errors) {
        lastError = Math.max(lastError, e.n);
        errors.push(Object.assign({ id: ++errorSeq }, e));
      }
      if (errors.length > MAX_LOG) errors.splice(0, errors.length - MAX_LOG);
      if (view !== 'errors') unseen += s.errors.length;
      renderErrors();
    }
  }

  async function ask() {
    timer = null;
    if (asking) {
      again = true;
      return;
    }
    asking = true;
    again = false;
    try {
      apply(JSON.parse(await call('snapshot', selected, lastError)));
    } catch (err) {
      const first = page.failed === null;
      page = { lyn: false, url: '', failed: err.message };
      nodes = [];
      nodesJson = '';
      index(nodes);
      if (first) {
        renderTree();
        renderDetail();
      }
    }
    asking = false;
    if (again) ask();
    else if (running && timer === null) timer = setTimeout(ask, POLL_MS);
  }

  /** Asks now (after a change made here) instead of at the next half second. */
  function refresh() {
    if (timer !== null) clearTimeout(timer);
    ask();
  }

  function rerender() {
    renderDetail();
    renderCalls();
    renderErrors();
  }

  // ---------------------------------------------------------------------------------------------
  // The panel's own controls

  let view = 'components';

  function show(name) {
    view = name;
    for (const tab of document.querySelectorAll('.tabs [data-view]')) {
      tab.setAttribute('aria-selected', tab.dataset.view === name ? 'true' : 'false');
    }
    for (const el of document.querySelectorAll('.view')) el.hidden = el.id !== name;
    if (name === 'errors') unseen = 0;
    renderCalls();
    renderErrors();
  }

  document.querySelector('.tabs').addEventListener('click', (e) => {
    const tab = e.target.closest('[data-view]');
    if (tab) show(tab.dataset.view);
  });

  const tree = $('tree');
  let hovered = null;

  function hover(id) {
    if (id === hovered) return;
    hovered = id;
    call('highlight', id).catch(() => {});
  }

  tree.addEventListener('click', (e) => {
    const toggle = e.target.closest('[data-toggle]');
    if (toggle) {
      const id = Number(toggle.dataset.toggle);
      if (collapsed.has(id)) collapsed.delete(id); else collapsed.add(id);
      renderTree();
      return;
    }
    const node = e.target.closest('.node');
    if (node) select(Number(node.dataset.id));
  });
  tree.addEventListener('mouseover', (e) => {
    const node = e.target.closest('.node');
    hover(node ? Number(node.dataset.id) : null);
  });
  tree.addEventListener('mouseleave', () => hover(null));
  tree.addEventListener('keydown', (e) => {
    if (e.key !== 'ArrowDown' && e.key !== 'ArrowUp') return;
    e.preventDefault();
    const list = visibleNodes().map((x) => x.n.id);
    if (list.length === 0) return;
    const at = list.indexOf(selected);
    const next = list[Math.max(0, Math.min(list.length - 1, at === -1 ? 0 : at + (e.key === 'ArrowDown' ? 1 : -1)))];
    select(next);
    const row = tree.querySelector('.node.selected');
    if (row && row.scrollIntoView) row.scrollIntoView({ block: 'nearest' });
  });

  $('filter').addEventListener('input', (e) => {
    filter = e.target.value;
    renderTree();
  });

  $('pick').addEventListener('click', async () => {
    const on = $('pick').getAttribute('aria-pressed') !== 'true';
    $('pick').setAttribute('aria-pressed', on ? 'true' : 'false');
    await call('pick', on).catch(() => {});
    refresh();
  });

  $('calls-clear').addEventListener('click', () => {
    calls.length = 0;
    renderCalls();
  });
  $('errors-clear').addEventListener('click', () => {
    errors.length = 0;
    unseen = 0;
    renderErrors();
  });

  // ---------------------------------------------------------------------------------------------

  function theme(name) {
    document.documentElement.dataset.theme = name === 'dark' ? 'dark' : 'light';
  }

  // devtools.js tells the panel when it is shown and hidden, so a hidden one leaves the page alone
  window.lynPanel = {
    shown(on) {
      running = on;
      if (on) refresh();
      else if (timer !== null) {
        clearTimeout(timer);
        timer = null;
      }
    }
  };

  if (!dt) {
    $('tree').append(h('p', { class: 'empty' }, 'This page is the Lyn panel of the browser\'s DevTools; it has nothing to show on its own.'));
    return;
  }
  theme(dt.panels.themeName);
  if (dt.panels.setThemeChangeHandler) dt.panels.setThemeChangeHandler(theme);
  dt.network.onRequestFinished.addListener(onRequest);
  dt.network.onNavigated.addListener((url) => {
    if (calls.length > 0) calls.push({ divider: true, url });
    renderCalls();
    refresh();
  });
  renderDetail();
  ask();
})();
