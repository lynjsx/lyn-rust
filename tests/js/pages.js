// Runs the shared pages (src/Dev/ui) the way a person uses them, with what lyn-php really answers.
//
//   node tests/js/pages.js <folder of the pages> <answers.json> [case]    # one JSON line per case: {name, ok, message}
//   ... activity                                                          # those of activity.js only
//
// answers.json: {studio: {"<action>": data}, admin: {"<action>": data}} (SharedUiFixture::answers())
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const { open } = require(process.env.LYN_TEST_DOM || './dom.js');
const access = require('./access.js');
const activity = require('./activity.js');

const [dir, answersFile, only] = process.argv.slice(2);
const answers = JSON.parse(fs.readFileSync(answersFile, 'utf8'));
// Sections of the page for things this port doesn't have: with answers as the document describes them
for (const [f, t] of [['activity.workflows', 'workflowsEmpty'], ['activity.traces', 'tracesEmpty']]) {
  if (answers.studio.overview.features.includes(f)) continue;
  answers.studio.overview.features.push(f);
  answers.studio.overview.text[t] = activity.TEXTS[t];
  for (const [action, data] of Object.entries(activity.MORE)) if (action.startsWith(f.slice(9))) answers.studio[action] = data;
}
const file = name => fs.readFileSync(path.join(dir, name), 'utf8');
const copy = data => JSON.parse(JSON.stringify(data));
const one = () => copy(answers);

const STUDIO = file('studio.html').split('__STUDIO_GRAPH_JS__').join(file('studio-graph.js'));
const ADMIN = file('admin.html').split('__BASE_JSON__').join('"/_lyn/admin"').split('__ADMIN_TITLE__').join('Shop Admin').split('__ADMIN_PREFIX__').join('/_lyn/admin');
const LOGIN = data => file('admin-login.html').split('__BASE_JSON__').join('"/_lyn/admin"').split('__ADMIN_TITLE__').join('Shop Admin')
  .split('__ADMIN_PREFIX__').join('/_lyn/admin').split('__LOGIN_JSON__').join(JSON.stringify(data));
const FORBIDDEN = file('admin-forbidden.html').split('__BASE_JSON__').join('"/_lyn/admin"').split('__ADMIN_TITLE__').join('Shop Admin').split('__REASON__').join('No.');

// Opens a page over some answers. `changed(action, call)` may answer first: {status, body}, or null for the usual one
async function start(html, prefix, data, changed = null, options = {}) {
  const page = open(html, {
    ...options,
    fetch: async (url, call) => {
      const action = url.startsWith(prefix) ? url.slice(prefix.length) : url;
      const special = changed && await changed(action, call);
      if (special) return special;
      const key = decodeURIComponent(action).replace('&refresh=0', '');
      if (key in data) return { body: data[key] };
      // Asked in another way (another repository, table or user): the same kind of answer
      const [short, query] = key.split('?');
      const wanted = new URLSearchParams(query).get('file');
      const near = Object.keys(data).find(k => k.split('?')[0] === short && (!wanted || k.includes(`file=${wanted}&`)));
      return near ? { body: data[near] } : { status: 404, body: { ok: false, error: 'Nothing answers ' + key } };
    },
  });
  await page.idle();
  return page;
}
const studio = (data = one(), changed, options) => start(STUDIO, '/_lyn/studio/api/', data.studio, changed, options);
const admin = (data = one(), changed, options) => start(ADMIN, '/_lyn/admin/api/', data.admin, changed, options);
const go = async (page, tab, sub = null) => { page.run(`switchTab(${JSON.stringify(tab)}, ${JSON.stringify(sub)})`); await page.idle(); };
const sent = (page, action) => page.calls.filter(c => c.method !== 'GET' && c.url.endsWith('/api/' + action)).map(c => c.body === undefined ? null : JSON.parse(c.body));

const STUDIO_VIEWS = [
  ['overview', 'summary'], ['overview', 'env'], ['overview', 'cache'],
  ['routes', 'pages'], ['routes', 'endpoints'], ['routes', 'rpc'], ['routes', 'services'], ['routes', 'playground'],
  ['graph', null],
  ['auth', 'impersonation'], ['auth', 'matrix'], ['auth', 'global'], ['auth', 'builtin'],
  ['db', 'tables'], ['db', 'table:users'], ['db', 'sql'], ['db', 'migrations'], ['db', 'queue'],
  ['activity', 'live'], ['activity', 'schedules'], ['activity', 'mail'], ['activity', 'workflows'], ['activity', 'traces'],
  ['ui', 'catalog'], ['ui', 'remote'], ['ui', 'crud'], ['ui', 'export'], ['ui', 'install'],
  ['profiler', 'all'], ['diagnostics', null], ['diagnostics', 'files'],
];
const adminViews = data => [
  ['overview', null], ...(data.admin.schema.groups || []).map(g => [g.slug, null]),
  ['rbac', 'roles'], ['rbac', 'groups'], ['rbac', 'permissions'], ['rbac', 'inspect'],
  ...data.admin.docs.sections.map(s => ['docs', s.id]),
];

