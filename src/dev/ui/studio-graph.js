// Lyn Studio: the component graph. The same file in every Lyn port: keep the copies identical.
// LynGraph.mount(element, data) draws what GET /_lyn/studio/api/graph answers:
// { components: [{ id, name, file, line, kind: page|layout|component, route, layouts: [id],
//                  props: [{ name, type, required, default }],
//                  renders: [{ component: id|null, tag, props: [name], line }],
//                  contexts: [{ id, key, kind: client|server, access: read|write }] }],
//   contexts: [{ id, key, kind, default, readers: [who], writers: [who] }],
//   problems: [{ file, line, message }] }
(function () {
  'use strict';
  const SVG = 'http://www.w3.org/2000/svg';
  const NODE_W = 190, NODE_H = 46, COL_GAP = 90, ROW_GAP = 18, PAD = 30;
  const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const css = `
.lg{display:grid;grid-template-columns:220px minmax(0,1fr) 320px;gap:0;border:1px solid var(--border,#d0d7de);border-radius:3px;background:var(--panel,#fff);color:var(--text,#1f2328);height:calc(100vh - 150px);min-height:460px;font:13px/1.4 ui-sans-serif,system-ui,sans-serif}
.lg-list,.lg-info{overflow:auto;padding:10px 12px}
.lg-list{border-right:1px solid var(--border,#d0d7de)}
.lg-info{border-left:1px solid var(--border,#d0d7de)}
.lg-list input{width:100%;box-sizing:border-box;margin-bottom:8px;padding:6px 8px;border:1px solid var(--border,#d0d7de);border-radius:3px;background:var(--code-bg,#f6f8fa);color:inherit;font:inherit}
.lg-group{font-size:11px;font-weight:700;letter-spacing:.05em;text-transform:uppercase;color:var(--muted,#656d76);margin:10px 0 4px}
.lg-item{display:flex;justify-content:space-between;gap:6px;width:100%;text-align:left;background:none;border:0;border-radius:3px;padding:4px 6px;color:inherit;font:inherit;cursor:pointer}
.lg-item:hover{background:var(--panel2,#f3f4f6)} .lg-item.on{background:var(--accent-soft,#ddf4ff)}
.lg-item small{color:var(--muted,#656d76);font-family:ui-monospace,monospace}
.lg-stage{position:relative;overflow:hidden;background:var(--code-bg,#f6f8fa);cursor:grab}
.lg-stage.drag{cursor:grabbing}
.lg-stage svg{width:100%;height:100%;display:block;user-select:none}
.lg-tools{position:absolute;top:8px;left:8px;display:flex;gap:6px;flex-wrap:wrap;z-index:2}
.lg-tools label,.lg-tools button{display:inline-flex;align-items:center;gap:4px;background:var(--panel,#fff);border:1px solid var(--border,#d0d7de);border-radius:3px;padding:3px 8px;font:12px ui-sans-serif,system-ui;color:inherit;cursor:pointer}
.lg-legend{position:absolute;bottom:8px;left:8px;display:flex;gap:12px;flex-wrap:wrap;font-size:11px;color:var(--muted,#656d76);background:var(--panel,#fff);border:1px solid var(--border,#d0d7de);border-radius:3px;padding:4px 8px}
.lg-legend i{display:inline-block;width:18px;border-top:2px solid;vertical-align:middle;margin-right:4px}
.lg-info h3{margin:0 0 2px;font-size:15px;word-break:break-all}
.lg-info h3:focus{outline:none}
.lg-info .lg-sub{color:var(--muted,#656d76);font:12px ui-monospace,monospace;margin-bottom:10px;word-break:break-all}
.lg-info h4{margin:14px 0 6px;font-size:12px;text-transform:uppercase;letter-spacing:.05em;color:var(--muted,#656d76)}
.lg-info table{width:100%;border-collapse:collapse;font-size:12px}
.lg-info td,.lg-info th{border-bottom:1px solid var(--border,#d0d7de);padding:4px 6px;text-align:left;vertical-align:top}
.lg-info code{font:12px ui-monospace,monospace}
.lg-info ul{margin:0;padding-left:16px} .lg-info li{margin:3px 0}
.lg-link{background:none;border:0;padding:0;color:var(--link,#0969da);cursor:pointer;font:inherit;text-decoration:underline}
.lg-warn{color:var(--err-text,#cf222e)}
.lg-badge{display:inline-block;padding:1px 6px;border-radius:3px;font:600 10px ui-monospace,monospace;text-transform:uppercase;margin-right:4px}
.lg-k-page{background:#dbeafe;color:#1e40af} .lg-k-layout{background:#ede9fe;color:#5b21b6} .lg-k-component{background:#dcfce7;color:#166534}
.lg-k-client{background:#fef3c7;color:#92400e} .lg-k-server{background:#e0e7ff;color:#3730a3}
.lg svg .n rect{fill:var(--panel,#fff);stroke:var(--border,#8c959f);stroke-width:1.2;rx:5}
.lg svg .n.page rect{stroke:#3b82f6;stroke-width:2} .lg svg .n.layout rect{stroke:#8b5cf6;stroke-width:2}
.lg svg .n.ctx rect{fill:#fffbeb;stroke:#f59e0b;stroke-width:1.5;rx:18} .lg svg .n.ctx.server rect{fill:#eef2ff;stroke:#6366f1}
.lg svg .n.sel rect{stroke-width:3;filter:drop-shadow(0 0 4px rgba(59,130,246,.6))}
.lg svg .n text{fill:var(--text,#1f2328);font:600 12px ui-sans-serif,system-ui} .lg svg .n text.s{font:11px ui-monospace,monospace;fill:var(--muted,#656d76)}
.lg svg .n{cursor:pointer} .lg svg .n:focus{outline:none} .lg svg .n:focus-visible rect{stroke:var(--link,#0969da);stroke-width:3.5} .lg svg .dim{opacity:.13}
.lg svg path.e{fill:none;stroke-width:1.6} .lg svg path.render{stroke:#64748b} .lg svg path.wrap{stroke:#8b5cf6;stroke-dasharray:6 4}
.lg svg path.read{stroke:#0ea5e9;stroke-dasharray:2 4} .lg svg path.write{stroke:#f97316}
.lg svg text.el{font:10px ui-monospace,monospace;fill:var(--muted,#656d76);paint-order:stroke;stroke:var(--code-bg,#f6f8fa);stroke-width:3px}
[data-theme=dark] .lg svg .n.ctx rect{fill:#3a2e10} [data-theme=dark] .lg svg .n.ctx.server rect{fill:#1e2147}
[data-theme=dark] .lg-k-page{background:#1e3a8a;color:#dbeafe} [data-theme=dark] .lg-k-layout{background:#4c1d95;color:#ede9fe} [data-theme=dark] .lg-k-component{background:#14532d;color:#dcfce7}
[data-theme=dark] .lg-k-client{background:#78350f;color:#fef3c7} [data-theme=dark] .lg-k-server{background:#312e81;color:#e0e7ff}
@media (max-width:1100px){.lg{grid-template-columns:180px minmax(0,1fr);height:auto}.lg-stage{height:520px}.lg-info{grid-column:1/-1;border-left:0;border-top:1px solid var(--border,#d0d7de)}}`;

  function el(name, attrs, parent) {
    const e = document.createElementNS(SVG, name);
    for (const k in attrs) e.setAttribute(k, attrs[k]);
    if (parent) parent.appendChild(e);
    return e;
  }
  function short(s, n) { s = String(s); return s.length > n ? s.slice(0, n - 1) + '…' : s; }

  // Columns: pages and layouts first, then what they render, deeper to the right; contexts last.
  function layout(data, opts) {
    const comps = data.components;
    const byId = new Map(comps.map(c => [c.id, c]));
    const out = new Map(comps.map(c => [c.id, new Set()]));
    const inc = new Map(comps.map(c => [c.id, new Set()]));
    for (const c of comps) for (const r of c.renders) if (r.component && byId.has(r.component) && r.component !== c.id) { out.get(c.id).add(r.component); inc.get(r.component).add(c.id); }
    if (opts.layouts) for (const c of comps) for (const l of c.layouts || []) if (byId.has(l)) { out.get(l).add(c.id); inc.get(c.id).add(l); }
    const depth = new Map();
    const visit = (id, d, seen) => {
      if (seen.has(id) || (depth.has(id) && depth.get(id) >= d)) return;
      depth.set(id, d);
      seen.add(id);
      for (const n of out.get(id)) visit(n, d + 1, seen);
      seen.delete(id);
    };
    const roots = comps.filter(c => inc.get(c.id).size === 0).sort((a, b) => rank(a) - rank(b));
    for (const c of roots) visit(c.id, 0, new Set());
    for (const c of comps) if (!depth.has(c.id)) visit(c.id, 0, new Set()); // only in cycles
    const cols = [];
    for (const c of comps) (cols[depth.get(c.id)] ||= []).push(c.id);
    const ctx = opts.contexts ? data.contexts.map(x => 'ctx:' + x.id) : [];
    if (ctx.length) cols.push(ctx);
    // Order rows by the average row of their neighbours in the column before (two sweeps)
    const row = new Map();
    cols.forEach(col => col.forEach((id, i) => row.set(id, i)));
    const neighbours = id => {
      if (id.startsWith('ctx:')) { const x = data.contexts.find(c => 'ctx:' + c.id === id); return [...x.readers, ...x.writers]; }
      return [...inc.get(id)];
    };
    for (let pass = 0; pass < 2; pass++) {
      for (let i = 1; i < cols.length; i++) {
        const score = id => { const ns = neighbours(id).filter(n => row.has(n)); return ns.length ? ns.reduce((s, n) => s + row.get(n), 0) / ns.length : row.get(id); };
        cols[i].sort((a, b) => score(a) - score(b));
        cols[i].forEach((id, j) => row.set(id, j));
      }
    }
    const pos = new Map();
    const tallest = Math.max(1, ...cols.map(c => c.length));
    cols.forEach((col, i) => {
      const offset = (tallest - col.length) * (NODE_H + ROW_GAP) / 2;
      col.forEach((id, j) => pos.set(id, { x: PAD + i * (NODE_W + COL_GAP), y: PAD + offset + j * (NODE_H + ROW_GAP) }));
    });
    return { pos, width: PAD * 2 + cols.length * (NODE_W + COL_GAP) - COL_GAP, height: PAD * 2 + tallest * (NODE_H + ROW_GAP) - ROW_GAP + 40 };
  }
  function rank(c) { return c.kind === 'layout' ? 0 : c.kind === 'page' ? 1 : 2; }

  function mount(root, data) {
    if (!document.getElementById('lyn-graph-css')) {
      const st = document.createElement('style');
      st.id = 'lyn-graph-css';
      st.textContent = css;
      document.head.appendChild(st);
    }
    data = { components: data.components || [], contexts: data.contexts || [], problems: data.problems || [] };
    const byId = new Map(data.components.map(c => [c.id, c]));
    const ctxById = new Map(data.contexts.map(c => [c.id, c]));
    const renderedBy = new Map(data.components.map(c => [c.id, []]));
    for (const c of data.components) for (const r of c.renders) if (r.component && renderedBy.has(r.component)) renderedBy.get(r.component).push({ from: c, use: r });
    const opts = { contexts: true, layouts: true, labels: true };
    let selected = null, filter = '';

    root.innerHTML = `<div class="lg">
  <div class="lg-list"><input type="search" placeholder="Filter components and contexts" aria-label="Filter components and contexts"><div class="lg-items"></div></div>
  <div class="lg-stage"><div class="lg-tools">
    <label><input type="checkbox" data-o="contexts" checked> Contexts</label>
    <label><input type="checkbox" data-o="layouts" checked> Layouts</label>
    <label><input type="checkbox" data-o="labels" checked> Props on arrows</label>
    <button type="button" data-zoom="0.8" aria-label="Zoom in">+</button><button type="button" data-zoom="1.25" aria-label="Zoom out">−</button><button type="button" data-fit>Fit</button></div>
    <div class="lg-legend"><span><i style="border-color:#64748b"></i>renders</span><span><i style="border-color:#8b5cf6;border-top-style:dashed"></i>layout wraps</span><span><i style="border-color:#0ea5e9;border-top-style:dotted"></i>reads context</span><span><i style="border-color:#f97316"></i>writes context</span></div>
    <svg role="group" aria-label="Component graph"></svg></div>
  <div class="lg-info" role="region" aria-label="Details"></div></div>`;
    const svg = root.querySelector('svg'), stage = root.querySelector('.lg-stage'), info = root.querySelector('.lg-info'), items = root.querySelector('.lg-items');
    let view = { x: 0, y: 0, w: 800, h: 600 }, size = { width: 800, height: 600 };
    const setView = () => svg.setAttribute('viewBox', `${view.x} ${view.y} ${view.w} ${view.h}`);
    const fit = () => {
      const r = stage.getBoundingClientRect(), ratio = (r.width || 800) / (r.height || 600);
      const w = Math.max(size.width, size.height * ratio), h = w / ratio;
      view = { x: (size.width - w) / 2, y: (size.height - h) / 2, w, h };
      setView();
    };

    // Moves the picture when the node that gets the focus is outside of it. Not under a pointer that is just pressing it
    let pointed = false;
    stage.addEventListener('pointerdown', () => { pointed = true; }, true);
    stage.addEventListener('click', () => { pointed = false; }, true);
    const bring = p => {
      if (p.x >= view.x && p.y >= view.y && p.x + NODE_W <= view.x + view.w && p.y + NODE_H <= view.y + view.h) return;
      view = { ...view, x: p.x + NODE_W / 2 - view.w / 2, y: p.y + NODE_H / 2 - view.h / 2 };
      setView();
    };

    function draw() {
      svg.textContent = '';
      const defs = el('defs', {}, svg);
      for (const [id, color] of [['render', '#64748b'], ['wrap', '#8b5cf6'], ['read', '#0ea5e9'], ['write', '#f97316']]) {
        const m = el('marker', { id: 'lg-a-' + id, viewBox: '0 0 10 10', refX: 9, refY: 5, markerWidth: 7, markerHeight: 7, orient: 'auto-start-reverse' }, defs);
        el('path', { d: 'M0,0 L10,5 L0,10 z', fill: color }, m);
      }
      const lay = layout(data, opts);
      size = lay;
      const edges = el('g', {}, svg), nodes = el('g', {}, svg);
      const near = selected ? neighbourhood(selected) : null;
      const edge = (from, to, cls, label, key) => {
        const a = lay.pos.get(from), b = lay.pos.get(to);
        if (!a || !b) return;
        const back = b.x <= a.x;
        const x1 = a.x + NODE_W, y1 = a.y + NODE_H / 2, x2 = back ? b.x + NODE_W : b.x, y2 = b.y + NODE_H / 2;
        const bend = back ? 60 : Math.max(30, (x2 - x1) / 2);
        const d = back ? `M${x1},${y1} C${x1 + bend},${y1} ${x2 + bend},${y2} ${x2},${y2}` : `M${x1},${y1} C${x1 + bend},${y1} ${x2 - bend},${y2} ${x2},${y2}`;
        const dim = near && !(near.has(from) && near.has(to)) ? ' dim' : '';
        const p = el('path', { d, class: `e ${cls}${dim}`, 'marker-end': `url(#lg-a-${cls})` }, edges);
        const t = el('title', {}, p); t.textContent = key;
        if (label && opts.labels && !dim) {
          const lx = (x1 + x2) / 2 + (back ? bend * .75 : 0), ly = (y1 + y2) / 2 - 4;
          const tx = el('text', { x: lx, y: ly, 'text-anchor': 'middle', class: 'el' + dim }, edges);
          tx.textContent = short(label, 34);
        }
      };
      for (const c of data.components) {
        const seen = new Map();
        for (const r of c.renders) if (r.component && byId.has(r.component)) {
          const s = seen.get(r.component) || new Set();
          r.props.forEach(p => s.add(p));
          seen.set(r.component, s);
        }
        for (const [to, props] of seen) edge(c.id, to, 'render', [...props].join(', ') || '(no props)', `${c.name} renders ${byId.get(to).name}`);
        if (opts.layouts) for (const l of c.layouts || []) if (byId.has(l)) edge(l, c.id, 'wrap', '', `${byId.get(l).name} wraps ${c.name}`);
      }
      if (opts.contexts) for (const x of data.contexts) {
        for (const w of x.writers) if (byId.has(w)) edge(w, 'ctx:' + x.id, 'write', '', `${byId.get(w).name} writes ${x.key}`);
        for (const r of x.readers) if (byId.has(r) && !x.writers.includes(r)) edge('ctx:' + x.id, r, 'read', '', `${byId.get(r).name} reads ${x.key}`);
      }
      const node = (id, cls, title, sub, onClick) => {
        const p = lay.pos.get(id);
        if (!p) return;
        const dim = near && !near.has(id) ? ' dim' : '';
        const g = el('g', { class: `n ${cls}${dim}${selected === id ? ' sel' : ''}`, transform: `translate(${p.x},${p.y})`, tabindex: 0, role: 'button', 'aria-pressed': selected === id, 'aria-label': `${title}, ${sub}`, 'data-id': id }, nodes);
        el('rect', { width: NODE_W, height: NODE_H }, g);
        const t1 = el('text', { x: 10, y: 19 }, g); t1.textContent = short(title, 25);
        const t2 = el('text', { x: 10, y: 35, class: 's' }, g); t2.textContent = short(sub, 29);
        const tt = el('title', {}, g); tt.textContent = id;
        g.addEventListener('click', ev => { ev.stopPropagation(); onClick(); });
        g.addEventListener('keydown', ev => { if (ev.key === 'Enter' || ev.key === ' ') { ev.preventDefault(); onClick(); } });
        g.addEventListener('focusin', () => { if (!pointed) bring(p); });
      };
      for (const c of data.components) {
        const sub = c.kind === 'page' ? (c.route || 'page') : `${c.kind} · ${c.props.length} prop${c.props.length === 1 ? '' : 's'}`;
        node(c.id, c.kind, c.name, sub, () => select(c.id));
      }
      if (opts.contexts) for (const x of data.contexts) node('ctx:' + x.id, 'ctx ' + x.kind, x.key, x.kind === 'server' ? 'server context' : 'browser context', () => select('ctx:' + x.id));
    }

    function neighbourhood(id) {
      const s = new Set([id]);
      if (id.startsWith('ctx:')) { const x = ctxById.get(id.slice(4)); if (x) [...x.readers, ...x.writers].forEach(n => s.add(n)); return s; }
      const c = byId.get(id);
      if (!c) return s;
      c.renders.forEach(r => r.component && s.add(r.component));
      (renderedBy.get(id) || []).forEach(u => s.add(u.from.id));
      (c.layouts || []).forEach(l => s.add(l));
      for (const o of data.components) if ((o.layouts || []).includes(id)) s.add(o.id);
      c.contexts.forEach(u => s.add('ctx:' + u.id));
      return s;
    }

    function list() {
      const f = filter.toLowerCase();
      const match = (...xs) => !f || xs.some(x => String(x || '').toLowerCase().includes(f));
      const groups = [['Pages', 'page'], ['Layouts', 'layout'], ['Components', 'component']];
      let html = '';
      for (const [label, kind] of groups) {
        const cs = data.components.filter(c => c.kind === kind && match(c.name, c.id, c.route, c.file)).sort((a, b) => a.name.localeCompare(b.name));
        if (!cs.length) continue;
        html += `<div class="lg-group">${label} (${cs.length})</div>` + cs.map(c => `<button type="button" class="lg-item${selected === c.id ? ' on' : ''}" aria-pressed="${selected === c.id}" data-id="${esc(c.id)}"><span>${esc(c.name)}</span><small>${c.kind === 'page' ? esc(c.route || '') : c.props.length}</small></button>`).join('');
      }
      const xs = data.contexts.filter(x => match(x.key, x.kind));
      if (xs.length) html += `<div class="lg-group">Contexts (${xs.length})</div>` + xs.map(x => `<button type="button" class="lg-item${selected === 'ctx:' + x.id ? ' on' : ''}" aria-pressed="${selected === 'ctx:' + x.id}" data-id="ctx:${esc(x.id)}"><span>${esc(x.key)}</span><small>${esc(x.kind)}</small></button>`).join('');
      items.innerHTML = html || '<div class="lg-group">Nothing matches</div>';
      items.querySelectorAll('.lg-item').forEach(b => b.onclick = () => select(b.dataset.id));
    }

    const link = id => {
      if (id.startsWith('ctx:')) { const x = ctxById.get(id.slice(4)); return `<button type="button" class="lg-link" data-go="${esc(id)}">${esc(x ? x.key : id)}</button>`; }
      const c = byId.get(id);
      return c ? `<button type="button" class="lg-link" data-go="${esc(id)}">${esc(c.name)}</button>` : `<code>${esc(id)}</code>`;
    };

    function details() {
      if (!selected) {
        const pages = data.components.filter(c => c.kind === 'page').length;
        const unused = data.components.filter(c => c.kind === 'component' && !(renderedBy.get(c.id) || []).length);
        info.innerHTML = `<h3>Component graph</h3><div class="lg-sub">${data.components.length} components · ${pages} pages · ${data.contexts.length} contexts</div>
<p>Click a component or a context to see its props and what it is connected to.</p>
${unused.length ? `<h4>Not rendered anywhere (${unused.length})</h4><ul>${unused.map(c => `<li>${link(c.id)}</li>`).join('')}</ul>` : ''}
${data.problems.length ? `<h4 class="lg-warn">Files the graph could not read (${data.problems.length})</h4><ul>${data.problems.map(p => `<li><code>${esc(p.file)}:${esc(p.line)}</code> ${esc(p.message)}</li>`).join('')}</ul>` : ''}`;
      } else if (selected.startsWith('ctx:')) {
        const x = ctxById.get(selected.slice(4));
        const who = id => byId.has(id) ? link(id) : `<code>${esc(id)}</code>`;
        info.innerHTML = `<h3><span class="lg-badge lg-k-${esc(x.kind)}">${esc(x.kind)}</span>${esc(x.key)}</h3>
<div class="lg-sub">${x.kind === 'server' ? 'Shared in one request, on the server' : 'Shared in the browser'}${x.default != null ? ` · default <code>${esc(x.default)}</code>` : ''}</div>
<h4>Written by (${x.writers.length})</h4>${x.writers.length ? `<ul>${x.writers.map(w => `<li>${who(w)}</li>`).join('')}</ul>` : '<p>Nobody: it keeps its default.</p>'}
<h4>Read by (${x.readers.length})</h4>${x.readers.length ? `<ul>${x.readers.map(r => `<li>${who(r)}</li>`).join('')}</ul>` : '<p>Nobody.</p>'}`;
      } else {
        const c = byId.get(selected);
        const users = renderedBy.get(c.id) || [];
        const wrapped = data.components.filter(o => (o.layouts || []).includes(c.id));
        const required = c.props.filter(p => p.required).map(p => p.name);
        const propRows = c.props.map(p => `<tr><td><code>${esc(p.name)}</code>${p.required ? '' : ' <span class="lg-sub">optional</span>'}</td><td><code>${esc(p.type || '')}</code></td><td><code>${esc(p.default ?? '')}</code></td></tr>`).join('');
        const missing = props => required.filter(r => r !== 'children' && !props.includes(r));
        info.innerHTML = `<h3><span class="lg-badge lg-k-${esc(c.kind)}">${esc(c.kind)}</span>${esc(c.name)}</h3>
<div class="lg-sub">${esc(c.file)}:${esc(c.line)}${c.route ? ` · ${esc(c.route)}` : ''}</div>
<h4>Props (${c.props.length})</h4>${c.props.length ? `<table><tr><th>Name</th><th>Type</th><th>Default</th></tr>${propRows}</table>` : '<p>None.</p>'}
<h4>Renders (${c.renders.length})</h4>${c.renders.length ? `<ul>${c.renders.map(r => `<li>${r.component ? link(r.component) : `<code class="lg-warn">&lt;${esc(r.tag)}&gt;</code> <span class="lg-warn">unknown</span>`} <span class="lg-sub">line ${esc(r.line)}</span><br><code>${esc(r.props.join(', ') || '(no props)')}</code></li>`).join('')}</ul>` : '<p>No other components.</p>'}
<h4>Rendered by (${users.length})</h4>${users.length ? `<ul>${users.map(u => { const m = missing(u.use.props); return `<li>${link(u.from.id)} <span class="lg-sub">${esc(u.from.file)}:${esc(u.use.line)}</span><br><code>${esc(u.use.props.join(', ') || '(no props)')}</code>${m.length ? `<br><span class="lg-warn">missing ${esc(m.join(', '))}</span>` : ''}</li>`; }).join('')}</ul>` : `<p>${c.kind === 'component' ? 'Nothing: no page or component uses it.' : 'Nothing: it is a ' + c.kind + '.'}</p>`}
${c.layouts && c.layouts.length ? `<h4>Inside layouts</h4><ul>${c.layouts.map(l => `<li>${link(l)}</li>`).join('')}</ul>` : ''}
${wrapped.length ? `<h4>Wraps (${wrapped.length})</h4><ul>${wrapped.map(o => `<li>${link(o.id)}</li>`).join('')}</ul>` : ''}
<h4>Contexts (${c.contexts.length})</h4>${c.contexts.length ? `<ul>${c.contexts.map(u => `<li>${link('ctx:' + u.id)} <span class="lg-badge lg-k-${esc(u.kind)}">${esc(u.kind)}</span>${u.access === 'write' ? 'reads and writes' : 'reads'}${u.variable ? ` as <code>${esc(u.variable)}</code>` : ''}</li>`).join('')}</ul>` : '<p>None.</p>'}`;
      }
      info.querySelector('h3').setAttribute('tabindex', '-1');
      info.querySelectorAll('[data-go]').forEach(b => b.onclick = () => select(b.dataset.go));
    }

    // Draws all three anew; what had the keyboard's focus has it again: the same node, entry of the list or link. A link
    // that is gone now gives it to the heading of the details
    const focusOf = () => {
      const at = document.activeElement;
      if (!at || !root.contains(at)) return null;
      for (const [box, attr] of [[svg, 'data-id'], [items, 'data-id'], [info, 'data-go']]) if (box.contains(at)) return { box, attr, id: at.getAttribute(attr) };
      return null;
    };
    function select(id) {
      const had = focusOf();
      selected = selected === id ? null : id;
      draw(); list(); details();
      if (!had) return;
      const again = [...had.box.querySelectorAll(`[${had.attr}]`)].find(e => e.getAttribute(had.attr) === had.id);
      (again || info.querySelector('h3')).focus({ preventScroll: true });
    }

    root.querySelector('input[type=search]').oninput = e => { filter = e.target.value; list(); };
    root.querySelectorAll('[data-o]').forEach(i => i.onchange = () => { opts[i.dataset.o] = i.checked; draw(); fit(); });
    root.querySelector('[data-fit]').onclick = fit;
    const zoom = (k, mx, my) => { view = { x: mx - (mx - view.x) * k, y: my - (my - view.y) * k, w: view.w * k, h: view.h * k }; setView(); };
    root.querySelectorAll('[data-zoom]').forEach(b => b.onclick = () => zoom(Number(b.dataset.zoom), view.x + view.w / 2, view.y + view.h / 2));
    let moved = false;
    svg.addEventListener('click', () => { if (!moved && selected) select(selected); });
    svg.addEventListener('wheel', ev => {
      ev.preventDefault();
      const r = svg.getBoundingClientRect(), k = ev.deltaY > 0 ? 1.12 : 1 / 1.12;
      const mx = view.x + (ev.clientX - r.left) / r.width * view.w, my = view.y + (ev.clientY - r.top) / r.height * view.h;
      zoom(k, mx, my);
    }, { passive: false });
    let drag = null;
    svg.addEventListener('pointerdown', ev => { if (ev.target.closest('.n')) return; moved = false; drag = { x: ev.clientX, y: ev.clientY, v: { ...view } }; stage.classList.add('drag'); window.addEventListener('pointermove', move); for (const end of ['pointerup', 'pointercancel']) window.addEventListener(end, stop); });
    const move = ev => {
      if (Math.abs(ev.clientX - drag.x) + Math.abs(ev.clientY - drag.y) > 3) moved = true;
      const r = svg.getBoundingClientRect();
      view = { ...drag.v, x: drag.v.x - (ev.clientX - drag.x) * view.w / r.width, y: drag.v.y - (ev.clientY - drag.y) * view.h / r.height };
      setView();
    };
    // (only while something is dragged: a page that draws the graph again and again doesn't collect listeners)
    const stop = () => { drag = null; stage.classList.remove('drag'); window.removeEventListener('pointermove', move); for (const end of ['pointerup', 'pointercancel']) window.removeEventListener(end, stop); };

    draw(); list(); details(); fit();
    return { select };
  }

  window.LynGraph = { mount, layout };
})();
