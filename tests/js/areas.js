// (This file is Lyn-Rust's own; the others here are lyn-php's.) The page /typed/area of tests/native_app: a textarea and a
// select with a value, outside a block and in one, as the server wrote them and after the page's scripts have run.
//
//   node areas.js <page.html> fake|jsdom
'use strict';
const assert = require('node:assert/strict');
const vm = require('node:vm');
const [file, dom] = process.argv.slice(2);
const html = require('node:fs').readFileSync(file, 'utf8');
const NOTE = '\n Two <lines>\nof "text" & é🫖';

/** The page, with what `before` does to it before its scripts run. */
async function open(before) {
  const scripts = [];
  const page = html.replace(/<script(?![^>]*\bsrc=)([^>]*)>([\s\S]*?)<\/script>/g, (all, attrs, code) => {
    if (/type="(?!text\/javascript|module)/.test(attrs)) return all; // data
    scripts.push(code);
    return '';
  });
  let win = global, run = (code) => vm.runInThisContext(code);
  const errors = [];
  if (dom === 'jsdom') {
    const { JSDOM } = require('jsdom');
    win = new JSDOM(page, { url: 'http://localhost/', runScripts: 'outside-only' }).window;
    win.console.error = (...all) => errors.push(all.map(String).join(' '));
    run = (code) => win.eval(code);
  } else {
    require('./fake-dom.js').install(page.slice(page.indexOf('>', page.indexOf('<body')) + 1, page.lastIndexOf('</body>')));
    console.error = (...all) => errors.push(all.map(String).join(' '));
  }
  const $ = (id) => win.document.querySelector(`[id="${id}"]`);
  before($);
  for (const code of scripts) run(code);
  if (win.document.readyState === 'loading') await new Promise((done) => win.document.addEventListener('DOMContentLoaded', done));
  const S = win.document.querySelector('[data-pe-comp="TypedArea"]').__peState;
  const fire = (el, type) => el.dispatchEvent(dom === 'jsdom' ? new win.Event(type, { bubbles: true }) : { type });
  const settle = () => new Promise((done) => setTimeout(done, 5));
  await settle();
  assert.deepEqual(errors, []);
  return { $, S, fire, settle };
}

(async () => {
  // Nobody typed: what the server wrote is there before the scripts, after them, and after the next render
  let served;
  let p = await open(($) => {
    assert.deepEqual([$('plain').value, $('area').value, $('yes').value], [NOTE, NOTE, '1'], 'without a script');
    served = ['bold', 'last'].map($);
    $('last').value = 'typed';
  });
  const shows = () => ['plain', 'area', 'yes', 'size', 'mixed'].map((id) => p.$(id).value);
  // Texts and values next to each other are one text in the server's markup: what stands after them is still the server's
  const line = () => [p.$('line').textContent, p.$('last').value, p.$('bold') === served[0] && p.$('last') === served[1]];
  assert.deepEqual(shows(), [NOTE, NOTE, '1', 'm', 'm']);
  assert.deepEqual(line(), ['b 0 of m!', 'typed', true]);
  p.S.n = 1;
  await p.settle();
  assert.deepEqual(shows(), [NOTE, NOTE, '1', 'm', 'm']);
  assert.deepEqual(line(), ['b 1 of m!', 'm', true], 'each text changes on its own');
  Object.assign(p.S, { note: '\nnew </textarea>', size: 'l', yes: false, empty: '+', none: '-' });
  await p.settle();
  assert.deepEqual(shows(), ['\nnew </textarea>', '\nnew </textarea>', '', 'l', 'l']);
  assert.deepEqual(line().slice(0, 2), ['+-b 1 of l!-', 'l'], 'a text where there was none');
  if (dom !== 'jsdom') return; // (the small DOM is one page for each process)

  // Somebody typed before the scripts ran: that stays, and the state hears of it with the next key
  p = await open(($) => { $('area').value = 'typed'; $('mixed').value = 'typed'; $('size').value = 's'; });
  assert.deepEqual([p.$('area').value, p.$('mixed').value, p.S.note, p.$('size').value], ['typed', 'typed', NOTE, 'm'], 'a select shows the state');
  p.fire(p.$('area'), 'input');
  await p.settle();
  assert.deepEqual([p.S.note, p.$('plain').value], ['typed', 'typed']);
})().then(() => { console.log('ok'); process.exit(0); }, (e) => { console.log((e && e.stack) || String(e)); process.exit(1); });
