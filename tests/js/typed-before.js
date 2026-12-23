// Runs one case of tests/TypedBeforeTest.php: a served page in which a visitor typed or chose something before the
// page's scripts ran, in blocks that keep the server's inputs (keep-…) and in ones that build them again (copy-…).
//
//   node tests/js/typed-before.js <page.html> <case> fake|jsdom
'use strict';
const assert = require('node:assert');
const vm = require('node:vm');
const [file, name, dom] = process.argv.slice(2);
const html = require('node:fs').readFileSync(file, 'utf8');

const SAVED = {
  text: 'saved', search: 'saved', email: 'saved@example.com', number: '5', range: '5', date: '2026-01-02',
  null: '', false: '', zero: '0', hidden: 'saved',
};
const TYPED = {
  text: 'typed', search: 'typed', email: 'typed@example.com', number: '7', range: '7', date: '2026-03-04',
  null: 'typed', false: 'typed', zero: '12', free: '80',
};
const BOTH = ['keep', 'copy'];

/** Opens the page; before($) is the visitor, who comes before the scripts; edit changes the state it carries. */
async function open(before = () => {}, edit = (page) => page) {
  const scripts = [];
  const page = edit(html).replace(/<script(?![^>]*\bsrc=)([^>]*)>([\s\S]*?)<\/script>/g, (all, attrs, code) => {
    if (/type="(?!text\/javascript|module)/.test(attrs)) return all; // data
    scripts.push(code);
    return '';
  });
  let run = (code) => vm.runInThisContext(code);
  let win = global;
  const errors = [];
  if (dom === 'jsdom') {
    const { JSDOM, VirtualConsole } = require('jsdom');
    const say = new VirtualConsole();
    for (const type of ['jsdomError', 'error', 'warn']) say.on(type, (...all) => errors.push(all.map(String).join(' ')));
    win = new JSDOM(page, { url: 'http://localhost/', runScripts: 'outside-only', virtualConsole: say }).window;
    Object.assign(win, { matchMedia: () => ({ matches: false, addEventListener() {} }), scrollTo() {} });
    run = (code) => win.eval(code);
  } else {
    const { install } = require('../../src/Testing/js/fake-dom.js');
    const body = page.slice(page.indexOf('>', page.indexOf('<body')) + 1, page.lastIndexOf('</body>'));
    install(body);
    global.addEventListener('lyn:error', (ev) => errors.push(String(ev.detail.error || ev.detail)));
    console.error = (...all) => errors.push(all.map(String).join(' '));
  }
  const $ = (id) => {
    const el = win.document.querySelector('[id="' + id + '"]');
    assert.ok(el, 'on the page: ' + id);
    return el;
  };
  before($);
  const served = $('keep-text');
  for (const code of scripts) run(code);
  if (win.document.readyState === 'loading') await new Promise((done) => win.document.addEventListener('DOMContentLoaded', done));
  assert.strictEqual($('keep-text'), served, 'the block keeps the server\'s inputs');
  const S = win.document.querySelector('[data-pe-id]').__peState;
  assert.ok(S, 'the page has started');
  return { $, S, errors, win, settle: () => new Promise((done) => setTimeout(done, 5)) };
}

const values = ($, block, of) => Object.fromEntries(Object.keys(of).map((id) => [id, $(block + '-' + id).value]));
const checks = ($, ids) => ids.filter((id) => $(id).checked);
const fire = (p, el, type) => el.dispatchEvent(dom === 'jsdom' ? new p.win.Event(type, { bubbles: true }) : { type });

function type($) {
  for (const block of BOTH) for (const [id, value] of Object.entries(TYPED)) $(block + '-' + id).value = value;
}

function choose($) {
  for (const block of BOTH) {
    $(block + '-on').checked = false;
    $(block + '-off').checked = true;
    $(block + '-c').checked = true;
  }
  $('row-2').checked = true;
  $('both-keep').checked = true;
}

const cases = {
  // The rules the small DOM shares with a browser
  async inputs() {
    const p = await open();
    const { document } = p.win;
    const input = (attributes, parent) => {
      const el = document.createElement('input');
      for (const [key, value] of Object.entries(attributes)) el.setAttribute(key, value);
      if (parent) parent.appendChild(el);
      return el;
    };
    const text = input({ value: 'a' });
    text.setAttribute('value', 'b');
    assert.deepStrictEqual([text.type, text.name, text.value, text.cloneNode(false).value], ['text', '', 'b', 'b']);
    const twin = text.cloneNode(false);
    twin.setAttribute('value', 'z');
    assert.strictEqual(twin.value, 'z');
    text.value = 'x\r\ny';
    text.setAttribute('value', 'c');
    assert.deepStrictEqual([text.value, text.defaultValue, text.cloneNode(false).value], ['xy', 'c', 'xy'], 'once set, the attribute is only the default');
    text.defaultValue = 'd';
    assert.strictEqual(text.getAttribute('value'), 'd');
    const box = input({ type: 'CheckBox', checked: '' });
    assert.deepStrictEqual([box.type, box.value, box.checked], ['checkbox', 'on', true]);
    const copy = box.cloneNode(false);
    copy.removeAttribute('checked');
    assert.strictEqual(copy.checked, false, 'a copy of an untouched one is untouched');
    box.checked = false;
    assert.deepStrictEqual([box.checked, box.defaultChecked, box.cloneNode(false).checked], [false, true, false]);
    box.defaultChecked = false;
    assert.strictEqual(box.hasAttribute('checked'), false);
    box.defaultChecked = true;
    assert.deepStrictEqual([box.hasAttribute('checked'), box.checked], [true, false]);
    box.value = 'v';
    assert.strictEqual(box.getAttribute('value'), 'v');
    const hidden = input({ type: 'hidden', value: 'a' });
    hidden.value = 'b';
    assert.strictEqual(hidden.defaultValue, 'b');
    const page = document.createElement('div');
    const [one, two] = [0, 1].map(() => page.appendChild(document.createElement('form')));
    const [a, b, c, other] = [[one, 'r'], [one, 'r'], [two, 'r'], [one, 's']].map(([form, group]) => input({ type: 'radio', name: group }, form));
    for (const el of [c, other, a, b]) el.checked = true;
    assert.deepStrictEqual([a, b, c, other].map((el) => el.checked), [false, true, true, true], 'one of a name in each form');
    return p;
  },

  async untouched() {
    const p = await open();
    for (const n of [0, 1]) { // the first render, and another
      p.S.n = n;
      await p.settle();
      for (const block of BOTH) {
        assert.deepStrictEqual(values(p.$, block, SAVED), SAVED, block);
        assert.strictEqual(p.$(block + '-true').value, '1', 'the server writes value={true} without a text: the state counts');
        assert.deepStrictEqual(checks(p.$, ['on', 'off', 'a', 'b', 'c'].map((id) => block + '-' + id)), [block + '-on', block + '-a']);
        assert.strictEqual(p.$(block + '-on').value, 'saved');
        assert.deepStrictEqual(['off', 'alone'].map((id) => p.$(block + '-' + id).value), ['', ''], 'one without a value attribute has the state\'s too');
      }
      assert.deepStrictEqual(checks(p.$, ['row-1', 'row-2', 'row-3']), ['row-1']);
    }
    Object.assign(p.S, { text: 'new', none: 'x', pick: 'b', yes: false, zero: 2 });
    await p.settle();
    for (const block of BOTH) {
      assert.deepStrictEqual(['text', 'null', 'false', 'hidden', 'on'].map((id) => p.$(block + '-' + id).value), ['new', 'x', '', 'new', 'new']);
      assert.deepStrictEqual(checks(p.$, ['on', 'off', 'a', 'b', 'c'].map((id) => block + '-' + id)), [block + '-b']);
      assert.strictEqual(p.$(block + '-true').value, '');
    }
    assert.deepStrictEqual(checks(p.$, ['row-1', 'row-2', 'row-3']), ['row-3']);
    assert.strictEqual(p.$('keep-text').defaultValue, 'new', 'what a form\'s reset brings back');
    return p;
  },

  // Also what a browser fills in after a reload: it sets the values the same way, without an event
  async typed() {
    const p = await open(($) => {
      type($);
      for (const block of BOTH) $(block + '-true').value = 'typed';
    });
    for (const block of BOTH) {
      assert.deepStrictEqual(values(p.$, block, TYPED), TYPED, block + ': kept');
      assert.strictEqual(p.$(block + '-true').value, '1', 'the server\'s markup has another value: the state counts');
      assert.strictEqual(p.$(block + '-hidden').value, 'saved');
    }
    p.S.n = 1; // nothing told the state
    await p.settle();
    assert.deepStrictEqual(values(p.$, 'keep', SAVED), SAVED, 'the next render shows the state');
    assert.deepStrictEqual(values(p.$, 'copy', SAVED), SAVED);
    return p;
  },

  async reported() {
    for (const block of BOTH) {
      const p = await open(type);
      fire(p, p.$(block + '-text'), 'input'); // (typing on: the browser's event says what the input shows)
      assert.strictEqual(p.S.text, 'typed', 'the first handler sees what was typed before');
      fire(p, p.$(block + '-number'), 'input');
      assert.strictEqual(p.S.num, 7);
      await p.settle();
      for (const other of BOTH) {
        assert.deepStrictEqual(['text', 'search', 'number', 'range', 'hidden'].map((id) => p.$(other + '-' + id).value), ['typed', 'typed', '7', '7', 'typed']);
      }
      assert.deepStrictEqual(p.errors, []);
      if (dom !== 'jsdom') return p; // (the small DOM is one page for each process)
    }
    return open();
  },

  async chosen() {
    const p = await open(choose);
    const all = (block) => ['on', 'off', 'a', 'b', 'c'].map((id) => block + '-' + id);
    for (const block of BOTH) assert.deepStrictEqual(checks(p.$, all(block)), [block + '-off', block + '-c'], 'kept');
    assert.deepStrictEqual(checks(p.$, ['row-1', 'row-2', 'row-3']), ['row-2'], 'a group over the rows of a list');
    assert.deepStrictEqual(checks(p.$, ['both-keep', 'both-copy']), ['both-keep'], 'a group over two blocks');
    fire(p, p.$('copy-on'), 'change');
    assert.strictEqual(p.S.yes, false, 'the first handler sees what was chosen before');
    await p.settle();
    for (const block of BOTH) assert.deepStrictEqual(checks(p.$, all(block)), [block + '-a'], 'the next render shows the state');
    return p;
  },

  // A page whose markup isn't of its state (one cached before a change): the state counts, whatever was typed
  async anotherState() {
    const p = await open(($) => { type($); choose($); $('copy-file').value = 'typed'; }, (page) => {
      const changes = [['id="copy-file" type="file"', 'id="copy-file" type="text"'], ['"text":"saved"', '"text":"newer"'], ['"num":5', '"num":6'], ['"none":null', '"none":"some"'], ['"zero":0', '"zero":2'], ['"yes":true', '"yes":false'], ['"no":false', '"no":true']];
      return changes.reduce((all, [from, to]) => {
        assert.strictEqual(all.split(from).length, 2, 'once in the page: ' + from);
        return all.replace(from, to);
      }, page);
    });
    for (const block of BOTH) {
      assert.deepStrictEqual(
        ['text', 'search', 'number', 'range', 'null', 'false', 'zero', 'true', 'hidden', 'on'].map((id) => p.$(block + '-' + id).value),
        ['newer', 'newer', '6', '6', 'some', '1', '2', '', 'newer', 'newer'], block,
      );
      assert.strictEqual(p.$(block + '-email').value, 'typed@example.com', 'the ones of the same value keep theirs');
      assert.strictEqual(p.$(block + '-file').value, '', 'nothing typed goes into an input of another type');
      assert.deepStrictEqual(checks(p.$, ['on', 'off', 'left', 'alone'].map((id) => block + '-' + id)), [block + '-off']);
    }
    assert.deepStrictEqual(checks(p.$, ['row-1', 'row-2', 'row-3']), ['row-3']);
    return p;
  },

  async anotherChoice() {
    const p = await open(($) => { for (const block of BOTH) $(block + '-c').checked = true; }, (page) => page.replace('"pick":"a"', '"pick":"b"'));
    assert.strictEqual(p.S.pick, 'b');
    for (const block of BOTH) assert.deepStrictEqual(checks(p.$, ['a', 'b', 'c'].map((id) => block + '-' + id)), [block + '-b'], 'one is checked: the state\'s');
    return p;
  },

  // No script can choose a file: the input the block keeps has it still, the one built again starts empty
  async chosenFile() {
    const p = await open(($) => {
      for (const block of BOTH) Object.defineProperty($(block + '-file'), 'value', { get: () => 'C:\\fakepath\\a.txt', set() { throw new Error('InvalidStateError'); } });
    });
    assert.deepStrictEqual(BOTH.map((block) => p.$(block + '-file').value), ['C:\\fakepath\\a.txt', '']);
    return p;
  },
};

cases[name]().then((p) => {
  assert.deepStrictEqual(p.errors, []);
  console.log(name + ': ok');
  process.exit(0);
}).catch((e) => {
  console.log(e && e.stack || String(e));
  process.exit(1);
});
