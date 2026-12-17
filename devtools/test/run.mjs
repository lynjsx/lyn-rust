// Tests the panel in a real Chrome against examples/board: `node devtools/test/run.mjs`.
//
// It serves the example with `lyn serve`, and in front of it a server that adds this folder's files under
// /__lyn_devtools/, so that harness.html (the page in one frame, the panel in another, a stand-in for
// chrome.devtools between them) has the page's origin. Then it clicks through both frames over the DevTools
// protocol.
//
//   --keep               leaves the servers running and prints the harness URL, to try the panel by hand
//   --screenshot=<file>  saves a picture of the harness when the checks are done (--theme=dark: the dark theme)
// CHROME=/path/to/chrome sets the browser.
import { spawn } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs';
import { createServer as createHttpServer } from 'node:http';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { dirname, extname, join, normalize } from 'node:path';
import { fileURLToPath } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const devtools = dirname(here);
const repo = dirname(devtools);
const option = (name) => {
  const arg = process.argv.slice(2).find((a) => a === '--' + name || a.startsWith('--' + name + '='));
  return arg === undefined ? null : arg.includes('=') ? arg.slice(arg.indexOf('=') + 1) : true;
};

const chrome = process.env.CHROME || [
  '/Applications/Google Chrome.app/Contents/MacOS/Google Chrome',
  '/usr/bin/google-chrome',
  '/usr/bin/chromium',
].find((p) => existsSync(p));
if (!chrome) throw new Error('Chrome not found: set CHROME=/path/to/chrome');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const freePort = () => new Promise((resolve) => {
  const s = createServer();
  s.listen(0, '127.0.0.1', () => {
    const { port } = s.address();
    s.close(() => resolve(port));
  });
});

// The example, and the server in front of it
const appPort = await freePort();
const app = spawn('php', [join(repo, 'bin/lyn'), 'serve', join(repo, 'examples/board'), '--port=' + appPort, '--no-hot'], { stdio: 'ignore' });
const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8', '.png': 'image/png', '.json': 'application/json' };
const PREFIX = '/__lyn_devtools/';
const front = createHttpServer(async (req, res) => {
  try {
    const path = new URL(req.url, 'http://x').pathname;
    if (path.startsWith(PREFIX)) {
      const file = normalize(join(devtools, path.slice(PREFIX.length)));
      if (!file.startsWith(devtools) || !existsSync(file)) {
        res.writeHead(404).end('Not found');
        return;
      }
      res.writeHead(200, { 'Content-Type': TYPES[extname(file)] || 'application/octet-stream', 'Cache-Control': 'no-store' }).end(readFileSync(file));
      return;
    }
    const chunks = [];
    for await (const chunk of req) chunks.push(chunk);
    const headers = { ...req.headers };
    delete headers.host;
    delete headers.connection;
    delete headers['content-length'];
    if (headers.origin) headers.origin = `http://127.0.0.1:${appPort}`; // (server functions refuse other origins)
    const answer = await fetch(`http://127.0.0.1:${appPort}${req.url}`, {
      method: req.method,
      headers,
      body: chunks.length > 0 ? Buffer.concat(chunks) : undefined,
      redirect: 'manual',
    });
    const out = {};
    answer.headers.forEach((value, name) => {
      if (!['content-encoding', 'content-length', 'transfer-encoding', 'connection'].includes(name)) out[name] = value;
    });
    res.writeHead(answer.status, out).end(Buffer.from(await answer.arrayBuffer()));
  } catch (err) {
    res.writeHead(502).end(String(err));
  }
});
const frontPort = await freePort();
await new Promise((r) => front.listen(frontPort, '127.0.0.1', r));
const origin = `http://127.0.0.1:${frontPort}`;
for (let i = 0; i < 100; i++) {
  try {
    if ((await fetch(origin + '/')).ok) break;
  } catch { /* not up yet */ }
  await sleep(100);
}
const harness = `${origin}${PREFIX}test/harness.html` + (option('theme') ? '?theme=' + option('theme') : '');

