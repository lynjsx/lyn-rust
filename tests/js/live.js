// (This file is Lyn-Rust's own; the others here are lyn-php's.) A page that was fetched before the click, as nav.js does when
// the mouse is over a link: what happened since then is news to it, though the page that was open has heard of it. With the app
// of tests/activity_app that listens at the address, in jsdom.
//
//   node live.js http://127.0.0.1:<port>
'use strict';
const assert = require('node:assert/strict');
const { JSDOM } = require('jsdom');
const [base] = process.argv.slice(2);

(async () => {
  const asked = [];
  const { window } = await JSDOM.fromURL(base + '/', {
    runScripts: 'dangerously',
    resources: 'usable',
    pretendToBeVisual: true,
    beforeParse(w) {
      const get = async (url, options) => {
        const answer = await fetch(new URL(url, base), options);
        asked.push(String(url).replace(base, ''));
        return answer;
      };
      Object.assign(w, { fetch: get, AbortController, scrollTo() {}, matchMedia: () => ({ matches: false, addEventListener() {} }) });
    },
  });
  const $ = (id) => window.document.getElementById(id);
  const until = async (what, done, meanwhile = () => {}) => {
    for (const end = Date.now() + 20000; !done(); ) {
      assert.ok(Date.now() < end, `${what}: ${asked.join(' ')}\n${window.document.body.innerHTML}`);
      await meanwhile();
      await new Promise((r) => setTimeout(r, 20));
    }
  };
  const poll = () => window.__lyn.live.refresh();
  await until('the page has started', () => window.__lyn && window.__lyn.live && window.__lyn.navigate && window.document.readyState === 'complete');
  assert.deepEqual([$('n').textContent, $('all').textContent], ['1', '1']);

  $('to-slow').dispatchEvent(new window.MouseEvent('mouseover', { bubbles: true }));
  await until('the other page is fetched', () => asked.includes('/slow'));
  await window.__lyn.callServer('order', []);
  await until('the open page hears of the order', () => $('n').textContent === '2' && $('all').textContent === '2', poll);
  $('to-slow').click();
  await until('the click shows the other page', () => $('slow'));
  assert.deepEqual([$('slow').textContent, asked.filter((a) => a === '/slow').length], ['1', 1], 'as it was fetched');
  await until('it hears of the order too', () => $('slow').textContent === '2', poll);
  assert.equal($('all').textContent, '2');
})().then(() => { console.log('ok'); process.exit(0); }, (e) => { console.log((e && e.stack) || String(e)); process.exit(1); });
