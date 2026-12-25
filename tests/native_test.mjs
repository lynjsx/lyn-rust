// node tests/native_test.mjs http://127.0.0.1:<port>   The pages of tests/native_app, clicked through (see tests/native.rs)
import { cases, leaks, same, SECRET } from './native_cases.mjs';
import { Page } from './native_dom.mjs';

const base = process.argv[2];
let bad = 0;
let n = 0;
const check = (ok, ...what) => { n++; if (!ok) { bad++; console.log('FAIL', ...what); } };

async function load(path, cookie) {
  const headers = cookie ? { cookie } : {};
  const html = await (await fetch(base + path, { headers })).text();
  const rpc = async (fn, args) => {
    const res = await fetch(base + '/_lyn/rpc', { method: 'POST', headers: { ...headers, 'content-type': 'application/json', 'x-lyn-rpc': '1' }, body: JSON.stringify({ fn, args }) });
    const data = await res.json();
    if (!data.ok) throw Object.assign(new Error(data.error), { status: res.status, data: data.data });
    return data.result;
  };
  const page = new Page(html, rpc, (url, opts) => fetch(new URL(url, base), opts));
  page.start();
  return page;
}

for (const c of cases) {
  const page = await load(c.path);
  for (const [act, ...want] of c.steps) {
    try {
      if (act !== null) await page.act(act);
      let got;
      for (let i = 0; i < 100; i++) { // (what call() asks for arrives later)
        got = c.read.map((id) => page.text(id));
        if (want.every((w, j) => (w instanceof RegExp ? w.test(got[j]) : got[j] === w))) break;
        await new Promise((r) => setTimeout(r, 10));
      }
      check(want.every((w, i) => (w instanceof RegExp ? w.test(got[i]) : got[i] === w)), c.path, 'after', act, '\n  got ', got, '\n  want', want);
    } catch (e) {
      check(false, c.path, 'after', act, e);
    }
  }
}

for (const [name, count] of Object.entries(same)) {
  let page;
  for (let i = 0; i < count; i++) {
    const next = await load(`/same/${name}/${i}`);
    page ??= next;
    for (const [, id, sent] of next.html.matchAll(/<p id="(\w+)">(.*?)<\/p>/g)) {
      const want = sent.replace(/<!--.*?-->/g, '');
      try {
        const got = page.text(id);
        check(got === want, `/same/${name}/${i}, ${id}\n  browser ${got}\n  server  ${want}`);
      } catch (e) {
        check(false, `/same/${name}/${i}, ${id}`, e);
      }
    }
    if (i + 1 < count) await page.act('next');
  }
}

for (const form of leaks) {
  for (const who of ['guest', 'admin']) {
    const cookie = form === 'permission' && who === 'admin' ? 'who=ann' : '';
    const page = await load(`/leak/${form}/${who}`, cookie);
    check(page.html.includes(SECRET) === (who === 'admin'), 'the page of', who, 'on', form, page.html.includes(SECRET) ? 'has the secret' : 'has no secret');
    try {
      if (page.find('inc')) await page.act('inc');
      const shown = String(page.text('sec'));
      check(shown.includes(SECRET) === (who === 'admin'), form, who, 'shows', shown);
    } catch (e) {
      check(false, form, who, e);
    }
  }
}

console.log(bad ? `${bad} of ${n} failed` : `all ${n} ok`);
process.exit(bad ? 1 : 0);
