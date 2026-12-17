/*
 * Lyn runtime module: components. Components in markup the browser re-renders: __pe.c(component, props,
 * children, key). The compiler gives the component in the form the browser renders
 * (Lyn\Compiler\Client\Emitter::compileComponent): one without state is rendered in place, as part of the
 * markup around it; one with state is an Instance with its state and its own updates, a '#comp' VNode whose node
 * is its root element (or a wrapper, display:contents, when it has no single root element, as the server writes
 * it). The server's HTML gives the first render its state. It builds on the blocks module, which comes before
 * it; a page brings it with its components when one of them has such markup (see Lyn\Runtime\BrowserRuntime).
 */
__lyn.extend('components', ({ global, lyn, php, modules, report, reactive, unmount }) => {
  const blocks = modules.blocks;
  const { VNode, add, isEvent, create, createIn, same, patch, patchChildren, canAdopt, adopt, adoptChildren, runMounts } = blocks;

  const NO_STATE = Object.freeze({});

  const c = function (comp, given, children, key) {
    // Handlers in props are their owner's: they change the state of the markup that wrote them
    const owner = blocks.context();
    const own = {};
    for (const name in given) {
      const fn = given[name];
      own[name] = isEvent(name, fn) ? (s, p, e) => fn(owner.state, owner.props, e) : fn;
    }
    if (children !== undefined) own.children = children;
    const props = comp.all ? { props: own } : (comp.d ? Object.assign(comp.d(), own) : own);
    if (!comp.init) return renderComp({ state: NO_STATE, props, component: comp.name }, comp, NO_STATE) || [];
    const v = new VNode('#comp', props, null, key !== undefined && key !== null ? key : undefined, null, owner);
    v.tpl = comp;
    return v;
  };

  /** What comp renders for ctx (its state and props), as VNodes whose handlers get ctx; null if it fails. */
  function renderComp(ctx, comp, view) {
    const prev = blocks.swapContext(ctx);
    try {
      const out = [];
      add(out, comp.render(view, ctx.props));
      return out;
    } catch (err) {
      report(err, comp.name, 'rendering');
      return null;
    } finally {
      blocks.swapContext(prev);
    }
  }

  /** The VNode that is a component's root element, when what it renders is one element. */
  function rootOf(vnodes) {
    const v = vnodes.length === 1 ? vnodes[0] : null;
    return v !== null && v.tag !== null && v.tag !== '#comp' && v.tag !== '#node' ? v : null;
  }

  function Instance(v) {
    this.owner = v; // the '#comp' VNode showing it now
    this.ctx = { state: null, props: v.attrs, component: v.tpl.name };
    this.view = null; // its state, read without the proxy by its markup
    this.vnodes = [];
    this.wrapped = false;
    this.scheduled = false;
    this.renderer = { update: this.schedule.bind(this), name: v.tpl.name }; // (see lyn.rendering)
  }

  /** Makes target (a state object: its initial values) its state. */
  Instance.prototype.start = function (target) {
    const comp = this.owner.tpl;
    const schedule = this.renderer.update;
    if (comp.context && modules.context) {
      const self = this;
      modules.context.bind(target, comp.context, { get isConnected() { return self.owner.el.isConnected; } }, schedule);
    }
    this.view = target;
    this.ctx.state = reactive(target, schedule);
  };

  Instance.prototype.render = function () {
    const prev = lyn.rendering;
    lyn.rendering = this.renderer;
    try {
      return renderComp(this.ctx, this.owner.tpl, this.view);
    } finally {
      lyn.rendering = prev;
    }
  };

  /** Builds the instance's node for vnodes, for a place in parent (null: where create() is building). */
  Instance.prototype.build = function (vnodes, parent, mounts) {
    const root = rootOf(vnodes);
    this.wrapped = root === null;
    let el;
    if (root !== null) {
      el = parent ? createIn(parent, root, mounts) : create(root, mounts);
    } else {
      el = document.createElement('div');
      el.setAttribute('style', 'display:contents');
      for (let i = 0; i < vnodes.length; i++) el.appendChild(create(vnodes[i], mounts));
    }
    el.__lynC = this; // for the DevTools extension (devtools/): the element's component, with its state
    return el;
  };

  /** Renders again (its state or its props changed), touching only what changed. */
  Instance.prototype.update = function (mounts) {
    const next = this.render();
    if (next === null) return; // it shows what it showed
    const v = this.owner;
    const root = rootOf(next);
    if (!this.wrapped && root !== null && same(this.vnodes[0], root)) {
      patch(this.vnodes[0], root, mounts);
      v.el = root.el;
    } else if (this.wrapped && root === null) {
      patchChildren(v.el, this.vnodes, next, null, null, mounts);
    } else {
      const parent = v.el.parentNode;
      const el = this.build(next, parent, mounts);
      if (parent) {
        parent.replaceChild(el, v.el);
        unmount(v.el);
      }
      v.el = el;
    }
    this.vnodes = next;
  };

  /** Its own updates, when its state changes: once per task, while it is on the page. */
  Instance.prototype.schedule = function () {
    if (this.scheduled) return;
    this.scheduled = true;
    queueMicrotask(() => {
      this.scheduled = false;
      if (!this.owner.el.isConnected) return; // gone from the page
      const outer = blocks.swapNewDom(false);
      const mounts = [];
      try {
        this.update(mounts);
      } catch (err) {
        report(err, this.owner.tpl.name, 'updating'); // the component keeps what it showed; the others go on
      }
      if (mounts.length > 0) runMounts(mounts);
      if (blocks.swapNewDom(outer)) lyn.hydrateAll();
    });
  };

  function initialState(v) {
    try {
      return v.tpl.init(v.attrs);
    } catch (err) {
      report(err, v.tpl.name, 'computing the initial state');
      return {};
    }
  }

  /** v's instance, with its state, and what it renders first. */
  function startComp(v, state) {
    const inst = (v.vals = new Instance(v));
    inst.start(state);
    inst.vnodes = inst.render() || [];
    return inst;
  }

  function createComp(v, mounts) {
    const inst = startComp(v, initialState(v));
    return (v.el = inst.build(inst.vnodes, null, mounts));
  }

  /** The first render: takes over the HTML the server rendered for the component, with its state (data-pe-s). */
  function adoptComp(node, v, mounts) {
    let state = null;
    try {
      state = php.parseJson(node.getAttribute('data-pe-s'));
    } catch (err) {
      report(err, v.tpl.name, 'reading the server state');
    }
    node.removeAttribute('data-pe-s');
    const inst = startComp(v, state !== null && typeof state === 'object' ? state : initialState(v));
    const vnodes = inst.vnodes;
    const root = rootOf(vnodes);
    inst.wrapped = root === null;
    if (root !== null ? canAdopt(node, root) : node.getAttribute('style') === 'display:contents') {
      if (root !== null) adopt(node, root, mounts);
      else adoptChildren(node, null, null, vnodes, mounts);
      v.el = node;
      node.__lynC = inst;
      return;
    }
    // The server's HTML isn't what the browser renders: build it
    const parent = node.parentNode;
    v.el = inst.build(vnodes, parent, mounts);
    parent.replaceChild(v.el, node);
    unmount(node);
  }

  function patchComp(old, v, mounts) {
    const inst = (v.vals = old.vals);
    inst.owner = v;
    inst.ctx.props = v.attrs;
    inst.update(mounts);
  }

  blocks.comp = { create: createComp, adopt: adoptComp, patch: patchComp };
  lyn.c = c;
  global.__pe.c = c;
});