if (option('keep')) {
  console.log('The panel beside examples/board: ' + harness + '\nCtrl+C stops it.');
  process.on('SIGINT', () => {
    app.kill();
    process.exit(0);
  });
  await new Promise(() => {});
}

// Chrome
const cdpPort = await freePort();
const browser = spawn(chrome, [
  '--headless=new', `--remote-debugging-port=${cdpPort}`, `--user-data-dir=${mkdtempSync(join(tmpdir(), 'lyn-devtools-chrome-'))}`,
  '--no-first-run', '--window-size=1280,900', 'about:blank',
], { stdio: 'ignore' });
process.on('exit', () => {
  browser.kill();
  app.kill();
});

let target;
for (let i = 0; i < 100 && !target; i++) {
  try {
    target = (await (await fetch(`http://127.0.0.1:${cdpPort}/json/list`)).json()).find((t) => t.type === 'page');
  } catch {
    await sleep(100);
  }
}
const ws = new WebSocket(target.webSocketDebuggerUrl);
await new Promise((r) => ws.addEventListener('open', r));
let nextId = 0;
const pending = new Map();
const pageErrors = [];
ws.addEventListener('message', (m) => {
  const msg = JSON.parse(m.data);
  if (msg.id && pending.has(msg.id)) {
    pending.get(msg.id)(msg);
    pending.delete(msg.id);
  }
  if (msg.method === 'Runtime.exceptionThrown') pageErrors.push(msg.params.exceptionDetails.exception?.description || msg.params.exceptionDetails.text);
});
const send = (method, params = {}) => new Promise((resolve) => {
  const id = ++nextId;
  pending.set(id, resolve);
  ws.send(JSON.stringify({ id, method, params }));
});
const js = async (expression) => {
  const res = await send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true });
  if (res.result.exceptionDetails) throw new Error(res.result.exceptionDetails.exception?.description || res.result.exceptionDetails.text);
  return res.result.result.value;
};

let failed = 0;
let passed = 0;
function check(what, ok, got) {
  if (ok) {
    passed++;
    return;
  }
  failed++;
  console.log('FAIL ' + what + (got === undefined ? '' : '\n     got: ' + JSON.stringify(got)));
}
/** Waits until the expression is truthy in the harness page; returns its value (falsy after 3 seconds). */
async function until(expression) {
  let value;
  for (let i = 0; i < 60; i++) {
    value = await js(expression);
    if (value) return value;
    await sleep(50);
  }
  return value;
}

await send('Runtime.enable');
await send('Page.enable');
await send('Page.navigate', { url: harness });

// A and P are the page's and the panel's documents; the helpers read and click as a person would
await until(`document.getElementById('app')?.contentDocument?.querySelector('.card') && document.getElementById('panel')?.contentDocument?.querySelector('#tree .node') ? 1 : 0`);
await js(`
  window.A = () => document.getElementById('app').contentDocument;
  window.P = () => document.getElementById('panel').contentDocument;
  window.tree = () => [...P().querySelectorAll('#tree .node')].map((n) => n.children[1].textContent);
  window.node = (text, nth = 0) => [...P().querySelectorAll('#tree .node')].filter((n) => n.children[1].textContent === text)[nth];
  window.row = (key) => [...P().querySelectorAll('#detail .row')].find((r) => r.querySelector('.k')?.textContent === key + ':');
  window.val = (key) => row(key)?.querySelector('.v')?.textContent ?? null;
  window.dbl = (el) => el.dispatchEvent(new MouseEvent('dblclick', { bubbles: true }));
  window.key = (el, k, more = {}) => el.dispatchEvent(new KeyboardEvent('keydown', { key: k, bubbles: true, cancelable: true, ...more }));
  1`);

