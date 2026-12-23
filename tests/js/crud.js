// (This file is Lyn-Rust's own, as live.js is.) The page that `lynrs make:crud` wrote for a table with two rows whose numbers a
// browser can't tell apart, of the app that listens at the address, in jsdom: change one and delete it.
// The other one stays as it is.
//
//   node crud.js http://127.0.0.1:<port>/to_do
'use strict';
const assert = require('node:assert/strict');
const { JSDOM } = require('jsdom');
const [address] = process.argv.slice(2);

(async () => {
  const sent = [];
  const { window } = await JSDOM.fromURL(address, {
    runScripts: 'dangerously',
    resources: 'usable',
    pretendToBeVisual: true,
    beforeParse(w) {
      const ask = (url, options = {}) => {
        if (options.method === 'POST') sent.push(String(options.body));
        return fetch(new URL(url, address), options);
      };
      Object.assign(w, { fetch: ask, AbortController, scrollTo() {}, matchMedia: () => ({ matches: false, addEventListener() {} }) });
    },
  });
  const all = (s) => [...window.document.querySelectorAll(s)];
  const rows = () => all('tbody tr').map((tr) => [...tr.children].slice(0, 2).map((td) => td.textContent).join(' '));
  const button = (row, name) => [...all('tbody tr')[row].querySelectorAll('button')].find((b) => b.textContent === name);
  const until = async (what, done) => {
    for (const end = Date.now() + 20000; !done(); await new Promise((r) => setTimeout(r, 20))) {
      assert.ok(Date.now() < end, `${what}: ${sent.join(' ')}\n${window.document.body.innerHTML}`);
    }
  };
  // The handlers are there when the page has loaded, not when the runtime's script has run: a click in between does nothing
  await until('the page has started', () => window.__lyn && window.document.readyState === 'complete');
  assert.deepEqual(rows(), ['b -9007199254740993', 'a 9007199254740993']);

  button(0, 'Edit').click();
  const [name, n] = all('form input, form textarea');
  await until('the form has the row', () => name.value === 'b' && n.value === '-9007199254740993');
  name.value = 'B';
  name.dispatchEvent(new window.Event('input', { bubbles: true }));
  all('form button')[0].click();
  await until('the one is changed, and nothing else', () => rows().join() === 'B -9007199254740993,a 9007199254740993');

  button(0, 'Delete').click();
  await until('the one is deleted', () => rows().join() === 'a 9007199254740993');
  assert.equal(all('.error')[0].textContent, '');
  assert.ok(sent.length === 2 && sent.every((s) => s.includes('"9007199254740993"')), sent.join(' '));
})().then(() => { console.log('ok'); process.exit(0); }, (e) => { console.log((e && e.stack) || String(e)); process.exit(1); });