// Every text and number of every answer, one at a time and all at once, replaced by HTML that would do something.
// `uses`: the views each action's answer is shown in (a function gets the "id" that was asked for). The number of views
async function hostile(side, uses, data_ = one) {
  const HOSTILE = `"><img src=x onerror=boom()>'\\\`\${boom()}&lt;`;
  // The port's own HTML
  const trusted = { overview: /^(text|features|framework\.keywords)(\.|$)/, schema: /^(text|features|framework\.keywords)(\.|$)/ };
  const paths = (value, at = '') => Array.isArray(value) ? [...new Set(value.flatMap(v => paths(v, at + '.*')))]
    : value && typeof value === 'object' ? Object.entries(value).flatMap(([k, v]) => paths(v, at ? at + '.' + k : k))
    : typeof value === 'string' || typeof value === 'number' ? [at] : [];
  const put = (value, way) => {
    if (!way.length) return typeof value === 'string' || typeof value === 'number' ? HOSTILE : value;
    const [key, ...rest] = way;
    if (Array.isArray(value)) return key === '*' ? value.map(v => put(v, rest)) : value;
    if (value && typeof value === 'object' && key in value) return { ...value, [key]: put(value[key], rest) };
    return value;
  };
  const check = (page, where) => {
    for (const el of page.document.querySelectorAll('*')) {
      assert.ok(!(el.localName === 'img' && el.getAttribute('src') === 'x'), `${where}: an image of the attacker's`);
      for (const name of el.getAttributeNames()) {
        const value = el.getAttribute(name);
        assert.ok(!/boom|onerror/.test(name), `${where}: <${el.localName}> has the attribute ${name}`);
        if (name.startsWith('on')) assert.ok(!value.replace(/'(?:\\.|[^'\\])*'|"(?:\\.|[^"\\])*"/g, '').includes('boom'), `${where}: ${name}="${value}"`);
        if (name === 'style') assert.ok(!value.includes('boom'), `${where}: style="${value}"`);
      }
    }
  };
  // What a view shows after a click, too
  const inside = async (page, tab, sub) => {
    if (tab === 'profiler') for (const e of page.all('#sidebar [data-id]').slice(0, 1)) await page.click(e);
    if (tab === 'graph') for (const id of page.all('.lg-item').map(b => b.dataset.id)) { page.all('.lg-item').find(b => b.dataset.id === id).click(); check(page, 'graph: ' + id); }
    if (sub === 'remote') for (const label of ['Source', 'Demo', 'Docs']) if (page.all('#rem-list button').some(b => b.textContent.trim() === label)) { await page.click(page.button(label, '#rem-list')); check(page, 'remote: ' + label); }
    if (sub === 'inspect') { await page.click(page.button('Inspect Effective Permissions')); check(page, 'inspect'); }
    if (sub === 'roles' && page.all('button').some(b => b.textContent === 'Delete Role')) await page.click(page.button('Delete Role'));
    // A message above the view says the thing's name; and a connection's name is in the buttons of the migrations
    for (const at of ['Run now', 'Send', 'Show']) for (const b of page.all('#studio-main button').filter(b => b.textContent === at).slice(0, 1)) { await page.click(b); check(page, at); }
    if (sub === 'migrations') for (const b of page.all('#studio-main button').filter(b => /^R.* on /.test(b.textContent))) { await page.click(b); check(page, 'asked once more'); b.dataset.asked = '1'; await page.click(b); check(page, 'migrated'); }
  };
  let seen = 0;
  for (const [action, data] of Object.entries(answers[side])) {
    const name = action.split('?')[0];
    const views = typeof uses[name] === 'function' ? uses[name](new URLSearchParams(action.split('?')[1]).get('id')) : uses[name];
    if (!views) continue;
    const leaves = paths(data).filter(p => !(trusted[name] || /$^/).test(p));
    for (const way of [...leaves.map(p => [p]), leaves]) {
      const changed = data_();
      for (const p of way) changed[side][action] = put(changed[side][action], p.split('.'));
      const where = `${side} ${action} ${way.length === 1 ? way[0] : '(everything)'}`;
      const page = await (side === 'studio' ? studio : admin)(changed, (a, call) => a.startsWith('/api/cards') || a === 'invoke' ? { body: { ok: true, result: { items: [{ [HOSTILE]: HOSTILE, color: HOSTILE, value: 5 }] }, items: [{ [HOSTILE]: HOSTILE }] } }
        : call.method === 'POST' && /^(schedules\/run|live\/send|migrations\/)/.test(a) ? { body: { ok: true, status: HOSTILE, durationMs: HOSTILE, applied: [HOSTILE], rolledBack: [HOSTILE], registered: a.length > 99 } } : null);
      check(page, where);
      for (const [tab, sub] of views) {
        try {
          await go(page, tab, sub);
          check(page, where + ` in ${tab}/${sub}`);
          await inside(page, tab, sub);
          check(page, where + ` in ${tab}/${sub}`);
        } catch (e) {
          e.message = `${where} in ${tab}/${sub}: ${e.message}`;
          throw e;
        }
        seen++;
      }
      page.close();
    }
  }
  return seen;
}

