// A smoke test of the shared pages (src/Dev/ui) for every Lyn port: opens each view of Studio and the Admin Console that
// `features` allows, over what the port's own server answered, and says what is wrong: a script error, an action the
// contract doesn't have, one that wasn't answered, an error or nothing where a view should be, and `undefined`, `null`,
// `NaN` or `[object Object]` where a person reads. (A name that an answer lacks is mostly shown as nothing: comparing the
// answers with the contract's shapes finds that.) It clicks nothing that changes something. Needs dom.js beside it,
// and no package. docs/studio-api.md says how a port uses it.
//
//   node smoke.js answers.json [folder of the five pages]     # one line for each problem, and exit code 1 if there is one
//   const { smoke } = require('./smoke.js'); const { problems, views } = await smoke(answers, { dir });
//
// answers: {studio: {"<action>": answer}, admin: {"<action>": answer}}, or one of the two. An action is written as the
// page asks for it, without the API's prefix: "overview", "db/rows?table=users", "mail/message?id=7".
//   - Of what is opened by an id or name (a table, a mail, a run, a trace, a file, a user), every one with an answer is
//     opened, and at least one is needed when the list has any.
//   - Panels of the Admin Console that load by themselves get an empty list, or what is given for them:
//     admin["/api/cards"] for an endpoint, admin["invoke?id=<item id>"] for any other.
'use strict';
const fs = require('node:fs');
const path = require('node:path');

// The actions a page may ask for, and the features that need them (none: always there)
const ACTIONS = {
  studio: {
    overview: [], routes: ['routes.pages', 'routes.endpoints', 'routes.rpc', 'routes.services', 'routes.playground'], services: ['routes.services'], graph: ['graph'],
    impersonation: ['auth.impersonation'], middlewares: ['auth.matrix', 'auth.global', 'auth.builtin'], cache: ['overview.cache'],
    'db/connections': ['db.connections'], 'db/tables': ['db.tables'], 'db/rows': ['db.tables'], migrations: ['db.migrations'], queue: ['db.queue'],
    live: ['activity.live'], schedules: ['activity.schedules'], mail: ['activity.mail'], 'mail/message': ['activity.mail'],
    workflows: ['activity.workflows'], 'workflows/run': ['activity.workflows'], traces: ['activity.traces'], 'traces/trace': ['activity.traces'],
    'ui/catalog': ['ui.catalog', 'ui.remote', 'ui.crud', 'ui.export', 'ui.install'], 'ui/remote': ['ui.remote'], 'ui/remote/preview': ['ui.remote'],
    profiler: ['profiler'], diagnostics: ['diagnostics', 'diagnostics.files'],
  },
  admin: { schema: [], docs: ['docs'], rbac: ['rbac'], 'rbac/inspect': ['rbac'], invoke: [] },
};
// What says which one is asked for: an answer about another table or mail is no answer
const WHICH = ['table', 'id', 'file', 'userId'];
// The texts each section can show
const TEXTS = {
  studio: {
    'overview.env': ['envEmpty'], 'overview.cache': ['cacheEmpty'], 'routes.services': ['servicesEmpty'], 'routes.playground': ['rpcPlaceholder'], 'auth.global': ['middlewareEmpty'],
    'auth.impersonation': ['accountsEmpty'], 'db.tables': ['dbNotConnected'], 'db.queue': ['queueEmpty', 'queueProgressEmpty'], 'activity.live': ['liveEmpty', 'liveEventsEmpty'],
    'activity.schedules': ['schedulesEmpty', 'schedulesNote'], 'activity.mail': ['mailEmpty'], 'activity.workflows': ['workflowsEmpty'], 'activity.traces': ['tracesEmpty'],
    'ui.crud': ['crudAuthLabel'], 'ui.install': ['bundlePlaceholder'],
  },
  admin: { groups: ['emptyTitle', 'emptyIntro', 'emptyCode', 'discoveryAttribute', 'discoveryRegistered'], docs: ['groupSnippet'], rbac: ['permissionAttr', 'rbacDbWarn', 'rbacNoPermissions'] },
};
const FEATURES = [...new Set(Object.values(ACTIONS.studio).flat()), 'overview.summary', 'overview.env', 'db.sql'];
const ODD = /\bundefined\b|\bNaN\b|\[object \w+\]|\bInvalid Date\b|\bnull\b/;
const list = v => Array.isArray(v) ? v : [];
// An API's error and nothing else: the answers about Live Hub, a mail or a run may have an `error` among the rest
const isError = a => typeof a?.error === 'string' && Object.keys(a).every(k => ['ok', 'status', 'error', 'durationMs'].includes(k));
const squeeze = s => String(s).replace(/\s+/g, ' ').trim();