// --- the tree
const tree = await js('tree()');
check('the island is listed first', tree[0] === '<Board>', tree);
const cards = tree.filter((t) => t.startsWith('<TaskCard'));
const count = await js(`A().querySelectorAll('.card').length`);
check('one <TaskCard> per card, with its key', cards.length === count && cards[0] === '<TaskCard key="1">', cards);
check('a checklist is inside its card', tree[tree.indexOf('<TaskCard key="1">') + 1] === '<Checklist>', tree);
check('the island says it is one', await js(`node('<Board>').querySelector('.kind').textContent`) === 'island');
check('components without state are not listed', !tree.some((t) => t.includes('Pill') || t.includes('Avatar')), tree);

// --- an island's state and props
await js(`node('<Board>').click()`);
check('selecting shows its state', await until(`val('$sort') === '"added"'`), await js(`P().querySelector('#detail').textContent`));
check('a list is summed up', (await js(`val('$tasks')`))?.startsWith(count + ' items'), await js(`val('$tasks')`));
check('an island has the props its browser code reads: here none', await js(`P().querySelector('#detail').textContent.includes('None that its code in the browser reads.')`));

await js(`A().querySelector('.toolbar button:nth-of-type(2)').click()`);
check('a change in the page shows in the panel', await until(`val('$sort') === '"points"'`), await js(`val('$sort')`));
check('and is marked as changed', await js(`row('$sort').classList.contains('flash')`));

// --- changing state from the panel
await js(`row('$hideDone').querySelector('input[type=checkbox]').click()`);
const done = await js(`A().querySelectorAll('.card.done').length`);
check('a checkbox changes a bool', await until(`A().querySelector('.toolbar input').checked && A().querySelectorAll('.card.done').length === 0`), done);
await js(`row('$hideDone').querySelector('input[type=checkbox]').click()`);
await until(`A().querySelectorAll('.card').length === ${count}`);

await js(`dbl(row('$draft').querySelector('.v'))`);
check('double-click opens an editor with the value as JSON', await js(`row('$draft').querySelector('.editor input')?.value`) === '""');
await js(`{ const f = row('$draft').querySelector('.editor input'); f.value = '"Ship it"'; key(f, 'Enter'); }`);
check('Enter saves it into the page', await until(`A().querySelector('.add input').value === 'Ship it'`), await js(`A().querySelector('.add input').value`));
check('the editor closes', await until(`val('$draft') === '"Ship it"' && !P().querySelector('.editor')`));

await js(`row('$draft').querySelector('.edit').click()`);
await js(`{ const f = row('$draft').querySelector('.editor input'); f.value = 'no quotes'; key(f, 'Enter'); }`);
check('a string can be typed without quotes', await until(`A().querySelector('.add input').value === 'no quotes'`));

await js(`row('$nextId').querySelector('.edit').click()`);
await js(`{ const f = row('$nextId').querySelector('.editor input'); f.value = 'oops'; key(f, 'Enter'); }`);
check('what is not JSON is refused, with the reason', await until(`P().querySelector('.editor .problem:not([hidden])')?.textContent.startsWith('Not JSON')`), await js(`P().querySelector('.editor')?.textContent`));
await js(`key(row('$nextId').querySelector('.editor input'), 'Escape')`);
check('Esc cancels', await until(`!P().querySelector('.editor')`));

// A value inside a list, and a whole list as JSON
await js(`row('$tasks').querySelector('.tw').click()`);
await until(`row('0')`);
await js(`row('0').querySelector('.tw').click()`);
await until(`row('title')`);
await js(`dbl(row('title').querySelector('.v'))`);
await js(`{ const f = row('title').querySelector('.editor input'); f.value = '"Renamed"'; key(f, 'Enter'); }`);
check('a nested value changes its row', await until(`[...A().querySelectorAll('.card .title')].some((b) => b.textContent.includes('Renamed'))`), await js(`A().querySelector('.tasks').textContent`));

await js(`row('$tasks').querySelector('.tw').click()`);
await js(`row('$tasks').querySelector('.edit').click()`);
check('a list is edited as JSON in a text area', await js(`row('$tasks').querySelector('textarea')?.value.startsWith('[')`));
await js(`{ const f = row('$tasks').querySelector('textarea'); f.value = JSON.stringify(JSON.parse(f.value).slice(0, 2)); key(f, 'Enter', { ctrlKey: true }); }`);
check('saving it re-renders the list', await until(`A().querySelectorAll('.card').length === 2`), await js(`A().querySelectorAll('.card').length`));
check('and the tree follows', await until(`tree().filter((t) => t.startsWith('<TaskCard')).length === 2`), await js('tree()'));

