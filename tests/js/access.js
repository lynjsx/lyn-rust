// The shared pages with the keyboard and a screen reader, for ports with other features and languages, and when an
// answer comes after the visitor went on. pages.js runs these cases in the small DOM of dom.js.
'use strict';
const assert = require('node:assert/strict');

// An answer that comes when the test says so
function held() {
  let give;
  const wait = new Promise(done => { give = done; });
  return { wait, give };
}

const soon = () => new Promise(done => setTimeout(done, 20));

module.exports = { cases: ({ one, start, studio, admin, go, sent, STUDIO_VIEWS, adminViews, LOGIN, FORBIDDEN }) => {
  const main = page => page.text('#studio-main');
  const said = page => page.text('#said').trim();
  const h1 = page => page.find('h1');
  const name = (page, el) => {
    if (el.getAttribute('aria-label')) return el.getAttribute('aria-label').trim();
    if (['input', 'select', 'textarea'].includes(el.localName)) {
      const label = page.all('label').find(l => l.getAttribute('for') && l.getAttribute('for') === el.id) || el.closest('label');
      return label ? label.textContent.trim() : '';
    }
    return el.localName === 'button' ? el.textContent.replace(/[^\p{L}\p{N}+−]/gu, '') : el.textContent.trim();
  };
  const named = (page, where) => {
    for (const el of page.all('input, select, textarea, button, a, th')) assert.ok(name(page, el), `${where}: this has no name: ${el.outerHTML.slice(0, 200)}`);
    for (const el of page.all('[aria-describedby]')) for (const id of el.getAttribute('aria-describedby').split(' ')) assert.ok(page.document.getElementById(id), `${where}: nothing is called ${id}`);
    for (const el of page.all('a')) assert.ok(!/^javascript:/i.test(el.getAttribute('href') || ''), `${where}: this link is a button: ${el.outerHTML.slice(0, 200)}`);
    for (const el of page.all('[onclick]')) assert.ok(['button', 'a'].includes(el.localName) || page.all('button').some(b => b.getAttribute('onclick') === el.getAttribute('onclick') && b.dataset.idx === el.dataset.idx), `${where}: a click that no key can do: ${el.outerHTML.slice(0, 200)}`);
    for (const el of page.all('.nav.active')) assert.equal(el.getAttribute('aria-current'), 'page', where);
    for (const el of page.all('.nav')) if (!el.classList.contains('active')) assert.ok(!el.hasAttribute('aria-current'), where);
  };
  // A component library with one more component, at a commit of its own
  const library = (repo, commit, item) => ({ repo, branch: 'main', commit, categories: [], tags: [], items: [item] });

  return {
    async everythingHasAName() {
      const data = one();
      data.studio.graph.problems = [{ file: 'a', line: 1, message: 'x' }];
      const page = await studio(data);
      for (const [tab, sub] of STUDIO_VIEWS) {
        await go(page, tab, sub);
        named(page, `${tab}/${sub}`);
        assert.equal(page.all('h1').length, 1, `${tab}/${sub} has one heading`);
        assert.equal(page.all('.top-nav').filter(b => b.getAttribute('aria-current') === 'page').map(b => b.dataset.tab).join(), tab);
      }
      const console_ = await admin();
      for (const [tab, sub] of [...adminViews(console_.data = one()), ['overview', 'type:table'], ['cards', 'item:endpoint:GET:/api/cards']]) {
        await go(console_, tab, sub);
        named(console_, `admin ${tab}/${sub}`);
        assert.equal(console_.all('h1').length, 1, `admin ${tab}/${sub} has one heading`);
        assert.equal(console_.all('.top-nav').filter(b => b.getAttribute('aria-current') === 'page').map(b => b.dataset.tab).join(), tab);
      }
      const login = await start(LOGIN({ studioUrl: '/_lyn/studio', devAccounts: [{ id: 1, name: 'Ada', email: 'a@example.com', role: 'admin' }] }), '', {});
      named(login, 'sign-in');
      named(await start(FORBIDDEN, '', {}), 'refused');
    },

    // The first thing that Tab reaches goes past the menus
    async theContentIsOneStepAway() {
      for (const [page, id] of [[await studio(), 'studio-main'], [await admin(), 'admin-main']]) {
        page.key('Tab');
        assert.equal(page.focus.textContent, 'Skip to the content');
        assert.equal(page.focus.getAttribute('href'), '#' + id);
        assert.equal(page.find('#' + id).getAttribute('tabindex'), '-1', 'it takes the focus');
      }
      const page = await admin(one(), null, { hash: '#rbac/groups' });
      await page.click('.skip');
      assert.ok(page.focus === page.find('#admin-main') && page.window.location.hash.startsWith('#rbac'), 'the address still names the tab');
    },

    async addressesWithoutControlCharacters() {
      const bad = ['\t', '\n', '\r', '\u0000', '\u001f', '\u007f'].flatMap(c => ['/' + c + '/other.example', '/shop' + c, 'https://other.example/' + c, '/' + c + '\\other.example']);
      const data = one();
      data.studio.routes.pages = [...bad, '/shop'].map(path => ({ ...data.studio.routes.pages[0], path }));
      const page = await studio(data);
      await go(page, 'routes', 'pages');
      assert.deepEqual(page.all('#studio-main a').map(a => a.getAttribute('href')), ['/shop']);
      for (const url of bad) {
        const list = data.studio['ui/remote?repo=lynjsx/php-components&branch=main'];
        Object.assign(list.items[0], { website: url, imageUrl: url });
        await go(page, 'ui', 'remote');
        await page.click(page.button('Refresh', '#studio-main'));
        assert.ok(!page.all('#rem-list a').length && !page.find('#rem-list img'), 'Studio: ' + JSON.stringify(url));
        page.window.md = `[x](${url})`;
        assert.ok(!page.run('renderMarkdown(md)').includes('<a '), 'a guide: ' + JSON.stringify(url));
        const other = one();
        other.admin.schema.studioUrl = url;
        assert.equal((await admin(other)).find('#tb-studio').hidden, true, 'admin: ' + JSON.stringify(url));
        const ok = () => ({ body: { ok: true } });
        const login = await start(LOGIN({ studioUrl: url, devAccounts: [] }).replace('const BASE = "/_lyn/admin"', () => 'const BASE = ' + JSON.stringify(url)), '', {}, ok);
        assert.ok(!login.all('a').some(a => a.textContent.trim() === 'Studio'), 'sign-in: ' + JSON.stringify(url));
        await login.click('#login-submit');
        assert.equal(login.window.location.href, '/', 'after the sign-in: ' + JSON.stringify(url));
        const refused = await start(FORBIDDEN.replace('const BASE = "/_lyn/admin"', () => 'const BASE = ' + JSON.stringify(url)), '', {}, ok);
        await refused.click('#switch-account');
        assert.equal(refused.window.location.href, '/', 'refused: ' + JSON.stringify(url));
      }
      const other = one();
      other.admin.schema.items[0].path = '/\t/other.example';
      const console_ = await admin(other);
      await go(console_, 'cards');
      assert.ok(!console_.calls.some(c => c.url.includes('other.example')) && console_.text('#admin-main').includes('This is no address'));
    },

    async whatChangedIsSaid() {
      const page = await studio(one(), (a, call) => call.method !== 'POST' ? null
        : a === 'cache/flush' ? { body: { ok: true } } : a === 'db/query' ? { body: { ok: true, columns: ['a'], rows: [{ a: 1 }], durationMs: 1 } } : { status: 500, body: { error: 'No <b>' } });
      await go(page, 'db', 'migrations');
      assert.match(said(page), /^Migrations/, 'the new view');
      await go(page, 'overview', 'cache');
      page.run('cacheFlush()');
      await page.idle();
      assert.equal(said(page), 'The cache is empty.');
      const first = page.find('#said').textContent;
      page.run('cacheFlush()');
      await page.idle();
      assert.notEqual(page.find('#said').textContent, first, 'the same words again are a change, or nobody would hear them');
      // An action that ends when the visitor is somewhere else says so there, and doesn't take them back
      const later = held();
      const away = await studio(one(), a => a === 'cache/flush' ? later.wait : null);
      await go(away, 'overview', 'cache');
      away.run('void cacheFlush()');
      away.run("switchTab('routes', 'pages')");
      await soon(); // (idle() would wait for the answer that is held)
      const shown = main(away);
      later.give({ status: 500, body: { error: 'No disk' } });
      await away.idle();
      assert.equal(said(away), 'No disk');
      assert.equal(main(away), shown);
      await go(away, 'routes', 'rpc');
      assert.ok(main(away).startsWith('No disk'), 'and it is above what they open next');
    },

    async portsWithOtherFeatures() {
      // Jobs without a database
      const data = one();
      Object.assign(data.studio, { 'db/tables': { connected: false, tables: [] }, migrations: { connected: false } });
      let page = await studio(data);
      await go(page, 'db', 'queue');
      assert.ok(main(page).includes('fails') && page.text('#sidebar').includes('Queue & Jobs'), main(page).slice(0, 200));
      await go(page, 'db', 'tables');
      assert.ok(!main(page).includes('fails') && page.text('#sidebar').includes('Not connected'));
      data.studio.queue = { connected: false };
      page = await studio(data);
      await go(page, 'db', 'queue');
      assert.ok(!page.text('#sidebar').includes('Queue & Jobs'));
      // A port without tables, or without impersonation, isn't asked about them
      const few = one();
      few.studio.overview.features = few.studio.overview.features.filter(f => !['db.tables', 'auth.impersonation'].includes(f));
      page = await studio(few);
      await go(page, 'db', 'migrations');
      assert.ok(!page.calls.some(c => /api\/(impersonation|db\/tables)/.test(c.url)), page.calls.map(c => c.url).join());
      const all = page => ['header', '#sidebar', '#studio-main'].map(at => page.text(at)).join();
      assert.ok(!all(page).includes('undefined'));
      // Files without a namespace
      const flat = one();
      for (const key of ['ui/catalog', 'ui/remote?repo=lynjsx/php-components&branch=main']) flat.studio[key].componentsNamespace = '';
      page = await studio(flat);
      for (const sub of ['catalog', 'remote', 'install', 'crud', 'export']) {
        await go(page, 'ui', sub);
        assert.ok(!/\(\)|namespace is changed to/.test(main(page)), sub + ': ' + main(page).slice(0, 300));
      }
      assert.ok(!all(page).includes('undefined'));
    },

    async commentsOfOtherLanguages() {
      const page = await studio();
      const shown = (code, lang) => { Object.assign(page.window, { code, lang }); return page.run('highlightCode(code, lang)'); };
      const comment = shown('/* a */', 'go').match(/<span[^>]*>/)[0];
      for (const [lang, code, rest] of [
        ['python', 'x = 1 # note', 'x = '], ['ruby', '# note', ''], ['lua', '-- note', ''], ['erlang', '% note', ''], ['cobol', '*> note', ''],
        ['ocaml', '(* note\n more *)', ''], ['pascal', '{ note }', ''], ['go', '// note', ''], ['constructor', '// note', ''], ['__proto__', '// note', ''],
      ]) assert.ok(shown(code, lang).includes(comment), `${lang}: ${shown(code, lang)}`);
      assert.ok(!shown('a # b', 'go').includes(comment) && !shown('x -- y', 'go').includes(comment), 'only where it is one');
      assert.ok(!shown('"#{name}"', 'ruby').includes(comment), 'in a text it is none');
      assert.ok(shown("don't\n// note", 'go').includes(comment), "one ' on a line isn't the start of a text of many lines");
    },

    async valuesThatLookLikeNothing() {
      const data = one();
      const entry = data.studio.profiler.entries[0];
      entry.queries = [{ sql: 'SELECT :id', bindings: { id: 7 }, rows: 1, durationMs: 1 }, { sql: 'SELECT ?', bindings: [], rows: 1, durationMs: 1 }];
      data.studio.queue.jobs[0].payload = 0;
      data.studio.queue.failed[0].payload = false;
      const page = await studio(data);
      await go(page, 'profiler', 'all');
      await page.click(page.all('#sidebar [data-id]')[0]);
      assert.ok(main(page).includes('Bindings: {"id":7}'), 'values with names');
      assert.equal(main(page).split('Bindings:').length, 2, 'and none where there are none');
      await go(page, 'db', 'queue');
      const cells = page.all('#studio-main td').map(td => td.textContent);
      assert.ok(cells.includes('0') && cells.includes('false'), cells.join('|'));
      // The key of a table
      await go(page, 'db', 'table:users');
      assert.deepEqual(page.all('#studio-main th').map(th => th.textContent).filter(t => t.includes('PK')), ['id PK']);
    },

    // What is opened or installed is of the list on the page, not of what is typed or asked for next
    async theListedLibrary() {
      const data = one();
      const item = data.studio['ui/remote?repo=lynjsx/php-components&branch=main'].items[0];
      const slow = held(), preview = held();
      const page = await studio(data, a => {
        const url = decodeURIComponent(a);
        if (a === 'ui/install-remote' || a.startsWith('ui/remote/install')) return { body: { ok: true, path: 'x' } };
        if (url.startsWith('ui/remote/preview') && url.includes('slow/preview')) return preview.wait;
        if (url.startsWith('ui/remote?repo=slow/one')) return slow.wait;
        if (url.startsWith('ui/remote?repo=quick/two')) return { body: library('quick/two', 'b'.repeat(40), { ...item, name: 'Quick' }) };
        if (url.startsWith('ui/remote?repo=slow/preview')) return { body: library('slow/preview', 'c'.repeat(40), { ...item, name: 'Previewed' }) };
        return null;
      });
      await go(page, 'ui', 'remote');
      page.find('#rem-repo').value = 'slow/one';
      page.run('void loadRemoteCatalog()');
      page.find('#rem-repo').value = 'quick/two';
      page.run('void loadRemoteCatalog()');
      await soon();
      slow.give({ body: library('slow/one', 'a'.repeat(40), { ...item, name: 'Slow' }) });
      await page.idle();
      assert.ok(page.text('#rem-list').includes('Quick') && !page.text('#rem-list').includes('Slow'), page.text('#rem-list'));
      assert.equal(page.find('#rem-link').getAttribute('href'), 'https://github.com/quick/two');
      // Something else is typed, but not asked for
      page.find('#rem-repo').value = 'typed/only';
      await page.click(page.button('Source', '#rem-list'));
      const asked = decodeURIComponent(page.calls[page.calls.length - 1].url);
      assert.ok(asked.includes('repo=quick/two') && asked.includes('b'.repeat(40)), asked);
      // A preview of the list before doesn't open under the next one
      page.find('#rem-repo').value = 'slow/preview';
      page.run('void loadRemoteCatalog()');
      await page.idle();
      assert.equal(page.text('#rem-preview'), '', 'the open one is gone with its list');
      page.run("void inspectRemoteComponent(0, 'file')");
      page.find('#rem-repo').value = 'quick/two';
      page.run('void loadRemoteCatalog()');
      await soon();
      preview.give({ body: { ok: true, file: 'late.lyn', source: 'late' } });
      await page.idle();
      assert.ok(!page.text('#rem-preview').includes('late'), page.text('#rem-preview'));
    },

    async thePreviewHasTheFocus() {
      const page = await studio();
      await go(page, 'ui', 'remote');
      const open = page.button('Docs', '#rem-list');
      await page.click(open);
      assert.ok(page.focus.hasAttribute('data-title') && page.focus.textContent.startsWith('StatusBadge'), page.focus.outerHTML.slice(0, 200));
      await page.click(page.button('FAQ', '#rem-preview'));
      assert.equal(page.focus.textContent, 'FAQ', 'its own buttons keep it');
      assert.equal(page.focus.getAttribute('aria-pressed'), 'true');
      await page.click(page.button('Close', '#rem-preview'));
      assert.equal(page.text('#rem-preview'), '');
      assert.equal(page.focus.textContent, 'Docs', 'it goes back to where it came from');
    },

    async theFocusFollows() {
      const page = await studio();
      await go(page, 'db', 'tables');
      await page.click(page.button('Browse', '#studio-main'));
      assert.ok(page.focus === h1(page), 'the button is gone: ' + page.focus.outerHTML.slice(0, 200));
      await page.click(page.button('SQL Runner', '#sidebar'));
      assert.equal(page.focus.getAttribute('aria-current'), 'page', 'a menu entry keeps it: ' + page.focus.outerHTML.slice(0, 200));
      const console_ = await admin();
      await console_.click(console_.button('Open', '#admin-main'));
      assert.ok(console_.focus === h1(console_));
      await console_.click(console_.all('.top-nav').find(b => b.dataset.tab === 'reports'));
      assert.equal(console_.focus.dataset.tab, 'reports');
    },

    async theGraphByKeyboard() {
      const listeners = [];
      const page = await studio();
      page.window.removeEventListener = (type, fn) => { page.window.listeners[type] = (page.window.listeners[type] || []).filter(f => f !== fn); };
      const count = () => ['pointermove', 'pointerup', 'pointercancel'].map(t => (page.window.listeners[t] || []).length).join();
      await go(page, 'graph');
      const nodes = () => page.all('svg [role="button"]');
      assert.equal(page.find('.lg svg').getAttribute('role'), 'group', 'an image would hide what is in it');
      assert.equal(nodes().length, page.all('.lg-item').length);
      const card = () => nodes().find(n => n.getAttribute('aria-label').startsWith('Card, '));
      const view = page.find('.lg svg').getAttribute('viewBox');
      card().focus();
      for (const [key, pressed] of [['Enter', 'true'], [' ', 'false'], [' ', 'true']]) {
        page.key(key);
        assert.ok(page.focus === card(), 'the node that was drawn anew has the focus');
        assert.equal(card().getAttribute('aria-pressed'), pressed);
      }
      assert.equal(page.find('.lg svg').getAttribute('viewBox'), view, 'a node in sight moves nothing');
      assert.equal(page.all('.lg-item').filter(b => b.getAttribute('aria-pressed') === 'true').length, 1);
      // A link in the details, and the way back
      const link = page.find('.lg-info [data-go]');
      await page.click(link);
      assert.ok(page.focus !== page.document.body && page.find('.lg-info').contains(page.focus), page.focus.outerHTML.slice(0, 200));
      page.all('.lg-item')[0].focus();
      page.key('Enter');
      assert.ok(page.focus === page.all('.lg-item')[0]);
      // Nearer, until a node is out of sight; the one that gets the focus is brought into it
      for (let i = 0; i < 12; i++) await page.click(page.find('[data-zoom="0.8"]'));
      const near = page.find('.lg svg').getAttribute('viewBox');
      assert.ok(Number(near.split(' ')[2]) < Number(view.split(' ')[2]) / 5);
      card().focus();
      const [x, y, w, h] = page.find('.lg svg').getAttribute('viewBox').split(' ').map(Number);
      const [cx, cy] = card().getAttribute('transform').match(/[\d.]+/g).map(Number);
      assert.ok(cx + 95 > x && cx + 95 < x + w && cy + 23 > y && cy + 23 < y + h, 'the node is in sight');
      // Not under a pointer that is pressing it: the click would miss
      page.find('[data-zoom="0.8"]').focus();
      page.find('.lg svg').setAttribute('viewBox', '');
      const other = nodes().find(n => n !== card());
      page.find('.lg-stage').dispatchEvent({ type: 'pointerdown', bubbles: false });
      other.focus();
      assert.equal(page.find('.lg svg').getAttribute('viewBox'), '');
      // Drawing it again and again leaves nothing behind
      const before = count();
      for (let i = 0; i < 3; i++) await go(page, 'graph');
      assert.equal(count(), before);
      assert.equal(count(), '0,0,0');
      const svg = page.find('.lg svg');
      svg.dispatchEvent({ type: 'pointerdown', clientX: 5, clientY: 5, bubbles: true });
      assert.equal(count(), '1,1,1');
      const was = svg.getAttribute('viewBox');
      for (const fn of page.window.listeners.pointermove) fn({ clientX: 50, clientY: 50 });
      assert.notEqual(svg.getAttribute('viewBox'), was, 'it moves');
      for (const fn of page.window.listeners.pointerup) fn({});
      assert.equal(count(), '0,0,0', 'and it stops');
    },

    // ----------------------------------------------------------------------------------------------------- Admin
    async adminKeepsTheFieldAndTheCursor() {
      const page = await admin(one(), a => a === '/api/cards' || a.startsWith('/api/cards?') ? { body: { items: Array.from({ length: 60 }, (_, i) => ({ id: i, title: 'Card ' + i })) } } : null);
      await go(page, 'cards');
      const at = async (id, value) => {
        const field = page.document.getElementById(id);
        field.focus();
        field.setSelectionRange(2, 3);
        await page.type(field, value);
        const now = page.document.getElementById(id);
        assert.ok(now !== field && page.focus === now && now.value === value, id);
        assert.deepEqual([now.selectionStart, now.selectionEnd], [2, 3], id + ': the cursor stays in the middle of the word');
      };
      const table = page.all('input').find(i => i.id.startsWith('tbls_')).id;
      await at(table, 'Card');
      // Pages and columns
      const next = () => page.all('button').find(b => b.id.startsWith('next_'));
      await page.click(next());
      assert.ok(page.focus === next() && said(page) === 'Page 2');
      await page.click(next());
      assert.ok(next().disabled && page.focus !== page.document.body, 'the last page: the focus is still in the card');
      const column = () => page.all('th').find(th => th.textContent.trim() === 'Title');
      for (const sorted of ['ascending', 'descending', 'ascending']) {
        await page.click(column().querySelector('button'));
        assert.equal(column().getAttribute('aria-sort'), sorted);
        assert.ok(page.focus === column().querySelector('button'));
      }
      assert.deepEqual(page.all('th').map(th => th.getAttribute('aria-sort')).filter(s => s !== 'none'), ['ascending']);
      await go(page, 'overview');
      await at('ov-search', 'cards');
      await go(page, 'docs');
      await at('docs-search', 'csv');
      await go(page, 'rbac', 'roles');
      await at('rbac-perm-search', 'cards');
      await go(page, 'rbac', 'permissions');
      await at('rbac-perm-search', 'card');
    },

    async adminKeepsWhatIsTyped() {
      const page = await admin(one(), (a, call) => a === 'rbac/roles' && call.method === 'DELETE' ? { status: 422, body: { error: 'In use' } } : null);
      await go(page, 'rbac', 'roles');
      const value = id => page.document.getElementById(id).value;
      await page.type('#new-role-name', 'Printers');
      page.find('#new-role-wildcard').checked = true;
      await page.type('#edit-role-name', 'Renamed');
      await page.type('#rbac-perm-search', 'cards');
      assert.deepEqual([value('new-role-name'), page.find('#new-role-wildcard').checked, value('edit-role-name')], ['Printers', true, 'Renamed'], 'after a search');
      await page.click(page.button('Delete Role'));
      assert.match(said(page), /^Delete role ".*" and remove it from all user groups\?$/);
      assert.equal(page.focus.textContent, 'Delete Role', 'the question comes right after the button');
      await page.click(page.button('Cancel', '#admin-main'));
      assert.equal(page.focus.textContent, 'Delete Role');
      assert.ok(!page.find('.confirm-bar'));
      await page.click(page.button('Delete Role'));
      await page.click(page.button('Confirm Delete'));
      assert.ok(page.text('#rbac-flash').includes('In use'));
      assert.deepEqual([value('new-role-name'), value('edit-role-name')], ['Printers', 'Renamed'], 'after a question and an error');
      // Another role's fields are its own
      const data = one();
      data.admin.rbac.roles.push({ ...data.admin.rbac.roles[0], id: 77, name: 'Second' });
      const two = await admin(data);
      await go(two, 'rbac', 'roles');
      await two.type('#edit-role-desc', 'typed for the first');
      await two.click(two.all('.role-pill')[1]);
      assert.equal(two.find('#edit-role-desc').value, data.admin.rbac.roles[0].description || '');
      assert.deepEqual(two.all('.role-pill').map(p => p.getAttribute('aria-pressed')), ['false', 'true']);
      // Refresh shows what the server has
      await two.type('#edit-role-desc', 'typed');
      await two.click(two.button('Refresh', '#admin-main'));
      assert.equal(two.find('#edit-role-desc').value, data.admin.rbac.roles[0].description || '');
      // The members of a group
      await go(page, 'rbac', 'groups');
      const box = page.all('[name="group_member"]')[0];
      const was = box.checked;
      box.checked = !was;
      await page.click(page.button('Delete Group'));
      assert.equal(page.all('[name="group_member"]')[0].checked, !was);
      assert.equal(page.all('[name="group_member"]')[0].closest('.perm-check').classList.contains('checked'), !was);
      // The fields of an item, when the tab's docs open above it
      await go(page, 'cards');
      const title = () => page.all('input').find(i => i.name === 'title');
      await page.type(title(), 'half a sen');
      await page.click('#btn-tab-docs');
      assert.equal(title().value, 'half a sen');
    },

    // An answer that comes when the visitor is on another tab, or after a newer one
    async adminAnswersThatComeLate() {
      const rbac = held(), first = held();
      let inspected = 0;
      const data = one();
      const page = await admin(data, a => a === 'rbac' ? rbac.wait : a.startsWith('rbac/inspect') && ++inspected === 1 ? first.wait : null);
      page.run("switchTab('rbac', 'roles')");
      page.run("switchTab('overview', null)");
      const shown = page.text('#admin-main');
      rbac.give({ body: data.admin.rbac });
      await page.idle();
      assert.equal(page.text('#admin-main'), shown, 'Access Control doesn\'t come in front of it');
      await go(page, 'rbac', 'inspect');
      page.run('void rbacInspect()');
      page.run('void rbacInspect()');
      await soon();
      const answer = page.text('#admin-main');
      assert.match(answer, /Permission cards\.view: (ALLOWED|DENIED)/);
      first.give({ body: { ok: true, groups: [], roles: [], permissions: [], check: { key: 'old.one', allowed: false } } });
      await page.idle();
      assert.equal(page.text('#admin-main'), answer);
      // A list that is asked for again while the first answer is on its way
      const slow = held();
      let asked = 0;
      const list = title => ({ body: { items: [{ id: 1, title }] } });
      const cards = await admin(one(), a => a.startsWith('/api/cards') ? (++asked === 1 ? slow.wait : list('new')) : null);
      cards.run("switchTab('cards', null)");
      cards.run("void executeItem('endpoint:GET:/api/cards', false)"); // as after a change in the same tab
      await soon();
      slow.give(list('old'));
      await cards.idle();
      assert.ok(asked === 2 && /new/.test(cards.text('#group-cards table')) && !/old/.test(cards.text('#group-cards table')));
      assert.ok(!cards.text('#group-cards').includes('Loading...'));
    },

    // Refresh reads again; what was done once isn't done once more
    async refreshDoesNothingAgain() {
      const page = await admin(one(), a => a === 'invoke' ? { body: { ok: true, result: { done: 1 } } } : null);
      await go(page, 'maintenance');
      const run = page.all('button').find(b => b.id.startsWith('run_'));
      await page.click(run);
      assert.equal(sent(page, 'invoke').length, 1);
      assert.match(said(page), /succeeded$/);
      assert.ok(page.focus.id === run.id, 'the button has the focus while it runs and after');
      await page.click('#btn-refresh');
      assert.equal(sent(page, 'invoke').length, 1, 'Refresh ran it again');
      await go(page, 'reports');
      const read = sent(page, 'invoke').length;
      await page.click('#btn-refresh');
      assert.equal(sent(page, 'invoke').length, read + 1, 'a list is read again');
      const again = `executeItem(${JSON.stringify(one().admin.schema.items.find(i => i.type === 'stats').id)}, true);`;
      page.run(again + again);
      await page.idle();
      assert.equal(sent(page, 'invoke').length, read + 2, 'a second click while it loads asks nothing');
    },

    async whatAnItemAsksAndAnswers() {
      const data = one();
      const item = data.admin.schema.items.find(i => i.confirm);
      item.params.push({ ...item.params[0], name: 'paper', label: 'Paper', input: 'file', required: false, help: 'A PDF' });
      item.kind = 'endpoint'; item.method = 'POST'; item.path = '/api/print/{title}'; item.placeholders = ['title']; item.hasUpload = true;
      const page = await admin(data, a => a.startsWith('/api/print') ? { status: 422, body: { error: 'No', errors: { copies: ['Too many'] } } } : null);
      await go(page, 'cards', 'item:' + item.id);
      const field = n => page.all('#admin-main input').find(i => i.name === n);
      const file = new File(['x'], 'a.pdf');
      field('paper').files = [file];
      field('title').value = '..';
      const submit = () => page.all('button').find(b => b.id.startsWith('run_'));
      await page.click(submit());
      assert.equal(said(page), 'Sure?');
      await page.click(page.button('Cancel', '#admin-main'));
      assert.ok(page.focus === submit());
      await page.click(submit());
      await page.click(page.button('Confirm & Run'));
      assert.ok(!page.calls.some(c => c.url.startsWith('/api/')), 'another address than the one that is shown');
      field('title').value = 'a/b';
      await page.click(submit());
      await page.click(page.button('Confirm & Run'));
      const call = page.calls[page.calls.length - 1];
      assert.equal(call.url, '/api/print/a%2Fb');
      assert.equal(call.body.get('paper')?.name, 'a.pdf', 'the file that was chosen before the question');
      assert.equal(said(page), item.title + ': No');
      assert.equal(field('copies').getAttribute('aria-invalid'), 'true');
      assert.equal(page.text('#' + field('copies').getAttribute('aria-describedby').split(' ').pop()), 'Too many');
      assert.equal(page.text('#' + field('paper').getAttribute('aria-describedby')), 'A PDF');
      assert.ok(field('title').getAttribute('aria-required') === 'true' && !field('paper').hasAttribute('aria-required'));
      // A CSV file is chosen with the keyboard, too
      await go(page, 'cards');
      const csv = page.all('input').find(i => i.id.startsWith('csvf_'));
      assert.ok(csv.closest('label') && page.stops().includes(csv), 'the file field can be reached');
      await page.click(page.button('Paste CSV'));
      assert.equal(page.focus.getAttribute('aria-pressed'), 'true');
    },
  };
} };
