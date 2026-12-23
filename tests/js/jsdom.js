// The same as dom.js, `open(html, { fetch, hash, globals })`, in jsdom: a browser's own rules for reading HTML and
// writing it again, which is what can hide something in a mail. Only for the cases of activity.js; package.json has jsdom.
//
//   LYN_TEST_DOM=./jsdom.js node tests/js/pages.js <folder of the pages> <answers.json> activity
'use strict';
const { JSDOM, VirtualConsole } = require('jsdom');

const visible = el => { for (let n = el; n && n.nodeType === 1; n = n.parentNode) if (n.hidden || n.style.display === 'none') return false; return true; };

function open(html, { fetch, hash = '', globals = {} } = {}) {
  const errors = [], calls = [];
  let busy = 0;
  const say = new VirtualConsole();
  say.on('jsdomError', e => errors.push(e.detail || e));
  const { window } = new JSDOM(html, {
    url: 'http://localhost:8080/_lyn/studio' + hash,
    runScripts: 'dangerously', // the page's own scripts and handlers
    pretendToBeVisual: false,
    virtualConsole: say,
    beforeParse(window) {
      Object.assign(window, {
        matchMedia: () => ({ matches: false }),
        fetch: async (url, options = {}) => {
          busy++;
          try {
            const call = { url: String(url), method: options.method || 'GET', headers: options.headers || {}, body: options.body };
            calls.push(call);
            await null;
            const { status = 200, body = {} } = await fetch(call.url, call) || {};
            const text = typeof body === 'string' ? body : JSON.stringify(body);
            return { status, ok: status >= 200 && status < 300, text: async () => text, json: async () => JSON.parse(text) };
          } finally {
            busy--;
          }
        },
      }, globals);
      Object.defineProperty(window, 'isSecureContext', { value: true });
      Object.defineProperty(window.navigator, 'clipboard', { value: { writeText: async t => { window.copied = t; } } });
    },
  });
  const document = window.document;
  const failed = e => errors.push(e);
  process.setMaxListeners(0);
  process.on('unhandledRejection', failed);

  const find = target => typeof target === 'string' ? document.querySelector(target) : target;
  const need = target => { const el = find(target); if (!el) throw new Error('Not on the page: ' + target); return el; };
  const fire = (el, type) => el.dispatchEvent(new window.Event(type, { bubbles: true }));
  const page = {
    window, document, calls, errors, run: code => window.eval(code),
    find, all: s => [...document.querySelectorAll(s)], visible: s => { const el = find(s); return !!el && visible(el); },
    text: s => need(s).textContent.replace(/\s+/g, ' ').trim(),
    async idle() {
      for (let quiet = 0; quiet < 3; quiet = busy ? 0 : quiet + 1) await new Promise(done => setImmediate(done));
      if (errors.length) throw errors[0];
    },
    async click(target) {
      const el = need(target);
      if (!visible(el)) throw new Error('It can\'t be seen: ' + target);
      el.focus();
      el.click();
      await page.idle();
    },
    button: (label, within = 'body') => { const b = [...need(within).querySelectorAll('button, a')].find(x => visible(x) && x.textContent.replace(/\s+/g, ' ').trim() === label); if (!b) throw new Error('No button says: ' + label); return b; },
    async type(target, value) { const el = need(target); el.value = value; fire(el, 'input'); fire(el, 'change'); await page.idle(); },
    get focus() { return document.activeElement; },
    close: () => { process.off('unhandledRejection', failed); window.close(); },
  };
  return page;
}

module.exports = { open };