// --- a component the browser renders
const firstCard = await js(`tree().find((t) => t.startsWith('<TaskCard'))`);
await js(`node(${JSON.stringify(firstCard)}).click()`);
check('a component shows its own state', await until(`val('$open') === 'false'`), await js(`P().querySelector('#detail').textContent`));
check('and the props it was given, handlers included', await js(`val('task')?.includes('keys') && val('onToggle') === 'function'`), await js(`[val('task'), val('onToggle')]`));
check('props cannot be edited', await js(`row('task').querySelector('.edit') === null && row('$open').querySelector('.edit') !== null`));
await js(`row('$open').querySelector('input[type=checkbox]').click()`);
check('changing it re-renders only that component', await until(`A().querySelectorAll('.card .details').length === 1`), await js(`A().querySelectorAll('.card .details').length`));
await js(`A().querySelector('.card .title').click()`);
check('and its own handler still works on it', await until(`val('$open') === 'false' && A().querySelectorAll('.card .details').length === 0`));

await js(`node('<Checklist>').click()`);
await until(`val('$ticked')`);
await js(`row('$ticked').querySelector('.tw').click()`);
await until(`row('1')`);
await js(`row('1').querySelector('input[type=checkbox]').click()`);
check('a component inside a component', await until(`A().querySelector('.card .checklist .progress').textContent.startsWith('1/')`), await js(`A().querySelector('.card .checklist').textContent`));

// --- showing it on the page
await js(`node('<Checklist>').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))`);
check('hovering a row outlines the component in the page', await until(`A().querySelector('[data-lyn-devtools]')?.textContent.startsWith('<Checklist>')`));
const box = await js(`(() => { const o = A().querySelector('[data-lyn-devtools]').getBoundingClientRect(), c = A().querySelector('.checklist').getBoundingClientRect(); return [o.left - c.left, o.top - c.top, o.width - c.width, o.height - c.height].map(Math.round); })()`);
check('exactly over it', box.every((d) => d === 0), box);
await js(`P().querySelector('#tree').dispatchEvent(new MouseEvent('mouseleave'))`);
check('leaving the tree removes the outline', await until(`!A().querySelector('[data-lyn-devtools]')`));

await js(`P().querySelector('#detail .actions button').click()`);
check('"Show in Elements" hands DevTools its root element', await until(`window.inspected?.className === 'checklist'`), await js(`window.inspected?.outerHTML?.slice(0, 80)`));
await js(`P().querySelectorAll('#detail .actions button')[1].click()`);
check('"Log to console" leaves it in $lyn', await until(`document.getElementById('app').contentWindow.$lyn?.component.endsWith('Checklist')`));

// --- picking on the page
await js(`P().querySelector('#pick').click()`);
await until(`P().querySelector('#pick').getAttribute('aria-pressed') === 'true'`);
await sleep(100);
const before = await js(`A().querySelectorAll('.card')[1].querySelector('.title').textContent`);
await js(`{ const t = A().querySelectorAll('.card')[1].querySelector('.title'); t.dispatchEvent(new MouseEvent('mousemove', { bubbles: true })); t.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true })); }`);
const second = await js(`tree().filter((t) => t.startsWith('<TaskCard'))[1]`);
check('clicking the page selects the component there', await until(`P().querySelector('#tree .node.selected')?.children[1].textContent === ${JSON.stringify(second)}`), await js(`P().querySelector('#tree .node.selected')?.textContent`));
check('without the page getting the click', await js(`A().querySelectorAll('.card')[1].querySelector('.title').textContent`) === before && await js(`A().querySelectorAll('.card .details').length`) === 0);
check('and picking ends', await until(`P().querySelector('#pick').getAttribute('aria-pressed') === 'false'`));

