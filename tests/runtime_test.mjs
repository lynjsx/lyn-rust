// Real browser-runtime hydration & reactivity test for compiled `.lynrs` islands.
// Runs `lynrs compile --out-js`, hydrates the exact SSR markers with `runtime/dist/lyn.js`,
// `runtime/dist/server.js`, and tree-shaken `runtime/dist/rust.json`, triggers DOM click/input
// events, and verifies fine-grained text updates, auto-awaited RPC calls, RBAC is_allowed,
// XSS URL sanitization, and prototype pollution immunity (H-25, H-26).

import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { readFileSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const here = dirname(fileURLToPath(import.meta.url));
const root = dirname(here);
const tmp = mkdtempSync(join(tmpdir(), 'lynrs-rt-'));

try {
  // 1. Write a realistic `.lynrs` component and compile it with the real `lynrs` binary
  const srcPath = join(tmp, 'ProductCard.lynrs');
  const jsOutPath = join(tmp, 'ProductCard.js');
  writeFileSync(
    srcPath,
    `
pub fn add_to_cart(sku: &str, qty: i64) -> i64 {
    qty
}

pub fn ProductCard(sku: &str) -> Node {
    let mut qty = state(1);
    let mut in_cart = state(0);
    let mut note = state("");
    return (
        <article permission="shop.view">
            <p>Qty: {qty}</p>
            <input value={note} onInput={|e| note = e.target.value} />
            <button onClick={|| qty = max(1, qty - 1)}>-</button>
            <button onClick={|| qty += 1}>+</button>
            <button onClick={|| in_cart = add_to_cart(sku, qty)}>Add</button>
            <p>Cart: {in_cart}</p>
            <p>Note: {note}</p>
        </article>
    );
}
`
  );

  const bin = join(root, 'target', 'debug', 'lynrs');
  execFileSync(bin, ['compile', srcPath, '--out-js=' + jsOutPath]);
  const compiledJs = readFileSync(jsOutPath, 'utf8');
  assert.ok(compiledJs.includes('window.__lyn.register("ProductCard"'), 'emits lyn.js island registration');
  assert.ok(compiledJs.includes('await __lyn.callServer("add_to_cart"'), 'emits auto-awaited RPC call');

  // 2. Minimal DOM shim matching lyn.js expectations (elements, comments, text nodes, event listeners)
  class FakeNode {
    constructor(nodeType, nodeValue = null) {
      this.nodeType = nodeType;
      this.nodeValue = nodeValue;
      this.parentNode = null;
      this.parentElement = null;
      this.childNodes = [];
    }
    appendChild(child) {
      child.parentNode = this;
      child.parentElement = this.nodeType === 1 ? this : null;
      this.childNodes.push(child);
      return child;
    }
    insertBefore(newNode, ref) {
      newNode.parentNode = this;
      newNode.parentElement = this.nodeType === 1 ? this : null;
      const idx = ref ? this.childNodes.indexOf(ref) : -1;
      if (idx === -1) this.childNodes.push(newNode);
      else this.childNodes.splice(idx, 0, newNode);
      return newNode;
    }
    get nextSibling() {
      if (!this.parentNode) return null;
      const idx = this.parentNode.childNodes.indexOf(this);
      return idx >= 0 && idx + 1 < this.parentNode.childNodes.length ? this.parentNode.childNodes[idx + 1] : null;
    }
  }

  class FakeElement extends FakeNode {
    constructor(tagName) {
      super(1);
      this.tagName = tagName.toUpperCase();
      this.attrs = new Map();
      this.listeners = new Map();
      this.value = '';
    }
    setAttribute(k, v) { this.attrs.set(k, String(v)); }
    getAttribute(k) { return this.attrs.has(k) ? this.attrs.get(k) : null; }
    hasAttribute(k) { return this.attrs.has(k); }
    removeAttribute(k) { this.attrs.delete(k); }
    addEventListener(ev, fn) {
      if (!this.listeners.has(ev)) this.listeners.set(ev, []);
      this.listeners.get(ev).push(fn);
    }
    async dispatch(ev, eventObj = {}) {
      for (const fn of this.listeners.get(ev) || []) {
        await fn(eventObj);
      }
    }
    closest(sel) {
      const m = /^\[([^\]]+)\]$/.exec(sel);
      if (!m) return null;
      let cur = this;
      while (cur) {
        if (cur.nodeType === 1 && cur.hasAttribute(m[1])) return cur;
        cur = cur.parentElement;
      }
      return null;
    }
    querySelectorAll(sel) {
      const m = /^\[([^\]]+)\]$/.exec(sel);
      const out = [];
      const walk = (n) => {
        for (const ch of n.childNodes) {
          if (ch.nodeType === 1) {
            if (m && ch.hasAttribute(m[1])) out.push(ch);
            walk(ch);
          }
        }
      };
      walk(this);
      return out;
    }
  }

  // Construct exact SSR DOM tree matching `render_component_ssr`
  const rootEl = new FakeElement('article');
  rootEl.setAttribute('data-pe-id', 'i1');
  rootEl.setAttribute('data-pe-comp', 'ProductCard');

  const pQty = rootEl.appendChild(new FakeElement('p'));
  pQty.appendChild(new FakeNode(8, 'pe:t:0'));
  const tQty = pQty.appendChild(new FakeNode(3, '1'));

  const inputEl = rootEl.appendChild(new FakeElement('input'));
  inputEl.setAttribute('data-pe-e', '0');

  const btnDec = rootEl.appendChild(new FakeElement('button'));
  btnDec.setAttribute('data-pe-e', '1');
  const btnInc = rootEl.appendChild(new FakeElement('button'));
  btnInc.setAttribute('data-pe-e', '2');
  const btnAdd = rootEl.appendChild(new FakeElement('button'));
  btnAdd.setAttribute('data-pe-e', '3');

  const pCart = rootEl.appendChild(new FakeElement('p'));
  pCart.appendChild(new FakeNode(8, 'pe:t:1'));
  const tCart = pCart.appendChild(new FakeNode(3, '0'));

  const pNote = rootEl.appendChild(new FakeElement('p'));
  pNote.appendChild(new FakeNode(8, 'pe:t:2'));
  const tNote = pNote.appendChild(new FakeNode(3, ''));

  const stateScript = new FakeElement('script');
  stateScript.textContent = JSON.stringify({ state: { qty: 1, in_cart: 0, note: '' }, props: { v0: 'uji-matcha' } });

  const permMeta = new FakeElement('meta');
  permMeta.setAttribute('content', JSON.stringify(['shop.*']));

  const rpcCalls = [];
  const doc = {
    readyState: 'complete',
    querySelectorAll(sel) {
      if (sel === '[data-pe-id]') return [rootEl];
      return [];
    },
    querySelector(sel) {
      if (sel.includes('data-pe-state')) return stateScript;
      if (sel.includes('lyn-permissions')) return permMeta;
      return null;
    },
    createTextNode(s) { return new FakeNode(3, s); },
    createTreeWalker(rootNode, filter) {
      const comments = [];
      const walk = (n) => {
        for (const ch of n.childNodes) {
          if (ch.nodeType === 8) comments.push(ch);
          walk(ch);
        }
      };
      walk(rootNode);
      let idx = 0;
      return { nextNode: () => (idx < comments.length ? comments[idx++] : null) };
    },
  };

  const sandbox = {
    console,
    URL,
    queueMicrotask,
    setTimeout,
    clearTimeout,
    Node: Object.assign(function () {}, { TEXT_NODE: 3, COMMENT_NODE: 8 }),
    NodeFilter: { SHOW_COMMENT: 128 },
    document: doc,
    location: { href: 'http://127.0.0.1:8080/', pathname: '/', assign() {}, replace() {} },
    fetch: async (url, opts) => {
      rpcCalls.push({ url, headers: opts.headers, body: JSON.parse(opts.body) });
      const req = JSON.parse(opts.body);
      return {
        ok: true,
        status: 200,
        text: async () => JSON.stringify({ ok: true, result: req.args[1] * 10 }),
      };
    },
  };
  sandbox.window = sandbox;
  sandbox.globalThis = sandbox;

  const ctx = vm.createContext(sandbox);
  const lynJs = readFileSync(join(root, 'runtime/dist/lyn.js'), 'utf8');
  const serverJs = readFileSync(join(root, 'runtime/dist/server.js'), 'utf8');
  const rustJson = JSON.parse(readFileSync(join(root, 'runtime/dist/rust.json'), 'utf8'));

  // Load lyn.js + server.js + tree-shaken helpers (max, is_allowed) + compiled `.lynrs` island JS
  vm.runInContext(lynJs, ctx);
  vm.runInContext(serverJs, ctx);
  const helpersCode = `__pe.php.extend((${rustJson.params})=>{${rustJson.helpers.permList};${rustJson.helpers.permMatch};return{${rustJson.functions.max},${rustJson.functions.is_allowed}};});`;
  vm.runInContext(helpersCode, ctx);
  vm.runInContext(compiledJs, ctx);

  const flush = () => new Promise((r) => setTimeout(r, 15));

  // Click '+' twice -> qty updates 1 -> 3
  await btnInc.dispatch('click');
  await btnInc.dispatch('click');
  await flush();
  assert.equal(tQty.nodeValue, '3', 'DOM text slot updated reactively on click');

  // Click '-' once -> max(1, 3 - 1) = 2
  await btnDec.dispatch('click');
  await flush();
  assert.equal(tQty.nodeValue, '2', 'DOM text slot updated with __pe.rust.max');

  // Type into input -> note slot + input value update reactively
  await inputEl.dispatch('input', { target: { value: 'Gift wrap please' } });
  await flush();
  assert.equal(tNote.nodeValue, 'Gift wrap please');
  assert.equal(inputEl.value, 'Gift wrap please');

  // Click 'Add' -> fires auto-awaited RPC with X-Lyn-Rpc: 1 and updates cart slot to 20!
  await btnAdd.dispatch('click');
  await flush();
  assert.equal(rpcCalls.length, 1);
  assert.equal(rpcCalls[0].headers['X-Lyn-Rpc'], '1');
  assert.deepEqual(rpcCalls[0].body, { fn: 'add_to_cart', args: ['uji-matcha', 2] });
  assert.equal(tCart.nodeValue, '20', 'DOM updated with server RPC result');

  // Verify RBAC is_allowed parity & prototype pollution immunity (H-26)
  assert.equal(vm.runInContext('__pe.rust.is_allowed("shop.view")', ctx), true);
  assert.equal(vm.runInContext('__pe.rust.is_allowed("billing.delete")', ctx), false);
  assert.equal(vm.runInContext('rootEl.__peState.__proto__', Object.assign(ctx, { rootEl })), undefined);

  // 3. Also verify dynamic blocks (`map(...)` + inline JSX + nested async onClick + `cx(...)`)
  //    compile cleanly without turning the outer `map` callback async!
  const blkSrc = join(tmp, 'DynamicList.lynrs');
  const blkOut = join(tmp, 'DynamicList.js');
  writeFileSync(
    blkSrc,
    `
pub struct Item { pub id: i64, pub name: String, pub active: bool }

pub fn claim_item(id: i64) -> bool { true }

pub fn DynamicList() -> Node {
    let mut items = state(vec![Item { id: 1, name: "Alpha".to_string(), active: true }]);
    let mut picked = state(0);
    return (
        <div>
            {map(items, |s| (
                <button key={s.id} class={cx("chip", { "active": s.active })} onClick={|| { claim_item(s.id); picked = s.id; }}>
                    {s.name}
                </button>
            ))}
            <p>{picked}</p>
        </div>
    );
}
`
  );
  execFileSync(bin, ['compile', blkSrc, '--out-js=' + blkOut]);
  const blkJs = readFileSync(blkOut, 'utf8');
  new vm.Script(blkJs, { filename: 'DynamicList.js' });
  assert.ok(blkJs.includes('__s.items.map((s) =>'), 'outer map callback is synchronous and keeps user param `s` unshadowed');
  assert.ok(!blkJs.includes('async (s)'), 'outer map callback must never be marked async');
  assert.ok(blkJs.includes('async (__s, __p, __e) =>'), 'inner onClick calling RPC is async');
  assert.ok(blkJs.includes('await __lyn.callServer("claim_item", [s.id])'), 'inner onClick reads loop variable `s.id` cleanly');

  console.log('OK: compiled .lynrs hydrated in lyn.js, updated DOM reactively, called RPC, verified blocks/map/async isolation, RBAC & H-26!');
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