// Every text in an answer, and every name
function* texts(value) {
  if (typeof value === 'string') yield value;
  else if (value && typeof value === 'object') for (const [k, v] of Object.entries(value)) { yield k; yield* texts(v); }
}

// The answer to `asked` ("db/rows?table=users&page=1"): of the same action, about the same thing, with the most
// parameters alike. undefined: there is none
function find(answers, asked) {
  if (asked in answers) return answers[asked];
  const read = key => { const at = key.indexOf('?'); return [at < 0 ? key : key.slice(0, at), new URLSearchParams(at < 0 ? '' : key.slice(at + 1))]; };
  const [action, wanted] = read(asked);
  let best, most = -1;
  for (const [key, answer] of Object.entries(answers)) {
    const [name, has] = read(key);
    if (name !== action || WHICH.some(w => wanted.get(w) !== has.get(w))) continue;
    const alike = [...has].filter(([k, v]) => wanted.get(k) === v).length;
    if (alike > most) [best, most] = [answer, alike];
  }
  return best;
}
// The ids (tables, files...) an action was answered for
const answered = (answers, action, which) => Object.keys(answers).filter(k => k.startsWith(action + '?')).map(k => new URLSearchParams(k.slice(action.length + 1)).get(which)).filter(v => v !== null);

async function smoke(answers, { dir = path.join(__dirname, '../../src/Dev/ui'), open = require('./dom.js').open } = {}) {
  const problems = [];
  let views = 0;
  const file = name => fs.readFileSync(path.join(dir, name), 'utf8');

  // Opens one of the two pages. `at` is the view that is open, for what goes wrong in it
  async function start(side, html, prefix) {
    const given = answers[side];
    const says = text => { const line = `${side} ${state.at}: ${text}`; if (!problems.includes(line)) problems.push(line); };
    const state = { at: 'the page', read: [], says };
    const listed = side === 'studio' ? (given.overview || {}).features : (given.schema || {}).features;
    const unlisted = action => Array.isArray(listed) && ACTIONS[side][action].length > 0 && !ACTIONS[side][action].some(f => listed.includes(f));
    state.page = open(html, {
      fetch: async (url, call) => {
        if (!url.startsWith(prefix)) { // a panel's own endpoint or server function
          const answer = given[url] ?? given[url.split('?')[0]] ?? (url === (given.schema || {}).rpcPath ? { result: [] } : []);
          state.read.push(answer);
          return { body: answer };
        }
        let asked = url.slice(prefix.length);
        const action = asked.split('?')[0];
        if (!Object.hasOwn(ACTIONS[side], action)) {
          says(`asks for ${action}, which isn't an action that only reads`);
          return { status: 404, body: { error: 'Unknown' } };
        }
        if (action === 'invoke') asked = 'invoke?' + new URLSearchParams({ id: JSON.parse(call.body).id });
        const answer = find(given, asked) ?? (action === 'invoke' ? { ok: true, status: 200, result: [], durationMs: 1 } : undefined);
        if (answer === undefined) {
          if (!unlisted(action)) says(`there is no answer for ${decodeURIComponent(asked)}`);
          return { status: 404, body: { error: 'Unknown' } };
        }
        if (isError(answer)) says(`the answer for ${decodeURIComponent(asked)} is an error: ${answer.error.slice(0, 200)}`);
        state.read.push(answer);
        return { body: answer };
      },
    });
    await settle(state);
    return state;
  }

  async function settle({ page, says }) {
    try { await page.idle(); } catch (e) { says(`a script error: ${(e && e.message) || e}`); page.errors.length = 0; }
  }

  // Whether a text is in what the server sent, so it isn't the page's: a mail about "null", JSON kept as a text, and
  // the HTML that the port wrote
  function explained(state, text, word) {
    const same = s => { const own = squeeze(s); return own === text || (own !== word && own !== '' && text.includes(own)) || own.includes(text); };
    const box = state.page.document.createElement('div');
    for (const answer of state.read) {
      for (const s of texts(answer)) {
        if (!s.includes(word)) continue;
        if (same(s)) return true;
        if (s.includes('<') || s.includes('&')) { box.innerHTML = s; if (same(box.textContent)) return true; }
      }
    }
    return false;
  }

  function look(state, main) {
    const { page, says } = state;
    views++;
    const check = (text, where) => {
      const m = ODD.exec(text);
      if (m && !explained(state, text, m[0])) says(`says "${m[0]}" ${where}: ${text.slice(0, 120)}`);
      if (/\{\{\w+(:[^}]*)?\}\}/.test(text)) says(`has a token that nothing filled in: ${text.slice(0, 120)}`);
    };
    const read = (el, inPre) => {
      if (['script', 'style'].includes(el.localName)) return;
      for (const name of ['title', 'aria-label', 'placeholder', 'value', 'href', 'src', 'alt', 'data-id', 'data-t']) {
        if (el.getAttribute(name)) check(squeeze(el.getAttribute(name)), `in the ${name} of a <${el.localName}>`);
      }
      const pre = inPre || ['pre', 'textarea'].includes(el.localName);
      for (const child of el.childNodes) {
        if (child.localName) read(child, pre);
        else if (typeof child.data === 'string' && child.nodeType !== 8) {
          // JSON has its own null, and so has code
          const text = squeeze(pre ? child.data.replace(/\bnull\b/g, '') : child.data.replace(/([:,[]\s*)null(?=\s*[,\]}])/g, '$1'));
          if (text) check(text, 'where a person reads');
        }
      }
    };
    read(page.document.body, false);
    const box = page.find(main);
    if (page.text(main) === '') says('is empty');
    for (const alert of page.all(`${main} [role="alert"]`)) {
      const text = squeeze(alert.textContent);
      if (text && !explained(state, text, text)) says(`shows an error: ${text.slice(0, 200)}`);
    }
    if (!box.children.length) says('has nothing in it');
  }

  async function visit(state, main, at, code) {
    state.at = at;
    try { state.page.run(code); } catch (e) { state.says(`a script error: ${e.message}`); }
    await settle(state);
    look(state, main);
  }

  function wantTexts(state, side, features, have) {
    for (const [feature, keys] of Object.entries(TEXTS[side])) {
      if (features && !features.includes(feature)) continue;
      for (const key of keys) if (typeof (have || {})[key] !== 'string' || have[key].trim() === '') state.says(`text.${key} is missing`);
    }
  }

  if (answers.studio) {
    const given = answers.studio;
    const main = '#studio-main';
    const state = await start('studio', file('studio.html').split('__STUDIO_GRAPH_JS__').join(file('studio-graph.js')), '/_lyn/studio/api/');
    const all = (given.overview || {}).features;
    const features = Array.isArray(all) ? all : FEATURES;
    for (const f of features) if (!FEATURES.includes(f)) state.says(`features has "${f}", which is no section of the page`);
    wantTexts(state, 'studio', features, (given.overview || {}).text);
    const go = (tab, sub) => visit(state, main, sub === null ? tab : `${tab}/${sub}`, `switchTab(${JSON.stringify(tab)}, ${JSON.stringify(sub)})`);
    // Each one that has an answer; one at least when the list has any
    const each = async (tab, kind, action, which, ids) => {
      const some = answered(given, action, which);
      for (const id of some.length ? some : ids.slice(0, 1)) await go(tab, `${kind}:${id}`);
    };
    const rows = (action, field) => list((find(given, action) || {})[field]);
    for (const f of features.filter(f => FEATURES.includes(f) && f !== 'db.connections')) {
      const [tab, sub = null] = f.split('.');
      await go(tab, sub);
      if (sub !== null && state.page.run('activeTab + "/" + activeSub') !== `${tab}/${sub}` && f !== 'diagnostics.files') state.says('another section opened');
      if (f === 'graph') {
        for (const id of state.page.all('.lg-item').map(b => b.dataset.id)) {
          state.at = `graph, ${id}`;
          const button = state.page.all('.lg-item').find(b => b.dataset.id === id);
          if (!button) { state.says('is gone from the list after another one was opened'); continue; }
          button.click();
          await settle(state);
          look(state, main);
          state.page.all('.lg-item').find(b => b.dataset.id === id)?.click(); // closed again
        }
      }
      if (f === 'auth.matrix') for (const filter of ['protected', 'public', 'page', 'endpoint', 'rpc', 'all']) await visit(state, main, `${tab}/${sub}, ${filter}`, `setMwFilter('${filter}')`);
      if (f === 'db.tables') await each(tab, 'table', 'db/rows', 'table', rows('db/tables', 'tables').map(t => t.name));
      if (f === 'activity.mail') await each(tab, 'mail', 'mail/message', 'id', rows('mail', 'messages').map(m => m.id));
      if (f === 'activity.workflows') await each(tab, 'run', 'workflows/run', 'id', rows('workflows', 'runs').map(r => r.id));
      if (f === 'activity.traces') await each(tab, 'trace', 'traces/trace', 'id', rows('traces', 'traces').map(t => t.id));
      if (f === 'ui.remote') {
        const files = answered(given, 'ui/remote/preview', 'file');
        const items = list(state.page.run('listed()').items);
        for (const [at, item] of items.entries()) {
          for (const section of ['file', 'demo', 'docs', 'faq']) {
            if (!item[section] || (files.length ? !files.includes(item[section]) : at > 0 || section !== 'file')) continue;
            await visit(state, main, `${tab}/${sub}, ${section} of ${item.name}`, `inspectRemoteComponent(${at}, '${section}')`);
          }
        }
      }
      if (f === 'profiler') {
        for (const filter of ['sql', 'errors', 'rpc']) await go(tab, filter);
        for (const entry of rows('profiler', 'entries')) await go(tab, 'req:' + entry.id);
      }
      if (f === 'diagnostics.files') for (const row of rows('diagnostics', 'checked').slice(0, 5)) await go(tab, 'file:' + row.file);
    }
    if (!views) state.says('features has no section to open');
    state.page.close();
  }

  if (answers.admin) {
    const given = answers.admin;
    const main = '#admin-main';
    const prefix = (given.schema || {}).prefix || '/_lyn/admin';
    const html = file('admin.html').split('__BASE_JSON__').join(JSON.stringify(prefix)).split('__ADMIN_TITLE__').join('Admin').split('__ADMIN_PREFIX__').join(prefix);
    const state = await start('admin', html, prefix + '/api/');
    const schema = given.schema || {};
    const has = f => !Array.isArray(schema.features) || schema.features.includes(f);
    wantTexts(state, 'admin', schema.features, schema.text);
    const go = (tab, sub) => visit(state, main, sub === null ? tab : `${tab}/${sub}`, `switchTab(${JSON.stringify(tab)}, ${JSON.stringify(sub)})`);
    look(state, main);
    await go('overview', null);
    for (const type of [...new Set(list(schema.items).map(i => i.type))]) await go('overview', 'type:' + type);
    for (const group of list(schema.groups)) {
      await go(group.slug, null);
      if (has('docs')) await visit(state, main, `${group.slug}, its docs`, `toggleGroupDocs(${JSON.stringify(group.slug)})`);
    }
    for (const item of list(schema.items)) await visit(state, main, `the panel ${item.id}`, `openItem(${JSON.stringify(item.id)})`);
    if (has('rbac')) {
      for (const sub of ['roles', 'groups', 'permissions', 'inspect']) await go('rbac', sub);
      for (const id of answered(given, 'rbac/inspect', 'userId')) {
        await visit(state, main, `rbac/inspect of ${id}`, `rbacInspectUserId = ${JSON.stringify(id)}; document.getElementById('inspect-user').value = ${JSON.stringify(id)}; rbacInspect()`);
      }
    }
    if (has('docs')) {
      if (!list((given.docs || {}).sections).length) state.says('docs has no sections');
      for (const section of list((given.docs || {}).sections)) await go('docs', section.id);
    }
    state.page.close();
  }
  if (!answers.studio && !answers.admin) problems.push('the answers are {studio: {"<action>": answer}, admin: {...}}: neither is there');
  return { problems, views };
}

module.exports = { smoke, ACTIONS, TEXTS, FEATURES };

if (require.main === module) {
  const [answersFile, dir] = process.argv.slice(2);
  if (!answersFile) {
    console.error('Usage: node smoke.js answers.json [folder of the five pages]');
    process.exit(2);
  }
  const run = async () => smoke(JSON.parse(fs.readFileSync(answersFile, 'utf8')), {
    ...(dir ? { dir } : {}), open: require(process.env.LYN_TEST_DOM || './dom.js').open,
  });
  run().then(({ problems, views }) => {
    for (const problem of problems) console.log(problem);
    console.log(problems.length ? `${problems.length} problem(s) in ${views} views` : `${views} views, nothing wrong`);
    process.exit(problems.length ? 1 : 0);
  }, e => { console.error(e); process.exit(2); });
}