// --- the filter
await js(`{ const f = P().querySelector('#filter'); f.value = 'check'; f.dispatchEvent(new Event('input', { bubbles: true })); }`);
const filtered = await js('tree()');
check('the filter keeps matches and what they are inside', filtered.length === 5 && filtered[0] === '<Board>' && filtered[2] === '<Checklist>', filtered);
await js(`{ const f = P().querySelector('#filter'); f.value = ''; f.dispatchEvent(new Event('input', { bubbles: true })); }`);

// --- server calls
// (an owner the page has no name for: its markup asks the server)
await js(`A().querySelector('.board').__peState.tasks[0].owner = 9`);
check('a server function call is counted on its tab', await until(`P().querySelector('#calls-count').textContent === '1'`), await js(`P().querySelector('#calls-count').textContent`));
await js(`P().querySelector('[data-view=calls]').click()`);
await until(`P().querySelector('#calls-list .entry .result')?.textContent.startsWith('→')`);
const line = String(await js(`P().querySelector('#calls-list').textContent`));
check('with its arguments, result and where it came from', line.includes('ownerName(9) → "Nobody"') && line.includes('from markup') && line.includes('200'), line);
await js(`P().querySelector('#calls-list .entry .line').click()`);
check('opening it shows them in full', await until(`P().querySelector('#calls-list .entry .body')?.textContent.includes('Arguments')`));

// --- errors
await js(`document.getElementById('app').contentWindow.eval("window.dispatchEvent(new CustomEvent('lyn:error', { detail: { error: new TypeError('boom'), component: 'Board\\\\\\\\Ui\\\\\\\\Board\\\\\\\\TaskCard', where: 'click handler' } }))")`);
check('an error the runtime reports is counted, unseen', await until(`P().querySelector('#errors-count').textContent === '1' && P().querySelector('#errors-count').classList.contains('unseen')`), await js(`P().querySelector('#errors-count').outerHTML`));
await js(`P().querySelector('[data-view=errors]').click()`);
const error = await js(`P().querySelector('#errors-list .entry .line').textContent`);
check('with its component, where and message', error.includes('<TaskCard> click handler failed: boom'), error);
check('seeing it clears the mark', await js(`!P().querySelector('#errors-count').classList.contains('unseen')`));

// --- a reload: the same component stays selected, by its place
await js(`P().querySelector('[data-view=components]').click()`);
await js(`document.getElementById('app').contentWindow.location.reload()`);
check('after a reload the selection is the component in the same place', await until(`P().querySelector('#tree .node.selected')?.children[1].textContent === ${JSON.stringify(second)} && val('$open') === 'false'`), await js(`[P().querySelector('#tree .node.selected')?.textContent, tree()]`));

// --- a page without Lyn
await js(`document.getElementById('app').src = '${PREFIX}manifest.json'`);
check('a page without Lyn says so', await until(`P().querySelector('#tree .empty strong')?.textContent === "Lyn isn't running on this page"`), await js(`P().querySelector('#tree').textContent`));

check('nothing threw in the harness, the page or the panel', pageErrors.length === 0, pageErrors);

if (option('screenshot')) {
  await js(`document.getElementById('app').src = '/'`);
  await until(`tree().length > 3`);
  await js(`node('<Board>').click()`);
  await until(`val('$tasks')`);
  await js(`row('$tasks').querySelector('.tw').click()`);
  await until(`row('0')`);
  await js(`row('0').querySelector('.tw').click()`);
  await js(`tree().length && node('<Checklist>').dispatchEvent(new MouseEvent('mouseover', { bubbles: true }))`);
  await sleep(300);
  const shot = await send('Page.captureScreenshot', { format: 'png' });
  writeFileSync(option('screenshot'), Buffer.from(shot.result.data, 'base64'));
}

ws.close();
console.log(failed === 0 ? `OK: ${passed} checks` : `${failed} of ${passed + failed} checks failed`);
process.exit(failed === 0 ? 0 : 1);