const cases = {
  // --------------------------------------------------------------------------------------------- every view works
  async everyStudioView() {
    const page = await studio();
    const says = {
      'overview/env': 'APP_NAME', 'overview/cache': 'cards.kept', 'routes/endpoints': '/api/cards', 'routes/rpc': 'save_card', 'routes/services': 'billing',
      'graph/null': 'Lost.lyn', 'auth/impersonation': 'bob@example.com', 'auth/matrix': '/api/cards', 'db/tables': 'users', 'db/table:users': 'Ada',
      'db/migrations': 'create_notes', 'db/queue': 'No paper', 'ui/catalog': 'DataTable', 'ui/remote': 'StatusBadge', 'ui/export': 'Card.lyn',
      'profiler/all': 'save_card', 'diagnostics/null': 'never closed', 'diagnostics/files': 'Card.lyn',
      'activity/live': 'orders:{id}', 'activity/schedules': 'clean-up', 'activity/mail': 'Your order', 'activity/workflows': 'onboarding', 'activity/traces': 'GET /orders',
    };
    for (const [tab, sub] of STUDIO_VIEWS) {
      await go(page, tab, sub);
      const text = page.text('#studio-main');
      assert.ok(!page.find('#studio-main [role="alert"]') || tab === 'graph', `${tab}/${sub} shows an error: ${text.slice(0, 200)}`);
      if (says[`${tab}/${sub}`] && tab !== 'graph') assert.ok(text.includes(says[`${tab}/${sub}`]), `${tab}/${sub} shows ${says[`${tab}/${sub}`]}: ${text.slice(0, 300)}`);
    }
    await go(page, 'graph');
    for (const c of answers.studio.graph.components) {
      page.all('.lg-item').find(b => b.dataset.id === c.id).click();
      assert.ok(page.text('.lg-info').includes(`${c.file}:${c.line}`), c.name);
      page.all('.lg-item').find(b => b.dataset.id === c.id).click();
    }
    return page;
  },

  async everyAdminView() {
    const data = one();
    const page = await admin(data, (action, call) => call.url.startsWith('/api/cards') ? { body: { items: [{ id: 1, title: 'One', n: 5 }] } }
      : action === 'invoke' ? { body: { ok: true, status: 200, result: { cards: 2, open: true }, durationMs: 1 } } : null);
    for (const [tab, sub] of adminViews(data)) {
      await go(page, tab, sub);
      assert.ok(page.text('#admin-main').length > 40 && !page.find('#admin-main [role="alert"]'), `${tab}/${sub}: ${page.text('#admin-main').slice(0, 200)}`);
      assert.ok(!page.text('#admin-main').includes('{{'), `${tab}/${sub} has a token that nothing filled in`);
    }
    await go(page, 'cards');
    assert.ok(page.text('#admin-main').includes('One'), 'the table of cards loads by itself');
    return page;
  },

  // --------------------------------------------------------------------------------------------- what can be reached
  // hidden wins over every rule about display, or a tab this port doesn't have would still be there
  async hiddenIsHidden() {
    for (const name of ['studio.html', 'admin.html']) {
      assert.match(file(name), /\[hidden\]\s*\{\s*display:\s*none\s*!important\s*\}/, name);
    }
  },

  async sectionsAPortDoesNotHave() {
    const data = one();
    data.studio.overview.features = ['routes.rpc', 'db.sql', 'db.queue'];
    const page = await studio(data);
    assert.deepEqual(page.all('.top-nav').filter(b => page.visible(b)).map(b => b.dataset.tab), ['routes', 'db'], 'the tabs that are left');
    assert.ok(page.text('#studio-main').includes('save_card'), 'the first page is one there is');
    // By the menu, a script, or a click on something hidden: no way in
    for (const tab of ['overview', 'auth', 'activity', 'ui', 'graph', 'profiler', 'diagnostics']) {
      const before = page.text('#studio-main');
      for (const b of page.all(`[data-tab="${tab}"]`)) b.click();
      await go(page, tab);
      assert.equal(page.text('#studio-main'), before, tab + ' opens');
    }
    assert.ok(!page.find('#studio-main [data-f="routes.playground"]'), 'no button to a section that is not there');
    await go(page, 'routes', 'pages');
    assert.ok(!page.text('#studio-main').startsWith('Pages'), 'a section the port lacks shows the first it has instead');
    await go(page, 'db', 'migrations');
    assert.ok(page.text('#studio-main').startsWith('SQL Query Runner'));
    assert.ok(!page.find('#sidebar [data-f="db.migrations"]') && page.find('#sidebar [data-f="db.queue"]'));

    const less = one();
    less.admin.schema.features = ['groups'];
    const console_ = await admin(less, null, { hash: '#rbac' });
    for (const tab of ['rbac', 'docs']) {
      await go(console_, tab);
      assert.ok(!/Access Control —|Documentation/.test(console_.text('#admin-main')), tab + ' opens');
    }
    assert.ok(!console_.all('button').some(b => console_.visible(b) && /Docs|Access/.test(b.textContent)), 'no button to the Docs or Access Control');
    assert.ok(!console_.calls.some(c => /rbac|docs/.test(c.url)), 'and nothing is asked about them');
  },

  async noFeaturesListedIsAllOfThem() {
    const data = one();
    delete data.studio.overview.features;
    delete data.admin.schema.features;
    const page = await studio(data);
    assert.equal(page.all('.top-nav').filter(b => page.visible(b)).length, 9);
    assert.equal((await admin(data)).all('#top-tabs [data-tab="rbac"], #top-tabs [data-tab="docs"]').length, 2);
  },

  async textsAndFeaturesFollowTheServer() {
    const data = one();
    let down = true;
    const page = await studio(data, () => down ? { status: 502, body: '<h1>Bad gateway</h1>' } : null);
    assert.ok(page.text('#studio-main').includes('502'), 'the first answer failed, and the page says so: ' + page.text('#studio-main'));
    down = false;
    await go(page, 'ui', 'remote');
    assert.ok(page.text('#studio-main').includes('StatusBadge'), 'the next click works, with the framework known by now');
    await go(page, 'auth', 'global');
    // The app was changed and restarted: the page isn't loaded again
    data.studio.overview.text.middlewareEmpty = 'None <b>here</b>';
    data.studio.overview.framework.runtime = 'Newer';
    data.studio.overview.features = ['overview.summary', 'auth.global'];
    data.studio.middlewares.global = [];
    await go(page, 'overview', 'summary');
    assert.ok(page.text('#studio-main').includes('Newer Version'));
    assert.equal(page.visible('.top-nav[data-tab="db"]'), false, 'a section that is gone is hidden');
    await go(page, 'auth', 'global');
    assert.ok(page.text('#studio-main').includes('None here'));
  },

  // --------------------------------------------------------------------------------------------- keyboard
  async menusByKeyboard() {
    for (const [name, page] of [['studio', await studio()], ['admin', await admin()]]) {
      const opener = page.find('#tb-more-btn'), menu = page.find('#tb-more-menu');
      const items = () => [...menu.querySelectorAll('.menu-item')].filter(i => page.visible(i));
      const at = () => items().indexOf(page.focus);
      const closed = why => { assert.equal(menu.hidden, true, `${name}: ${why}`); assert.equal(opener.getAttribute('aria-expanded'), 'false', `${name}: aria-expanded after ${why}`); };
      closed('at first');
      opener.focus();
      page.key('Enter');
      assert.equal(menu.hidden, false, name);
      assert.equal(opener.getAttribute('aria-expanded'), 'true', name);
      assert.ok(items().length > 2 && at() >= 0, name + ': the focus is in the menu');
      page.key('Home');
      assert.equal(at(), 0, name + ': Home');
      page.key('ArrowDown');
      assert.equal(at(), 1, name + ': ArrowDown');
      page.key('ArrowUp'); page.key('ArrowUp');
      assert.equal(at(), items().length - 1, name + ': ArrowUp from the first goes to the last');
      page.key('ArrowDown');
      assert.equal(at(), 0, name + ': and ArrowDown from the last to the first');
      page.key('End');
      assert.equal(at(), items().length - 1, name + ': End');
      page.key('Escape');
      closed('Escape');
      assert.equal(page.focus, opener, name + ': the focus is back on the button');
      // Tab leaves the menu and closes it; its items are no stops of their own
      page.key('ArrowDown');
      assert.equal(menu.hidden, false, name + ': ArrowDown on the button opens it');
      page.key('Tab');
      closed('Tab');
      assert.ok(!menu.contains(page.focus), name);
      opener.focus();
      page.key('ArrowUp');
      assert.equal(at(), items().length - 1, name + ': ArrowUp on the button opens it at the end');
      page.key('Tab', true);
      closed('Shift+Tab');
      // An item that was chosen: the focus isn't lost with it
      opener.focus(); page.key('Enter'); page.key('End');
      page.find('#toggle-theme').focus();
      page.key('Enter');
      closed('choosing');
      assert.equal(page.focus, opener, name + ': the focus after choosing an item');
      // Only one is open
      await page.click('#tb-more-btn');
      page.find('#tb-section-btn').click();
      closed('another menu opened');
      page.document.body.click();
      assert.equal(page.find('#tb-section-menu').hidden, true, name + ': a click elsewhere closes it');
    }
  },

  async sidebarByKeyboard() {
    for (const [name, page] of [['studio', await studio()], ['admin', await admin()]]) {
      const toggle = page.find('#toggle-sidebar'), side = page.find('#sidebar');
      const inside = () => page.stops().filter(el => side.contains(el)).length;
      assert.equal(toggle.getAttribute('aria-expanded'), 'true', name);
      assert.equal(toggle.getAttribute('aria-controls'), 'sidebar', name);
      assert.ok(inside() > 0, name);
      await page.click(toggle);
      assert.equal(toggle.getAttribute('aria-expanded'), 'false', name);
      assert.equal(inside(), 0, name + ': what can\'t be seen can\'t be reached with Tab');
      await go(page, name === 'studio' ? 'routes' : 'docs');
      assert.equal(inside(), 0, name + ': nor after another tab was opened');
      await page.click(toggle);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true', name);
      assert.ok(inside() > 0, name);
    }
  },

  // --------------------------------------------------------------------------------------------- errors
  async everyActionSaysWhatWentWrong() {
    const fails = page => page.text('#studio-main').includes('The disk is full');
    const refuse = action => ({ status: 500, body: { error: 'The disk is full: ' + action } });
    const mutations = [
      ['overview', 'cache', () => 'Flush', 'cache/flush'], ['overview', 'cache', () => 'Forget', 'cache/forget'],
      ['auth', 'impersonation', () => 'Impersonate', 'impersonation/start'],
      ['db', 'migrations', () => 'Run Migrations', 'migrations/run'], ['db', 'migrations', () => 'Rollback Last Batch', 'migrations/rollback'],
      ['db', 'queue', () => 'Work Ready Jobs', 'queue/work'], ['db', 'queue', () => 'Retry', 'queue/retry'], ['db', 'queue', () => 'Forget', 'queue/forget'],
      ['db', 'queue', () => 'Retry All Failed', 'queue/retry'], ['db', 'queue', () => 'Flush Failed', 'queue/forget'],
      ['ui', 'catalog', () => '+ Add to Project', 'ui/add'], ['ui', 'remote', () => '+ Install', 'ui/remote/install'],
      ['ui', 'crud', () => 'Generate CRUD Page', 'ui/crud'], ['ui', 'export', () => 'Export JSON', 'ui/export'], ['ui', 'install', () => 'Install Component', 'ui/install'],
      ['profiler', 'all', () => 'Clear', 'profiler/clear'],
      ['activity', 'live', () => 'Send', 'live/send'], ['activity', 'schedules', () => 'Run now', 'schedules/run'], ['activity', 'mail', () => 'Clear', 'mail/clear'], ['activity', 'traces', () => 'Clear', 'traces/clear'],
    ];
    for (const [tab, sub, label, action] of mutations) {
      const page = await studio(one(), (a, call) => call.method === 'POST' && a === action ? refuse(a) : null);
      await go(page, tab, sub);
      if (action === 'ui/crud') await page.type('#crud-model', 'Product');
      if (action === 'ui/install') await page.type('#inst-json', '{}');
      if (action === 'impersonation/start') await page.click(page.all('[data-id]').find(b => b.textContent.trim() === 'Impersonate'));
      else await page.click(page.button(label(), '#studio-main'));
      assert.equal(sent(page, action).length, 1, `${label()} asks for ${action}`);
      assert.ok(fails(page), `${tab}/${sub} ${label()}: ${page.text('#studio-main').slice(0, 300)}`);
    }
    // And every view, when what it shows doesn't come
    for (const [tab, sub] of STUDIO_VIEWS) {
      if (sub === 'playground' || (tab === 'ui' && sub === 'install')) continue;
      for (const answer of [refuse('here'), { status: 500, body: '' }, { status: 200, body: 'Oops' }, null]) {
        const page = await studio(one(), async () => { if (page_.down) { if (!answer) throw new TypeError('fetch failed'); return answer; } return null; }, {});
        await go(page, tab, sub);
        page_.down = true;
        await go(page, tab, sub);
        page_.down = false;
        const text = page.text('#studio-main');
        assert.ok(/disk is full|HTTP 500|HTTP 200|No answer from the server/.test(text), `${tab}/${sub} says nothing: ${text.slice(0, 200)}`);
      }
    }
  },

  async successIsSaidAsWell() {
    const page = await studio(one(), (a, call) => call.method !== 'POST' ? null : {
      'migrations/run': { body: { ok: true, applied: ['a_first.php', 'b_second.php'], migrations: [] } },
      'migrations/rollback': { body: { ok: true, rolledBack: [], migrations: [] } },
      'ui/add': { body: { ok: true, path: '/app/ui/components/DataTable.lyn', namespace: 'App\\Ui' } },
      'queue/retry': { body: { ok: true, retried: 1, stats: {} } },
      'cache/flush': { body: { ok: false } },
    }[a] || null);
    await go(page, 'db', 'migrations');
    await page.click(page.button('Run Migrations'));
    assert.ok(page.text('#studio-main').includes('b_second.php'), page.text('#studio-main').slice(0, 200));
    await page.click(page.button('Rollback Last Batch'));
    assert.ok(!page.text('#studio-main').includes('b_second.php'), 'the message is about the last action');
    await go(page, 'ui', 'catalog');
    await page.click(page.button('+ Add to Project'));
    assert.ok(page.text('#studio-main').includes('DataTable.lyn'), 'where the component went');
    await go(page, 'db', 'queue');
    assert.ok(!page.text('#studio-main').includes('DataTable.lyn'), 'and not on the next page');
    await page.click(page.button('Retry'));
    assert.ok(page.text('#studio-main').includes('1 failed job again'));
    await go(page, 'overview', 'cache');
    await page.click(page.button('Flush'));
    assert.ok(page.find('#studio-main [role="alert"]'), 'an answer that says it was not done');
  },

  async twoClicksAreOneAction() {
    let let_go;
    const wait = new Promise(done => { let_go = done; });
    const page = await studio(one(), async (a, call) => { if (a !== 'migrations/run' || call.method !== 'POST') return null; await wait; return { body: { ok: true, applied: [], migrations: [] } }; });
    await go(page, 'db', 'migrations');
    const run = page.button('Run Migrations');
    run.click(); run.click();
    let_go();
    await page.idle(); await page.idle();
    assert.equal(sent(page, 'migrations/run').length, 1);

    const console_ = await admin(one(), (a, call) => a === 'invoke' ? { body: { ok: true, status: 200, result: { ok: true }, durationMs: 1 } } : null);
    await go(console_, 'maintenance');
    const form = console_.find('#group-cards form');
    console_.submit(form);
    console_.submit(form);
    await console_.idle();
    assert.equal(sent(console_, 'invoke').length, 1, 'an action of the console');
  },

  async adminSaysWhatWentWrong() {
    const refuse = { status: 422, body: { ok: false, error: 'That name is taken' } };
    const data = one();
    const tries = [
      ['roles', '#new-role-name', 'Create Role', 'rbac/roles'], ['roles', '#edit-role-name', 'Save Role & Permissions', 'rbac/roles'],
      ['groups', '#new-grp-name', 'Create User Group', 'rbac/groups'], ['groups', '[name="group_member"]', 'Save User Group', 'rbac/groups'],
      ['permissions', '#new-perm-key', 'Save Permission Object', 'rbac/permissions'], ['permissions', null, 'Remove', 'rbac/permissions'],
    ];
    for (const [sub, field, label, action] of tries) {
      const page = await admin(data, (a, call) => call.method !== 'GET' && a === action ? refuse : null);
      await go(page, 'rbac', sub);
      if (field && field.startsWith('#')) await page.type(field, 'Typed text');
      await page.click(page.button(label, '#admin-main'));
      assert.equal(sent(page, action).length, 1, label);
      assert.ok(page.text('#admin-main').includes('That name is taken'), `${label}: ${page.text('#admin-main').slice(0, 200)}`);
      if (field && field.startsWith('#')) assert.equal(page.find(field).value, 'Typed text', `${label}: what was typed is kept`);
    }
    for (const [sub, label, action] of [['roles', 'Delete Role', 'rbac/roles'], ['groups', 'Delete Group', 'rbac/groups']]) {
      const page = await admin(data, (a, call) => call.method === 'DELETE' ? refuse : null);
      await go(page, 'rbac', sub);
      await page.click(page.button(label, '#admin-main'));
      await page.click(page.button('Confirm Delete', '#admin-main'));
      assert.deepEqual(sent(page, action), [{ id: 1 }]);
      assert.ok(page.text('#admin-main').includes('That name is taken'), label);
    }
    // Views whose data doesn't come
    const broken = { schema: ['overview', null], docs: ['docs', null], rbac: ['rbac', 'roles'], 'rbac/inspect': ['rbac', 'inspect'] };
    for (const [action, [tab, sub]] of Object.entries(broken)) {
      for (const answer of [{ status: 503, body: { ok: false, error: 'The disk is full' } }, { status: 502, body: '<html>' }, 'no answer']) {
        const page = await admin(data, a => { if (a.split('?')[0] !== action) return null; if (answer === 'no answer') throw new TypeError('fetch failed'); return answer; });
        await go(page, tab, sub);
        if (action === 'rbac/inspect') await page.click(page.button('Inspect Effective Permissions'));
        assert.ok(/The disk is full|HTTP 502|No answer from the server/.test(page.text('#admin-main')), `${action}: ${page.text('#admin-main').slice(0, 200)}`);
      }
    }
    // It can be tried again without loading the page, and what was asked for in the address is shown then
    let down = true;
    const page = await admin(data, () => down ? { status: 502, body: '' } : null, { hash: '#rbac/groups' });
    down = false;
    await page.click(page.button('Try again'));
    assert.ok(page.text('#admin-main').includes('Desk'));
    // Signing out that didn't work isn't shown as if it had
    data.admin.schema.loggedIn = true;
    const out = await admin(data, a => a === 'logout' ? { status: 500, body: { ok: false, error: 'The disk is full' } } : null);
    await out.click('#btn-logout');
    assert.ok(out.text('#admin-main').includes('The disk is full') && out.window.location.href === '');
    // An address nobody could have made
    const odd = await admin(data, null, { hash: '#%E0%A4%A' });
    assert.ok(odd.text('#admin-main').includes('Shop Admin Overview'), odd.text('#admin-main').slice(0, 200));
  },

  // --------------------------------------------------------------------------------------------- ids and numbers
  async jobIdsComeBackAsTheyWere() {
    for (const id of [7, '7', '9007199254740993', 'a"b\'<c>', 'x-1']) {
      const data = one();
      data.studio.queue.failed[0].id = id;
      const page = await studio(data);
      await go(page, 'db', 'queue');
      await page.click(page.button('Retry'));
      await page.click(page.button('Forget'));
      assert.deepEqual([sent(page, 'queue/retry'), sent(page, 'queue/forget')], [[{ id }], [{ id }]]);
    }
  },

  async accountIdsComeBackAsTheyWere() {
    for (const id of [5, '5', 'usr_"1"']) {
      const data = one();
      data.studio.impersonation.accounts = [{ id, name: 'Zoë', email: "o'hara@example.com", role: 'admin' }];
      const page = await studio(data);
      await go(page, 'auth', 'impersonation');
      await page.click(page.all('[data-id]').find(b => b.textContent.trim() === 'Impersonate'));
      assert.deepEqual(sent(page, 'impersonation/start'), [{ id, email: "o'hara@example.com" }]);
    }
    const login = await start(LOGIN({ studioUrl: '/_lyn/studio', devAccounts: [{ id: 5, name: 'A' }, { id: '5', name: 'B' }] }), '/_lyn/admin/api/', {}, () => ({ status: 403, body: { ok: false, error: 'Not here' } }));
    for (const b of login.all('.dev-acc')) await login.click(b);
    assert.deepEqual(sent(login, 'dev-login'), [{ id: 5 }, { id: '5' }]);
    assert.equal(login.text('#login-error'), 'Not here');
  },

  async roleAndGroupIdsComeBackAsTheyWere() {
    for (const [role, group] of [[3, 4], ['r-3', 'g"4']]) {
      const data = one();
      data.admin.rbac.roles[0].id = role;
      data.admin.rbac.groups[0].id = group;
      data.admin.rbac.groups[0].roleIds = [role];
      const page = await admin(data, (a, call) => call.method === 'GET' || !a.startsWith('rbac/') ? null
        : { body: { ok: true, deleted: true, role: { ...data.admin.rbac.roles[0] }, group: { ...data.admin.rbac.groups[0] } } });
      await go(page, 'rbac', 'roles');
      await page.click('.role-pill');
      await page.click(page.button('Save Role & Permissions'));
      await page.click(page.button('Delete Role'));
      await page.click(page.button('Confirm Delete'));
      const [saved, gone] = sent(page, 'rbac/roles');
      assert.deepEqual([saved.id, saved.permissions, gone], [role, ['cards.print', 'cards.view'], { id: role }]);
      await go(page, 'rbac', 'groups');
      await page.click(page.button('Save User Group'));
      await page.click(page.button('Delete Group'));
      await page.click(page.button('Confirm Delete'));
      const [g, goneGroup] = sent(page, 'rbac/groups');
      assert.deepEqual([g.id, g.roleIds, g.memberIds, goneGroup], [group, [role], ['2'], { id: group }]);
    }
  },

  // The list of users ends after 200: saving a group must not put out the members it doesn't show
  async membersWhoAreNotListedStay() {
    const data = one();
    data.admin.rbac.groups[0].memberIds = ['2', '900', 901];
    data.admin.rbac.groups[0].memberCount = 3;
    const page = await admin(data, (a, call) => a === 'rbac/groups' ? { body: { ok: true, group: data.admin.rbac.groups[0] } } : null);
    await go(page, 'rbac', 'groups');
    assert.ok(page.text('#admin-main').includes("2 more members of this group aren't in this list"), page.text('#admin-main').slice(-900));
    await page.click(page.all('[name="group_member"]').find(c => c.value === '2')); // (the click of a test doesn't tick a box)
    page.all('[name="group_member"]').find(c => c.value === '2').checked = false;
    page.all('[name="group_member"]').find(c => c.value === '3').checked = true;
    await page.click(page.button('Save User Group'));
    assert.deepEqual(sent(page, 'rbac/groups')[0].memberIds, ['3', '900', 901]);
  },

  async bigNumbersKeepTheirDigits() {
    const data = one();
    const item = data.admin.schema.items.find(i => i.title === 'Save a card');
    item.confirm = null;
    item.params[1].required = true;
    item.params.push({ ...item.params[1], name: 'été', label: 'Summer', valueType: 'int', required: true }, { ...item.params[1], name: 'èté', label: 'Winter', valueType: 'int', required: true });
    item.kind = 'admin_rpc';
    const page = await admin(data, (a, call) => a === 'invoke' ? { body: '{"ok":true,"status":200,"durationMs":1,"result":{"id":9007199254740993,"small":12,"half":1.5}}' } : null);
    await go(page, 'cards', 'item:' + item.id);
    await page.type('[name="title"]', '__n:5');
    await page.type('[name="copies"]', '9007199254740993');
    await page.type('[name="été"]', '-12');
    await page.type('[name="èté"]', 'twelve');
    await page.click('#group-cards button[type="submit"]');
    const body = page.calls.find(c => c.url.endsWith('/api/invoke')).body;
    assert.ok(body.includes('"copies":9007199254740993'), body);
    assert.deepEqual([JSON.parse(body).args['été'], JSON.parse(body).args['èté'], JSON.parse(body).args.title], [-12, 'twelve', '__n:5'], 'two fields never share an element; what is no number is the server\'s to refuse');
    // A number that is left out, or that the browser couldn't read, is not 0
    for (const bad of ['', 'half']) {
      const field = page.find('[name="copies"]');
      await page.type(field, '');
      field.validity = { badInput: bad !== '' };
      await page.click('#group-cards button[type="submit"]');
      assert.equal(sent(page, 'invoke').length, 1, 'nothing is sent');
      assert.ok(page.text('#group-cards').includes(bad === '' ? 'Copies is required' : 'Copies is not a number'), page.text('#group-cards').slice(0, 400));
    }
    await page.type('[name="copies"]', '1');
    await page.click('#group-cards button[type="submit"]');
    assert.ok(page.text('#group-cards').includes('9007199254740993') && page.text('#group-cards').includes('1.5'), page.text('#group-cards'));
  },

  async pagesOfATable() {
    const data = one();
    const page = await studio(data, a => {
      if (!a.startsWith('db/rows')) return null;
      const at = Number(new URLSearchParams(a.split('?')[1]).get('page'));
      return { body: { ...data.studio['db/rows?table=users&page=1'], items: [{ id: at, name: 'Row ' + at }], total: 60, page: at, lastPage: 3 } };
    });
    await go(page, 'db', "table:o'brien & \"co\"");
    assert.ok(page.text('#studio-main').includes('Page 1 of 3') && page.button('Previous').disabled);
    await page.click(page.button('Next'));
    await page.click(page.button('Next'));
    assert.ok(page.text('#studio-main').includes('Row 3') && page.button('Next').disabled, page.text('#studio-main'));
    await page.click(page.button('Previous'));
    assert.ok(page.text('#studio-main').includes('Row 2'));
    assert.ok(page.calls.filter(c => c.url.includes('db/rows')).every(c => c.url.includes("table=o'brien%20%26%20%22co%22")), 'the name of the table arrives whole');
  },

  async aDatabaseThatFailsIsNotNoDatabase() {
    const none = one();
    none.studio['db/tables'] = { connected: false, tables: [] };
    let page = await studio(none);
    await go(page, 'db', 'tables');
    assert.ok(page.text('#studio-main').includes('No database connected'));
    page = await studio(one(), a => a === 'db/tables' ? { status: 500, body: { error: 'near "-": syntax error' } } : null);
    await go(page, 'db', 'tables');
    assert.ok(page.text('#studio-main').includes('syntax error') && !page.text('#studio-main').includes('No database connected'));
    const some = one();
    some.studio['db/tables'].tables = [{ name: 'order-items', rows: null, columns: [], error: 'no such module' }, { name: 'plain', rows: 0, columns: [] }];
    page = await studio(some);
    await go(page, 'db', 'tables');
    assert.ok(page.text('#studio-main').includes('no such module') && page.text('#studio-main').includes('plain'));
  },

  // --------------------------------------------------------------------------------------------- other people's text
  async markdownEnds() {
    const page = await studio();
    const show = md => { page.window.md = md; return page.window.document.createElement && require('node:vm').runInContext('renderMarkdown(md)', page.window, { timeout: 2000 }); };
    const texts = ['| Prop | Type', '|x|\n|y|', '  ## Usage', ' # Hi', '#', '####### seven', '|', '||', '>', '> ', '- ', '-', '```', '```js\nx', '* ', '*', '`', '**', '[a](b)', '\u0000', '| a |\n| - |', '#nospace\n|', '\t# x', '   ', ''];
    for (const a of texts) {
      show(a);
      for (const b of texts) show(a + '\n' + b);
    }
    assert.match(show('  ## Usage'), /<h2>Usage<\/h2>/);
    assert.match(show('|x|\n|y|'), /\|x\|/);
    assert.match(show('| a | b |\n|---|---|\n| 1 | 2 |'), /<table>.*<td>2<\/td>/);
    assert.match(show('one\ntwo\n\n- x\n- y\n\n> z'), /<p>one two<\/p><ul><li>x<\/li><li>y<\/li><\/ul><blockquote>z<\/blockquote>/);
    assert.match(show('[ok](https://e.example/a) [no](javascript:alert(1))'), /<a href="https:\/\/e\.example\/a"[^>]*>ok<\/a> \[no\]\(javascript/);
    assert.ok(!show('<img src=x onerror=boom()> `<b>` [<i>](https://e.example/"onclick="x)').match(/<img|<b>|<i>|onclick="/));
    // Long lines without an end: no pattern may take a time that grows faster than the text
    for (const long of ['*', '`', '[', '| ', '# ', '**a', '[a](', '/*', "'", '"', '#[', '<', '$'].map(x => x.repeat(30000))) {
      show(long);
      show('```\n' + long + '\n```');
    }
  },

  async linksAreOnlyWebLinks() {
    for (const bad of ['javascript:alert(1)', ' javascript:alert(1)', 'JAVASCRIPT:alert(1)', 'data:text/html,<script>1</script>', '//evil.example', 'vbscript:x', 5, { a: 1 }]) {
      const data = one();
      const list = data.studio['ui/remote?repo=lynjsx/php-components&branch=main'];
      Object.assign(list.items[0], { website: bad, imageUrl: bad });
      const page = await studio(data);
      await go(page, 'ui', 'remote');
      await page.click(page.button('Docs', '#rem-list'));
      assert.ok(page.text('#rem-list').includes('By Jane Dev'), 'the name stays');
      assert.ok(!page.all('a').some(a => a.textContent === 'Jane Dev') && !page.find('#rem-list img'), JSON.stringify(bad));
    }
    const page = await studio();
    await go(page, 'ui', 'remote');
    assert.equal(page.all('#rem-list a').find(a => a.textContent === 'Jane Dev').href, 'https://janedev.example');
    for (const [url, shown] of [['/_lyn/studio', true], ['https://studio.example', true], ['javascript:alert(1)', false], ['//evil.example', false], ['/\\evil.example', false], [null, false]]) {
      const data = one();
      data.admin.schema.studioUrl = url;
      const console_ = await admin(data);
      assert.equal(!console_.find('#tb-studio').hidden, shown, 'admin: ' + url);
      const login = await start(LOGIN({ studioUrl: url, devAccounts: [] }), '', {});
      assert.equal(login.all('a').some(a => a.textContent.trim() === 'Studio'), shown, 'sign-in: ' + url);
    }
  },

  // A page's path is a link of Studio's own site or none
  async pathsAreLinksHere() {
    const data = one();
    const like = data.studio.routes.pages[0];
    data.studio.routes.pages = ['/shop', 'javascript:alert(1)', '//evil.example', '/\\evil.example', '', 5].map(path => ({ ...like, path }));
    const page = await studio(data);
    await go(page, 'routes', 'pages');
    assert.deepEqual(page.all('#studio-main a').map(a => a.getAttribute('href')), ['/shop']);
    assert.ok(page.text('#studio-main').includes('javascript:alert(1)'), 'it is still shown');
  },

  // Names that every object has: a group or category of permissions may be called that
  async namesOfAnObject() {
    const names = ['constructor', '__proto__', 'toString', 'hasOwnProperty'];
    const data = one();
    const like = data.admin.rbac.permissions[0];
    data.admin.rbac.permissions = names.map(n => ({ ...like, key: 'key.' + n, label: 'Label ' + n, category: n }));
    const group = data.admin.schema.groups[0];
    data.admin.schema.groups.push(...names.map(n => ({ ...group, name: n, slug: n })));
    data.admin.schema.items.push(...names.map(n => ({ ...data.admin.schema.items.find(i => i.title === 'Save a card'), id: n, group: n, groupSlug: n, title: 'Item ' + n })));
    const page = await admin(data);
    for (const sub of ['roles', 'permissions']) {
      await go(page, 'rbac', sub);
      for (const n of names) assert.ok(page.text('#admin-main').includes('Label ' + n), `${sub}: ${n}: ${page.text('#admin-main').slice(0, 300)}`);
    }
    for (const n of names) {
      await go(page, n);
      assert.ok(page.text('#admin-main').includes('Item ' + n), n + ': ' + page.text('#admin-main').slice(0, 300));
    }
  },

  async aDemoRunsSomeonesCode() {
    const frame = page => page.find('#rem-preview iframe');
    // The framework's own library: shown at once, in a frame that can't touch Studio
    const page = await studio();
    await go(page, 'ui', 'remote');
    await page.click(page.button('Demo', '#rem-list'));
    assert.ok(frame(page), 'the default library\'s demo');
    assert.equal(frame(page).getAttribute('sandbox'), 'allow-scripts', 'never with allow-same-origin: that would be this page\'s own rights');
    // Someone else's: the page says what it does, and waits
    await page.type('#rem-repo', 'mallory/things');
    await page.click(page.button('Refresh', '#studio-main'));
    await page.click(page.button('Demo', '#rem-list'));
    assert.ok(!frame(page), 'nothing of it runs yet');
    assert.match(page.text('#rem-preview'), /runs code from mallory\/things/);
    assert.ok(page.text('#rem-preview').includes('function Demo'), 'its source can be read first');
    assert.ok(!page.calls.some(c => c.url.includes('ui/remote/demo')));
    await page.click(page.button('Run the demo'));
    assert.equal(frame(page).getAttribute('sandbox'), 'allow-scripts');
    assert.match(frame(page).src, /repo=mallory%2Fthings&branch=a1b2c3d4/, 'at the commit that was listed');
    // The answer was for that repository only
    await page.type('#rem-repo', 'someone/else');
    await page.click(page.button('Refresh', '#studio-main'));
    await page.click(page.button('Demo', '#rem-list'));
    assert.ok(!frame(page) && /runs code from someone\/else/.test(page.text('#rem-preview')));
    // Another branch of the own library is anybody's pull request
    const own = await studio();
    await go(own, 'ui', 'remote');
    await own.type('#rem-branch', 'refs/pull/7/head');
    await own.click(own.button('Refresh', '#studio-main'));
    await own.click(own.button('Demo', '#rem-list'));
    assert.ok(!frame(own));
  },

  async nothingInAnAnswerIsHtml() {
    const seen = await hostile('studio', {
      overview: [['overview', 'summary'], ['overview', 'env']], cache: [['overview', 'cache']],
      routes: [['routes', 'pages'], ['routes', 'endpoints'], ['routes', 'rpc'], ['routes', 'playground']], services: [['routes', 'services']],
      graph: [['graph', null]], impersonation: [['auth', 'impersonation']], middlewares: [['auth', 'matrix'], ['auth', 'global'], ['auth', 'builtin']],
      'db/tables': [['db', 'tables'], ['db', 'sql']], 'db/rows': [['db', 'table:users']], migrations: [['db', 'migrations']], queue: [['db', 'queue']],
      'ui/catalog': [['ui', 'catalog'], ['ui', 'crud'], ['ui', 'export'], ['ui', 'install']], 'ui/remote': [['ui', 'remote']], 'ui/remote/preview': [['ui', 'remote']],
      profiler: [['profiler', 'all']],
    }) + await hostile('admin', {
      schema: [['overview', null], ['cards', null], ['reports', null], ['maintenance', null], ['docs', 'discovery']],
      rbac: [['rbac', 'roles'], ['rbac', 'groups'], ['rbac', 'permissions'], ['rbac', 'inspect']], 'rbac/inspect': [['rbac', 'inspect']],
    });
    assert.ok(seen > 200, `only ${seen} views were looked at`);
  },

  async valuesInACellAreText() {
    const HOSTILE = `<img src=x onerror=boom()>`;
    const data = one();
    const item = data.admin.schema.items.find(i => i.title === 'All cards');
    for (const type of ['table', 'log', 'chart', 'stats', 'detail']) {
      for (const result of [
        { items: [{ label: HOSTILE, value: 5, color: 'red;background-image:url(//evil.example/?x)' }, null, 'text', { label: 'b', value: HOSTILE, color: '#0f0' }] },
        [HOSTILE, 1, null], [null, { a: 1 }], { a: HOSTILE, b: [{ c: HOSTILE }, null], d: null, e: {} }, HOSTILE, null, [], {}, 12,
      ]) {
        item.type = type;
        const page = await admin(data, a => a.startsWith('/api/cards') ? { body: JSON.stringify(result) } : null);
        await go(page, 'cards');
        const where = `${type} ${JSON.stringify(result)}`;
        assert.ok(!page.find('#admin-main img'), where);
        assert.ok(!page.all('#admin-main [style]').some(el => /url\(/.test(el.getAttribute('style'))), where + ': a colour is only a colour');
        assert.ok(!page.text('#group-cards').includes('Loading All cards'), where + ' stays at Loading');
      }
    }
  },

  // --------------------------------------------------------------------------------------------- the sign-in pages
  async signingIn() {
    const html = LOGIN({ studioUrl: null, devAccounts: [] });
    let answer = { status: 401, body: { ok: false, error: 'Wrong password' } };
    const page = await start(html, '/_lyn/admin/api/', {}, () => answer);
    assert.equal(page.find('#admin-login-form').method.toLowerCase(), 'post', 'without its script the form must not put the password in the address');
    await page.type('#admin-email', ' ada@example.com ');
    await page.type('#admin-password', ' pässword ');
    await page.click('#login-submit');
    assert.deepEqual(sent(page, 'login'), [{ email: 'ada@example.com', password: ' pässword ' }]);
    assert.equal(page.text('#login-error'), 'Wrong password');
    assert.equal(page.window.location.href, '');
    answer = { status: 502, body: '<html>' };
    await page.click('#login-submit');
    assert.equal(page.text('#login-error'), 'Sign-in failed (HTTP 502)');
    answer = { body: { ok: true, user: {} } };
    await page.click('#login-submit');
    assert.equal(page.window.location.href, '/_lyn/admin');

    // At a name of the developer's own, the page says where the sign-in without a password works
    for (const [data, shown] of [[{ openAtLocalhost: true }, true], [{}, false], [{ openAtLocalhost: false }, false], [{ openAtLocalhost: 'yes' }, false]]) {
      const page = await start(LOGIN({ studioUrl: null, devAccounts: [], ...data }), '', {});
      assert.equal(page.text('body').includes('Open this page at localhost to sign in without a password.'), shown, JSON.stringify(data));
    }

    const refused = await start(FORBIDDEN, '/_lyn/admin/api/', {}, () => answer);
    answer = { status: 500, body: '' };
    await refused.click('#switch-account');
    assert.equal(refused.window.location.href, '', 'still signed in');
    assert.match(refused.text('#switch-account'), /Not signed out/);
    answer = { body: { ok: true } };
    await refused.click('#switch-account');
    assert.equal(refused.window.location.href, '/_lyn/admin');
  },
};
const page_ = { down: false };
const more = activity.cases({ answers, one, studio, go, sent, hostile });
Object.assign(cases, more, access.cases({ one, start, studio, admin, go, sent, STUDIO_VIEWS, adminViews, LOGIN, FORBIDDEN }));

(async () => {
  let failed = false;
  for (const [name, run] of Object.entries(cases)) {
    if (only && !(only === 'activity' ? name in more : name.toLowerCase().includes(only.toLowerCase()))) continue;
    const from = Date.now();
    let message = '';
    try { await run(); } catch (e) { failed = true; message = (e && e.message) || String(e); if (process.env.TRACE) message += '\n' + e.stack; }
    process.stdout.write(JSON.stringify({ name, ok: message === '', message, ms: Date.now() - from }) + '\n');
  }
  process.exit(failed ? 1 : 0);
})();
