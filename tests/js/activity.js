// The cases for Studio's Activity tab, for an app with several database connections and for the checked files.
// pages.js runs them in the small DOM of dom.js, which every port can do without a package, and then
//
//   LYN_TEST_DOM=./jsdom.js node tests/js/pages.js <folder of the pages> <answers.json> activity
//
// runs them again with a browser's own rules for HTML.
'use strict';
const assert = require('node:assert/strict');

const NOW = 1798000000;
// Answers as docs/studio-api.md describes them, for what the port that runs this doesn't have
const MORE = {
  workflows: { scope: 'shared', runs: [
    { id: 'run-1', name: 'onboarding', status: 'sleeping', step: 'sleep:two-days', wakeAt: NOW + 5000, attempts: null, error: null, createdAt: NOW, updatedAt: NOW + 5 },
    { id: 7, name: 'invoice', status: 'failed', step: null, wakeAt: null, attempts: 3, error: 'The bank said no', createdAt: null, updatedAt: null },
    { id: 'run-3', name: 'shipping', status: 'waiting', step: 'parcel.sent', wakeAt: null, attempts: 1, error: null, createdAt: NOW, updatedAt: NOW },
  ] },
  'workflows/run?id=run-1': {
    id: 'run-1', name: 'onboarding', status: 'sleeping', step: 'sleep:two-days', wakeAt: NOW + 5000, attempts: null, error: null, createdAt: NOW, updatedAt: NOW + 5,
    input: '{"user":9007199254740993}', ordered: false, cut: true, steps: [
      { name: 'greet', kind: 'step', status: 'completed', attempts: 2, durationMs: 12.5, result: '{"sent":true}', error: null },
      { name: 'charge', kind: 'step', status: 'failed', attempts: null, durationMs: null, result: null, error: 'No card' },
      { name: 'two-days', kind: 'sleep', status: 'waiting', attempts: null, durationMs: null, result: null, error: null },
    ],
  },
  traces: { scope: 'process', traces: [
    { id: 'aa11', name: 'GET /orders', startedAt: NOW, durationMs: 40, spans: 3, errors: 1, partial: false },
    { id: 'bb22', name: 'job:mail', startedAt: NOW - 9, durationMs: 0, spans: 1, errors: 0, partial: true },
  ] },
  'traces/trace?id=aa11': { id: 'aa11', name: 'GET /orders', startedAt: NOW, durationMs: 40, partial: true, cut: true, spans: [
    { id: 's1', parentId: null, depth: 0, name: 'GET /orders', kind: 'server', offsetMs: 0, durationMs: 40, status: 'ok', error: null, attributes: { 'http.route': '/orders', 'http.status': 500 } },
    { id: 's2', parentId: 's1', depth: 1, name: 'SELECT orders', kind: 'client', offsetMs: 10, durationMs: 20, status: 'error', error: 'locked', attributes: {} },
    { id: 's3', parentId: 's2', depth: 30, name: 'deep', kind: 'internal', offsetMs: 39.9, durationMs: 0, status: 'ok', error: null, attributes: { list: [1, 'a'] } },
  ] },
};
const TEXTS = { workflowsEmpty: 'No workflow runs yet.', tracesEmpty: 'No traces yet.' };

// A clock that a test moves
function clock() {
  const timers = new Map();
  let id = 0, now = 0;
  return {
    globals: { setTimeout: (fn, ms = 0) => { timers.set(++id, { fn, at: now + ms }); return id; }, clearTimeout: i => { timers.delete(i); } },
    pass(ms) { now += ms; for (const [i, t] of [...timers]) if (t.at <= now) { timers.delete(i); t.fn(); } },
  };
}
// An answer that comes when the test says so
function held() {
  let give;
  const wait = new Promise(done => { give = done; });
  return { wait, give };
}

module.exports = { MORE, TEXTS, cases: ({ answers, one, studio, go, sent, hostile }) => {
  const main = page => page.text('#studio-main');
  const alert = page => page.find('#studio-main [role="alert"]');
  const said = page => page.text('#studio-main [role="status"]');
  const heading = page => page.text('#studio-main h1');
  const heads = (page, card) => [...cardOf(page, card).querySelectorAll('th')].map(th => th.textContent);
  const cardOf = (page, name) => { const c = page.all('#studio-main .card').find(c => c.querySelector('.card-head span')?.textContent === name); assert.ok(c, `a card "${name}": ${main(page).slice(0, 300)}`); return c; };
  const rows = (page, card) => [...cardOf(page, card).querySelectorAll('tbody tr')].map(tr => [...tr.children].map(td => td.textContent.replace(/\s+/g, ' ').trim()).join(' | '));
  const asked = (page, action) => page.calls.filter(c => c.url.split('?')[0].endsWith('/api/' + action));
  const mailId = answers.studio.mail.messages.find(m => m.transport === 'memory').id;
  const opened = m => 'mail/message?id=' + m;
  const SECTIONS = { live: 'Live Hub', schedules: 'Schedules', mail: 'Sent Mail', workflows: 'Workflows', traces: 'Traces' };
  // The app has two connections; `changed` may answer first
  const twoConnections = (data = one()) => {
    data.studio['db/connections'] = { default: 'default', connections: [{ name: 'default', driver: 'sqlite' }, { name: 'reports & "co"', driver: 'pgsql' }, { name: 'old', driver: null }] };
    return data;
  };
  const REPORTS = 'reports & "co"';
  const connectionOf = url => new URLSearchParams(url.split('?')[1] || '').get('connection');

  return {
    // ------------------------------------------------------------------------------------------- every section
    async activityWithData() {
      const page = await studio();
      const says = {
        live: ['orders', 'orders:{id}', 'pattern', 'job:17', 'finished', '"note":"</script>"'],
        schedules: ['clean-up', 'Old <files> go', '0 3 * * *', 'Asia/Tokyo', 'never', 'No space left', 'Invalid cron expression'],
        mail: ['Ann <ann@example.com>', 'Your order', 'memory', 'logged', 'failed', '(no subject)', '+ 2 more recipients', 'custom'],
        workflows: ['onboarding', 'run-1', 'until ', 'The bank said no', 'parcel.sent', '—'],
        traces: ['GET /orders', '40 ms', 'incomplete', 'bb22'],
      };
      for (const [sub, texts] of Object.entries(says)) {
        await go(page, 'activity', sub);
        assert.ok(heading(page).startsWith(SECTIONS[sub]), heading(page));
        assert.ok(!alert(page), main(page).slice(0, 200));
        for (const text of texts) assert.ok(main(page).includes(text), `${sub} shows ${text}: ${main(page)}`);
        assert.equal(page.all('#sidebar .active').map(b => b.textContent).join(), SECTIONS[sub]);
        assert.ok(!page.text('#sidebar').match(/\d/), 'no counts: the lists are cut');
      }
      assert.ok(asked(page, 'live').every(c => c.headers['X-Lyn-Studio'] === '1'), 'these are read with the header of Studio\'s page');
      assert.equal(asked(page, 'mail').length, 1, 'only the open section is asked for');
      page.find('.top-nav[data-tab="activity"]').click();
      await page.idle();
      assert.ok(heading(page).startsWith('Live Hub'), 'the tab opens with the Live Hub');
    },

    async activityWithNothing() {
      const data = one();
      data.studio.live = { ...data.studio.live, channels: [], events: [] };
      data.studio.schedules.tasks = [];
      data.studio.mail.messages = [];
      data.studio.workflows.runs = [];
      data.studio.traces.traces = [];
      Object.assign(data.studio.overview.text, { liveEmpty: 'No <b>channels</b>', liveEventsEmpty: 'No events', schedulesEmpty: 'No tasks', schedulesNote: 'Who runs <code>them</code>', mailEmpty: 'No mail' });
      const page = await studio(data);
      for (const [sub, text] of [['live', 'No channels'], ['live', 'No events'], ['schedules', 'No tasks'], ['schedules', 'Who runs them'], ['mail', 'No mail'], ['workflows', TEXTS.workflowsEmpty], ['traces', TEXTS.tracesEmpty]]) {
        await go(page, 'activity', sub);
        assert.ok(main(page).includes(text) && !alert(page), `${sub}: ${main(page)}`);
      }
      // Whatever is null is a dash, never "null", 0 or now
      await go(page, 'activity', 'live');
      assert.equal(page.find('#live-channel').value, '', 'no channel to suggest');
      const none = one();
      none.studio.live.events = [{ id: 1, channel: 'orders', event: null, payload: null, createdAt: null }];
      none.studio.schedules.tasks = [{ id: 'x', name: 'x', description: null, expression: '* * * * *', timezone: null, problem: null, nextRun: null, running: null, lastRun: null }];
      none.studio.mail.messages = [{ id: 1, sentAt: NOW, to: [], recipients: 0, subject: '', transport: 'none', status: 'failed', error: null }];
      none.studio[opened(1)] = { id: 1, sentAt: NOW, from: null, replyTo: null, to: [], cc: [], bcc: [], recipients: 0, subject: '', transport: 'none', status: 'failed', error: null, text: null, html: null, cut: false, headers: [], attachments: [] };
      none.studio.workflows.runs = [{ id: 1, name: 'w', status: 'running', step: null, wakeAt: null, attempts: null, error: null, createdAt: null, updatedAt: null }];
      none.studio['workflows/run?id=1'] = { ...none.studio.workflows.runs[0], input: null, ordered: true, cut: false, steps: [] };
      const empty = await studio(none);
      for (const sub of ['live', 'schedules', 'mail', 'mail:1', 'workflows', 'run:1']) {
        await go(empty, 'activity', sub);
        assert.ok(!/null|undefined|NaN|Invalid|1970/.test(main(empty)), `${sub}: ${main(empty)}`);
        assert.ok(!alert(empty), sub);
      }
      await go(empty, 'activity', 'live');
      assert.deepEqual(heads(empty, 'Recent events'), ['ID', 'Channel', 'Payload', 'Time'], 'no column for names when no event has one');
      await go(empty, 'activity', 'schedules');
      assert.equal(rows(empty, 'Scheduled tasks')[0], 'x | * * * * *local time | never | — | — | Run now');
      await go(empty, 'activity', 'mail:1');
      assert.deepEqual(empty.all('#studio-main .card-head').map(h => h.textContent), ['Mail'], 'only what the mail has');
      await go(empty, 'activity', 'run:1');
      assert.ok(main(empty).includes('No steps yet'));
    },

    async activityWithAnError() {
      for (const [sub, action, name] of [['live', 'live', 'Live Hub'], ['schedules', 'schedules', 'Schedules'], ['mail', 'mail', 'Sent Mail'], ['mail:' + mailId, 'mail/message', 'Sent Mail'],
        ['workflows', 'workflows', 'Workflows'], ['run:run-1', 'workflows/run', 'Workflows'], ['traces', 'traces', 'Traces'], ['trace:aa11', 'traces/trace', 'Traces']]) {
        for (const answer of [{ status: 500, body: { error: 'The <b>disk</b> is full' } }, { status: 502, body: '<html>' }, { body: '' }, null]) {
          let down = true;
          const page = await studio(one(), a => { if (!down || a.split('?')[0] !== action) return null; if (!answer) throw new TypeError('fetch failed'); return answer; });
          await go(page, 'activity', sub);
          assert.match(main(page), /The <b>disk<\/b> is full|HTTP 502|HTTP 200|No answer from the server/, sub);
          assert.ok(heading(page).startsWith(name), heading(page));
          assert.equal(page.all('#sidebar .nav').length, 5, 'the way to the other sections is there');
          down = false;
          await page.click(page.button('Try again'));
          assert.ok(!alert(page) && page.all('#studio-main .card').length > 0, `${sub}: ${main(page)}`);
          page.close();
        }
      }
    },

    async activityOfOneProcess() {
      const data = one();
      for (const action of ['live', 'schedules', 'mail', 'workflows', 'traces']) data.studio[action].scope = 'process';
      const page = await studio(data);
      for (const sub of Object.keys(SECTIONS)) {
        await go(page, 'activity', sub);
        assert.ok(main(page).includes('Only this server process'), sub);
        data.studio[sub].scope = 'shared';
        await go(page, 'activity', sub);
        assert.ok(!main(page).includes('Only this server process'), sub);
      }
    },

    async activitySectionsAPortDoesNotHave() {
      const data = one();
      data.studio.overview.features = data.studio.overview.features.filter(f => !['activity.workflows', 'activity.traces', 'activity.mail', 'db.connections', 'diagnostics.files'].includes(f));
      const page = await studio(data);
      await go(page, 'activity');
      assert.deepEqual(page.all('#sidebar .nav').map(b => b.textContent), ['Live Hub', 'Schedules']);
      for (const sub of ['mail', 'mail:' + mailId, 'workflows', 'run:run-1', 'traces', 'trace:aa11', 'nothing', 'nothing:1']) {
        await go(page, 'activity', sub);
        assert.ok(heading(page).startsWith('Live Hub'), sub + ' opens the first section there is');
      }
      assert.ok(!page.calls.some(c => /api\/(mail|workflows|traces)/.test(c.url)), 'and nothing is asked about the others');
      await go(page, 'db', 'tables');
      await go(page, 'diagnostics', 'files');
      assert.ok(!page.calls.some(c => c.url.includes('db/connections')) && heading(page).startsWith('Problems'));
      data.studio.overview.features = data.studio.overview.features.filter(f => !f.startsWith('activity.'));
      const without = await studio(data);
      assert.equal(without.visible('.top-nav[data-tab="activity"]'), false, 'no section, no tab');
    },

    // A store that hangs doesn't take the page along, and an answer that comes too late isn't drawn over another view
    async activityAnswersThatComeLate() {
      for (const [tab, sub, action] of [['activity', 'live', 'live'], ['activity', 'mail', 'mail'], ['activity', 'mail:' + mailId, 'mail/message'], ['activity', 'schedules', 'schedules'],
        ['overview', 'summary', 'overview'], ['overview', 'cache', 'cache'], ['routes', 'pages', 'routes'], ['graph', null, 'graph'], ['auth', 'matrix', 'middlewares'], ['ui', 'catalog', 'ui/catalog'],
        ['profiler', 'all', 'profiler'], ['diagnostics', null, 'diagnostics'], ['db', 'tables', 'db/tables'], ['db', 'table:users', 'db/rows']]) {
        for (const wrong of [false, true]) {
          const h = held();
          let hold = false;
          const page = await studio(one(), async a => { if (!hold || a.split('?')[0] !== action) return null; await h.wait; return wrong ? { status: 500, body: { error: 'late' } } : null; });
          hold = true;
          page.run(`switchTab(${JSON.stringify(tab)}, ${JSON.stringify(sub)})`);
          for (let i = 0; i < 6; i++) await new Promise(done => setImmediate(done));
          if (tab === 'activity') assert.equal(page.all('#sidebar .nav').length, 5, 'the sidebar is there before the answer');
          page.run(`switchTab('activity', 'traces')`);
          for (let i = 0; i < 6; i++) await new Promise(done => setImmediate(done));
          assert.ok(heading(page).startsWith('Traces'), heading(page));
          h.give();
          await page.idle();
          assert.ok(heading(page).startsWith('Traces') && !alert(page), `${tab}/${sub}${wrong ? ' (an error)' : ''} is drawn over it: ${main(page).slice(0, 100)}`);
          assert.equal(page.all('#sidebar .active').map(b => b.textContent).join(), 'Traces');
          page.close();
        }
      }
    },

    async activityHasNoHtmlOfAnAnswer() {
      const uses = { 'db/connections': [['db', 'tables'], ['db', 'sql'], ['db', 'migrations'], ['db', 'queue']], live: [['activity', 'live']], schedules: [['activity', 'schedules']], mail: [['activity', 'mail']],
        workflows: [['activity', 'workflows']], traces: [['activity', 'traces']], diagnostics: [['diagnostics', null], ['diagnostics', 'files']],
        'mail/message': id => [['activity', 'mail:' + id]], 'workflows/run': id => [['activity', 'run:' + id]], 'traces/trace': id => [['activity', 'trace:' + id]] };
      assert.ok(await hostile('studio', uses, twoConnections) > 90);
    },

    // -------------------------------------------------------------------------------------------- the Live Hub
    async liveHub() {
      const data = one();
      const page = await studio(data, (a, call) => a !== 'live/send' ? null : { body: { ok: true, registered: JSON.parse(call.body).channel !== 'ordrs' } });
      await go(page, 'activity', 'live');
      assert.deepEqual(page.all('#live-names option').map(o => o.getAttribute('value')), ['orders', 'job:17'], 'what can be sent to: not the patterns');
      assert.deepEqual([page.find('#live-channel').value, page.find('#live-payload').value], ['orders', '{"ping": true}']);
      assert.deepEqual(heads(page, 'Channels'), ['Channel'], 'nothing is known about subscribers: no column');
      assert.ok(!main(page).includes('Subscribers are open streams'));
      assert.deepEqual(heads(page, 'Recent events'), ['ID', 'Channel', 'Event', 'Payload', 'Time']);
      // What was typed is sent as it is, and is still there afterwards
      await page.type('#live-channel', 'ordrs');
      await page.type('#live-payload', '{"n": 9007199254740993} ');
      await page.click(page.button('Send'));
      assert.deepEqual(sent(page, 'live/send'), [{ channel: 'ordrs', payload: '{"n": 9007199254740993} ' }]);
      assert.match(said(page), /Sent, but no page can follow ordrs/);
      assert.deepEqual([page.find('#live-channel').value, page.find('#live-payload').value], ['ordrs', '{"n": 9007199254740993} ']);
      assert.equal(asked(page, 'live').length, 2, 'the list is loaded again');
      await page.type('#live-channel', 'orders');
      await page.click(page.button('Send'));
      assert.equal(said(page), 'Sent to orders.');
      await page.click(page.button('Refresh'));
      assert.ok(!page.find('#studio-main [role="status"]'), 'said once');
      assert.equal(page.find('#live-channel').value, 'orders');
    },

    async liveHubSaysWhatIsWrong() {
      const page = await studio(one(), a => a === 'live/send' ? { status: 422, body: { error: '"payload" isn\'t valid JSON' } } : null);
      await go(page, 'activity', 'live');
      await page.type('#live-payload', '{oops');
      await page.click(page.button('Send'));
      assert.ok(alert(page).textContent.includes('isn\'t valid JSON'));
      assert.equal(page.find('#live-payload').value, '{oops', 'to be corrected');
      await page.type('#live-channel', '');
      await page.click(page.button('Send'));
      assert.equal(sent(page, 'live/send')[1].channel, '', 'the server says that it is missing');
      assert.equal(page.find('#live-channel').value, '', 'an empty field isn\'t filled in again');
    },

    async liveHubOfOtherPorts() {
      const data = one();
      Object.assign(data.studio.live, { history: 'latest', payloads: false, channels: [{ name: 'a', pattern: false, subscribers: 0 }, { name: 'b:*', pattern: true, subscribers: null }],
        events: [{ id: 'e-1', channel: 'a', event: null, payload: null, createdAt: NOW }] });
      let page = await studio(data, a => a === 'live/send' ? { body: { ok: true, registered: true } } : null);
      await go(page, 'activity', 'live');
      assert.ok(!page.find('#live-payload'), 'channels without data: no field for it');
      assert.deepEqual(heads(page, 'Recent events'), ['ID', 'Channel', 'Time']);
      assert.ok(main(page).includes('This port keeps only the newest event of each channel.') && main(page).includes('Subscribers are open streams'));
      assert.deepEqual(rows(page, 'Channels'), ['a | 0', 'b:* pattern | —']);
      await page.click(page.button('Send'));
      assert.deepEqual(sent(page, 'live/send'), [{ channel: 'a' }], 'and none is sent');
      // Events that can't be listed: the channels are there all the same
      Object.assign(data.studio.live, { events: null, error: 'Mercure keeps <none>', payloads: true, channels: Array.from({ length: 200 }, (_, i) => ({ name: 'c' + i, pattern: false, subscribers: null })) });
      page = await studio(data);
      await go(page, 'activity', 'live');
      assert.deepEqual(rows(page, 'Recent events'), ['Mercure keeps <none>']);
      assert.ok(!alert(page) && main(page).includes('200 shown') && main(page).includes('The latest 200 channels.'));
    },

    // ----------------------------------------------------------------------------------------------- schedules
    async runNow() {
      const data = one();
      const ids = data.studio.schedules.tasks.map(t => t.id);
      const h = held();
      const page = await studio(data, async (a, call) => {
        if (a !== 'schedules/run') return null;
        const id = JSON.parse(call.body).id;
        if (id === ids[0]) await h.wait;
        return { body: id === ids[0] ? { ok: true, status: 'ran', durationMs: 12.4, error: null } : id === ids[1] ? { ok: false, status: 'failed', durationMs: 3, error: 'No space left' } : { ok: true, status: 'running', durationMs: null, error: null } };
      });
      await go(page, 'activity', 'schedules');
      const button = i => page.all('#studio-main button[data-id]')[i];
      const first = button(0);
      first.focus();
      first.click(); first.click();
      assert.ok(first.disabled && first.textContent === 'Running…');
      // Another task meanwhile: its result is said, and the first still runs in the list that is drawn now
      button(1).focus();
      button(1).click();
      for (let i = 0; i < 20; i++) await new Promise(done => setImmediate(done));
      assert.ok(alert(page).textContent.includes('report: No space left'), main(page).slice(0, 200));
      assert.ok(button(0).disabled && button(0).textContent === 'Running…' && !button(1).disabled);
      assert.ok(page.focus === button(1), 'the focus is on the button that was used');
      h.give();
      await page.idle();
      assert.equal(said(page), 'Ran clean-up in 12.4 ms.');
      assert.ok(!button(0).disabled && button(0).textContent === 'Run now');
      assert.deepEqual(sent(page, 'schedules/run'), [{ id: ids[0] }, { id: ids[1] }], 'two clicks are one run');
      await page.click(button(2));
      assert.match(said(page), /^odd is still running/);
    },

    async runNowAndGoingElsewhere() {
      for (const [tab, sub] of [['overview', 'summary'], ['activity', 'mail']]) {
        const h = held();
        const page = await studio(one(), async a => { if (a !== 'schedules/run') return null; await h.wait; return { body: { ok: false, status: 'skipped', durationMs: null, error: 'Not run: it is still running' } }; });
        await go(page, 'activity', 'schedules');
        page.all('#studio-main button[data-id]')[0].click();
        page.run(`switchTab('${tab}', '${sub}')`);
        for (let i = 0; i < 20; i++) await new Promise(done => setImmediate(done));
        const there = heading(page);
        h.give();
        await page.idle();
        assert.equal(heading(page), there, 'the visitor isn\'t brought back');
        assert.ok(!alert(page), 'nor is the page they are on drawn again');
        await go(page, 'routes', 'pages');
        assert.ok(alert(page).textContent.includes('clean-up: Not run: it is still running'), 'it is said above what they open next');
      }
    },

    async taskIdsComeBackAsTheyWere() {
      for (const id of [0, 7, '7', '0:clean-up', 'a"b\'<c>', '9007199254740993']) {
        const data = one();
        data.studio.schedules.tasks[0].id = id;
        const page = await studio(data, a => a === 'schedules/run' ? { body: { ok: true, status: 'ran', durationMs: 1, error: null } } : null);
        await go(page, 'activity', 'schedules');
        await page.click(page.all('#studio-main button[data-id]')[0]);
        assert.deepEqual(sent(page, 'schedules/run'), [{ id }]);
        assert.ok(page.focus === page.all('#studio-main button[data-id]')[0], 'and the focus stays: ' + id);
      }
    },

    async runsOfATask() {
      const data = one();
      const task = { ...data.studio.schedules.tasks[0], description: null, problem: null, nextRun: NOW };
      const run = { startedAt: NOW, status: 'ran', durationMs: 0, error: null };
      const at = new Date(NOW * 1000).toLocaleString().replace(/\s+/g, ' ');
      for (const [more, says] of [
        [{ running: false, lastRun: run }, `${at}0 ms | ran`], [{ running: true, lastRun: null }, '— | running'], [{ running: true, lastRun: run }, `${at}0 ms | running ran`],
        [{ running: null, lastRun: { ...run, durationMs: null, status: 'failed', error: 'It <died>' } }, `${at} | failedIt <died>`],
      ]) {
        data.studio.schedules.tasks = [{ ...task, ...more }];
        const page = await studio(data);
        await go(page, 'activity', 'schedules');
        assert.equal(rows(page, 'Scheduled tasks')[0], `clean-up | 0 3 * * *Asia/Tokyo | ${at} | ${says} | Run now`);
      }
    },

    // ----------------------------------------------------------------------------------------------------- mail
    async aMail() {
      const page = await studio();
      await go(page, 'activity', 'mail');
      const open = page.all('#studio-main button[data-id]').find(b => b.dataset.id === JSON.stringify(mailId));
      await page.click(open);
      assert.ok(page.focus === page.find('#studio-main h1'), 'the heading has the focus: it is read out');
      assert.ok(heading(page).startsWith('Your order'));
      const pairs = Object.fromEntries([...cardOf(page, 'Mail').querySelectorAll('tr')].map(tr => [...tr.querySelectorAll('td')].map(td => td.textContent.trim())));
      delete pairs.Sent;
      assert.deepEqual(pairs, { From: 'Shop <shop@example.com>', To: 'Ann <ann@example.com>, bob@example.com', Cc: 'cy@example.com', Bcc: 'di@example.com', 'Reply-To': 'Desk <desk@example.com>',
        Recipients: '4', Transport: 'memory', Result: 'logged' });
      assert.ok(cardOf(page, 'Text').textContent.includes('It is on its way'));
      assert.match(cardOf(page, 'Attachments').textContent, /invoice\.pdfapplication\/pdf\d+ B/);
      assert.ok(cardOf(page, 'Headers').textContent.includes('X-Order'));
      const links = cardOf(page, 'Links in the HTML');
      assert.match(links.textContent, /Choose a new password.*https:\/\/shop\.example\/reset\?token=abc/);
      assert.equal(links.querySelectorAll('a').length, 0, 'nothing in a mail leads anywhere');
      await page.click(page.button('Copy'));
      assert.equal(page.window.copied, 'https://shop.example/reset?token=abc');
      assert.ok(page.button('Copied'));
      const frame = page.find('#studio-main iframe');
      assert.deepEqual([frame.getAttribute('sandbox'), frame.getAttribute('referrerpolicy')], ['', 'no-referrer'], 'no scripts, no forms, no windows, not this page\'s origin');
      assert.ok(!frame.hasAttribute('src') && !frame.hasAttribute('allow'));
      const html = frame.getAttribute('srcdoc');
      assert.ok(html.startsWith('<!doctype html><meta http-equiv="Content-Security-Policy" content="default-src \'none\'; style-src \'unsafe-inline\'; img-src data:; font-src data:">'), html.slice(0, 200));
      assert.ok(html.includes('Hello') && html.includes('Choose a new password') && !html.includes('shop.example'), html);
      await page.click(page.button('← All mail'));
      assert.equal(page.focus.dataset.id, JSON.stringify(mailId), 'back at the row it was opened from');
      assert.equal(page.focus.textContent, 'Open');
    },

    async mailsWithTooMuch() {
      const data = one();
      const to = ['a@x.example', 'b@x.example', 'c@x.example', 'd@x.example', 'e@x.example'];
      const base = { sentAt: NOW, transport: 'smtp', status: 'sent', error: null, subject: 'S' };
      data.studio.mail.messages = [{ ...base, id: 'm1', to, recipients: 12 }, { ...base, id: 'm2', to: to.slice(0, 3), recipients: 4 }, { ...base, id: 'm3', to: [], recipients: 3 }, { ...base, id: 'm4', to: to.slice(0, 2), recipients: 2 }];
      data.studio[opened('m1')] = { ...base, id: 'm1', to, recipients: 12, from: 'x', replyTo: null, cc: [], bcc: [], text: 'T', cut: true, headers: [{ name: 'Received', value: 'one' }, { name: 'Received', value: 'two' }],
        attachments: [{ name: 'a', type: null, bytes: null }], html: Array.from({ length: 57 }, (_, i) => `<a href="https://l.example/${i}">${i === 0 ? '' : 'x'.repeat(90)}</a>`).join('') };
      const page = await studio(data);
      await go(page, 'activity', 'mail');
      assert.deepEqual(rows(page, 'Mail').map(r => r.split(' | ')[1]), ['a@x.example, b@x.example, c@x.example+ 9 more recipients', 'a@x.example, b@x.example, c@x.example+ 1 more recipient', 'only Cc or Bcc (3)', 'a@x.example, b@x.example']);
      await go(page, 'activity', 'mail:m1');
      const links = cardOf(page, 'Links in the HTML');
      assert.ok(links.textContent.includes('20 of 57 shown') && links.textContent.includes('(no text)') && links.textContent.includes('https://l.example/19') && !links.textContent.includes('https://l.example/20'));
      assert.ok(!links.textContent.includes('x'.repeat(81)));
      assert.ok(!main(page).includes('Cut at'), 'neither ends with …');
      assert.deepEqual([...cardOf(page, 'Headers').querySelectorAll('tr')].map(tr => tr.textContent), ['Receivedone', 'Receivedtwo'], 'a header can be there twice');
      assert.ok(cardOf(page, 'Attachments').textContent.endsWith('a——'));
    },

    // One `cut` for the text and the HTML: it is said at the one that was cut
    async mailsThatWereCut() {
      for (const [text, html, said] of [['T…', '<p>H', ['Text']], ['T', '<p>H…', ['HTML']], ['T…', '<p>H…', ['HTML', 'Text']]]) {
        for (const cut of [true, false]) {
          const data = one();
          data.studio[opened('m1')] = { id: 'm1', sentAt: NOW, transport: 'smtp', status: 'sent', error: null, subject: 'S', to: [], recipients: 0, from: 'x', replyTo: null, cc: [], bcc: [], headers: [], attachments: [], text, html, cut };
          const page = await studio(data);
          await go(page, 'activity', 'mail:m1');
          assert.deepEqual(['HTML', 'Text'].filter(name => cardOf(page, name).textContent.includes('Cut at 256 KiB.')), cut ? said : []);
        }
      }
    },

    // Also in a port that lists no features, where nothing is hidden: what isn't a section is the first one
    async whatIsNoSection() {
      const data = one();
      delete data.studio.overview.features;
      const page = await studio(data);
      for (const sub of ['nope', 'nope:1', 'table:users', 'constructor', ':', 'traces']) {
        page.run(`renderActivity(${JSON.stringify(sub)})`);
        await page.idle();
        assert.ok(heading(page).startsWith(sub === 'traces' ? 'Traces' : 'Live Hub'), sub + ': ' + heading(page));
      }
    },

    // What was used has the keyboard's focus again after everything is drawn anew
    async theFocusStays() {
      const page = await studio(one(), a => a === 'live/send' ? { body: { ok: true, registered: true } } : (a === 'mail/clear' ? { body: { ok: true } } : null));
      const same = async (label, within = '#studio-main') => {
        const button = page.button(label, within);
        await page.click(button);
        assert.ok(!button.isConnected, label + ' was drawn anew');
        assert.ok(page.focus === page.button(label, within), label + ' has the focus: ' + page.focus.outerHTML.slice(0, 200));
      };
      await go(page, 'activity', 'live');
      await same('Send');
      await same('Refresh');
      await same('Schedules', '#sidebar');
      await same('Sent Mail', '#sidebar');
      await same('Clear');
      await go(page, 'db', 'queue');
      await same('Refresh');
      // A field too, and not another one when it is gone
      await go(page, 'activity', 'live');
      page.find('#live-payload').focus();
      page.run("renderActivity('live')");
      await page.idle();
      assert.equal(page.focus.id, 'live-payload');
      page.run("renderActivity('mail')");
      await page.idle();
      assert.ok(page.focus === page.find('#studio-main h1'), 'the heading takes the place of what is gone');
    },

    async clearingLists() {
      for (const [sub, action, name] of [['mail', 'mail/clear', 'Mail'], ['traces', 'traces/clear', 'Traces']]) {
        const data = one();
        const page = await studio(data, a => { if (a !== action) return null; data.studio[sub][sub === 'mail' ? 'messages' : 'traces'] = []; return { body: { ok: true } }; });
        await go(page, 'activity', sub);
        const run = page.button('Clear');
        run.click(); run.click();
        await page.idle();
        assert.equal(sent(page, action).length, 1);
        assert.equal(said(page), 'The list is empty.');
        assert.equal(rows(page, name).length, 1);
        const refused = await studio(one(), a => a === action ? { status: 500, body: { error: 'The disk is full' } } : null);
        await go(refused, 'activity', sub);
        await refused.click(refused.button('Clear'));
        assert.ok(alert(refused).textContent.includes('The disk is full') && rows(refused, name).length > 1);
      }
    },

    // What a mail's HTML could hide from one look at it. In dom.js only that nothing breaks, in jsdom that nothing is left
    async aMailsHtmlLeadsNowhere() {
      const page = await studio();
      const inner = '<link rel=preconnect href=https://u123.evil.example><link rel=dns-prefetch href=//u123.evil.example><meta http-equiv=refresh content="0;url=https://evil.example">'
        + '<base href="https://evil.example/"><a href=https://evil.example/login ping=https://evil.example/p>Sign in</a><form action="https://evil.example"><button formaction="https://evil.example">x</button></form>';
      const tricks = [
        inner, `<script>parent.boom()</script>${inner}`, `<form><math><mtext></form><form><mglyph><style></math>${inner}`, `<form><math><mtext></form><form><mglyph><svg><mtext><style><path id="</style>${inner}">`,
        `<math><mtext><table><mglyph><style><!--</style>${inner}`, `<svg><style><a title="</style>${inner}">`, `<svg></p><style><a id="</style>${inner}">`, `<noscript><p title="</noscript>${inner}">`,
        `<math><annotation-xml encoding="text/html"><form></math><form><style></form></annotation-xml>${inner}`, `<svg><xmp><p title="</xmp>${inner}">`, `<html xmlns:v="x"><head><noscript><style></noscript>${inner}`,
        `<svg><a xlink:href="https://evil.example"><animate attributeName=href to=https://evil.example /><text>x</text></a><use href="https://evil.example#x"/></svg>`,
        `<iframe src="https://evil.example"></iframe><object data="https://evil.example"></object><embed src="https://evil.example"><template>${inner}</template>`, `<body onload="boom()" background=x>${inner}`,
        '"></iframe><img src=x onerror=boom()>', '\u0000<a\u0000 href=x>', '<', '<!--', '<![CDATA[', '</body></html>' + inner, '', ' ', '&lt;script&gt;',
      ];
      const T = ['<form>', '</form>', '<math>', '</math>', '<svg>', '</svg>', '<mtext>', '<mglyph>', '<style>', '</style>', '<table>', '<td>', '</table>', '<p>', '<title>', '</title>', '<desc>', '<foreignObject>', '<annotation-xml encoding="text/html">',
        '<select>', '<option>', '<noscript>', '</noscript>', '<!--', '-->', '<textarea>', '</textarea>', '<a href=x>', '<b>', '<i>', '</p>', '<malignmark>', '<mi>', '<xmp>', '</xmp>', '<![CDATA[', ']]>', inner];
      let seed = 7;
      const random = n => { seed = (seed * 1103515245 + 12345) % 2147483648; return Math.floor(seed / 2147483648 * n); };
      for (let k = 0; k < 600; k++) tricks.push(Array.from({ length: 4 + random(9) }, () => T[random(T.length)]).join('') + inner);
      const bad = 'script, link, base, template, iframe, frame, frameset, object, embed, animate, set, [href], [ping], [action], [formaction]';
      let shown = 0;
      for (const html of tricks) {
        page.window.mail = html;
        const { links, frame } = page.run('mailView(window.mail)');
        assert.ok(Array.isArray(links) || links.length >= 0);
        if (frame === null) continue;
        shown++;
        const at = page.document.createElement('div');
        at.innerHTML = frame;
        assert.equal(at.children.length, 1, 'the frame is one element, whatever the mail holds: ' + html.slice(0, 80));
        assert.deepEqual([at.children[0].getAttribute('sandbox'), at.children[0].getAttributeNames().sort().join()], ['', 'referrerpolicy,sandbox,srcdoc,style,title']);
        const inside = page.run('text => new DOMParser().parseFromString(text, "text/html")')(at.children[0].getAttribute('srcdoc'));
        assert.deepEqual([...inside.querySelectorAll(bad)].map(e => e.outerHTML.slice(0, 80)), [], html);
        assert.equal(inside.querySelectorAll('meta').length, 2, 'only the policy and the charset: ' + html);
      }
      assert.ok(shown > 550, `only ${shown} of ${tricks.length} can be shown`);
      assert.ok(page.window.boom === undefined, 'nothing of it ran');
    },

    // HTML that is another one each time it is read again isn't shown; its source is
    async aMailThatNeverSettles() {
      const page = await studio();
      let turn = 0;
      const Real = page.window.DOMParser;
      page.window.DOMParser = class { parseFromString(text, type) { return new Real().parseFromString(text + '<p>' + ++turn + '</p>', type); } };
      await go(page, 'activity', 'mail:' + mailId);
      assert.ok(!page.find('#studio-main iframe') && main(page).includes('This HTML can\'t be shown safely. Its source is below.'));
      assert.ok(page.find('#studio-main details pre').textContent.includes('<h1>Hello</h1>'));
    },

    // ---------------------------------------------------------------------------------- workflows and traces
    async aWorkflow() {
      const page = await studio();
      await go(page, 'activity', 'workflows');
      const open = page.all('#studio-main button[data-id]')[0];
      await page.click(open);
      assert.ok(heading(page).startsWith('onboarding') && page.focus === page.find('#studio-main h1'));
      for (const text of ['run-1', 'sleep:two-days', '{"user":9007199254740993}', 'By name: this port\'s journal doesn\'t keep the order.', 'The first 200 are shown.']) assert.ok(main(page).includes(text), text);
      assert.deepEqual(rows(page, 'Steps'), ['greet | step | completed | 2 | 12.5 ms | {"sent":true} | —', 'charge | step | failed | — | — | — | No card', 'two-days | sleep | waiting | — | — | — | —']);
      await page.click(page.button('← All workflows'));
      assert.equal(page.focus.dataset.id, '"run-1"');
      // A run's id is a number, and its own error isn't a failed answer
      await go(page, 'activity', 'workflows');
      await page.click(page.all('#studio-main button[data-id]')[1]);
      assert.ok(asked(page, 'workflows/run').some(c => c.url.endsWith('?id=7')));
      const data = one();
      data.studio['workflows/run?id=run-1'] = { ...data.studio['workflows/run?id=run-1'], status: 'failed', error: 'The bank said no', ordered: true, cut: false };
      const failed = await studio(data);
      await go(failed, 'activity', 'run:run-1');
      assert.ok(!alert(failed) && main(failed).includes('The bank said no') && !/By name|first 200/.test(main(failed)));
    },

    async aTrace() {
      const page = await studio();
      await go(page, 'activity', 'traces');
      await page.click(page.all('#studio-main button[data-id]')[0]);
      assert.ok(heading(page).startsWith('GET /orders'));
      assert.ok(main(page).includes('The first 200 are shown. Some spans of this trace aren\'t here'));
      const bars = page.all('#studio-main tbody div').map(d => d.getAttribute('style') || '').filter(s => s.startsWith('margin-left')).map(s => s.replace(/;min-width.*background/, ';background'));
      assert.deepEqual(bars, ['margin-left:0%;width:100%;background:var(--accent)', 'margin-left:25%;width:50%;background:var(--err)', 'margin-left:99.75%;width:0%;background:var(--accent)'], JSON.stringify(bars));
      const indents = page.all('#studio-main tbody div').map(d => d.getAttribute('style') || '').filter(s => s.startsWith('padding-left'));
      assert.deepEqual(indents, ['padding-left:0px', 'padding-left:14px', 'padding-left:140px'], 'at most ten steps to the right');
      assert.ok(main(page).includes('locked') && main(page).includes('http.route') && main(page).includes('[1,"a"]'));
      await page.click(page.button('← All traces'));
      assert.equal(page.focus.dataset.id, '"aa11"');
      // Numbers that don't fit each other never leave the row
      const data = one();
      const trace = data.studio['traces/trace?id=aa11'];
      Object.assign(trace, { durationMs: 0, partial: false, cut: false });
      let odd = await studio(data);
      await go(odd, 'activity', 'trace:aa11');
      assert.ok(odd.all('#studio-main tbody div').map(d => d.getAttribute('style') || '').filter(s => s.startsWith('margin-left')).every(s => s.startsWith('margin-left:0%;width:100%')), 'a trace of 0 ms is all full');
      Object.assign(trace, { durationMs: 10, spans: [{ ...trace.spans[0], offsetMs: 8, durationMs: 50, depth: -3 }, { ...trace.spans[0], offsetMs: -5, durationMs: -5 }] });
      odd = await studio(data);
      await go(odd, 'activity', 'trace:aa11');
      assert.deepEqual(odd.all('#studio-main tbody div').map(d => d.getAttribute('style') || '').filter(s => /^(margin|padding)-left/.test(s)).map(s => s.split(';min')[0]),
        ['padding-left:0px', 'margin-left:80%;width:20%', 'padding-left:0px', 'margin-left:0%;width:0%']);
    },

    // --------------------------------------------------------------------------------------- several connections
    async oneConnectionIsNotNamed() {
      const page = await studio();
      for (const sub of ['tables', 'table:users', 'sql', 'migrations', 'queue']) {
        await go(page, 'db', sub);
        assert.ok(!page.find('#db-connection') && !/ on default/.test(main(page)), sub);
      }
      await go(page, 'db', 'migrations');
      await page.click(page.button('Run Migrations'));
      assert.deepEqual(sent(page, 'migrations/run'), [{}]);
      assert.ok(!page.calls.some(c => c.url.includes('connection=')), 'and the server isn\'t told');
      // No connection at all
      const data = one();
      Object.assign(data.studio, { 'db/connections': { default: null, connections: [] }, 'db/tables': { connected: false, tables: [] }, migrations: { connected: false, migrations: [] } });
      const none = await studio(data);
      await go(none, 'db', 'tables');
      assert.ok(main(none).includes('No database connected') && !alert(none));
    },

    async choosingAConnection() {
      const time = clock();
      const data = twoConnections();
      const page = await studio(data, null, { globals: time.globals });
      await go(page, 'db', 'tables');
      const select = page.find('#db-connection');
      assert.equal(page.find('label[for="db-connection"]').textContent, 'Connection');
      assert.deepEqual([...select.querySelectorAll('option')].map(o => o.textContent), ['default (sqlite)', 'reports & "co" (pgsql)', 'old']);
      assert.equal(select.selectedIndex, 0);
      assert.ok(heading(page).startsWith('Database Tables on default'));
      const before = page.calls.length;
      const choose = async i => { select.focus(); select.selectedIndex = i; page.run(`chooseConnection(${i})`); await page.idle(); };
      // The arrow keys go through all of them: only the one they stop at is opened
      await choose(2);
      assert.ok(main(page).includes('Opening old…'), 'what was there is gone at once');
      time.pass(200);
      await choose(1);
      time.pass(200);
      await page.idle();
      assert.equal(page.calls.length, before, 'nothing was asked yet');
      time.pass(100);
      await page.idle();
      assert.ok(heading(page).startsWith('Database Tables on reports & "co"'), heading(page));
      const asks = page.calls.slice(before).map(c => [c.url.split('/api/')[1].split('?')[0], connectionOf(c.url)]);
      assert.deepEqual(asks.sort(), [['db/connections', null], ['db/tables', REPORTS], ['migrations', REPORTS], ['queue', null]].sort());
      assert.ok(page.focus === select, 'the select is still the same element, with the focus');
      assert.equal(select.selectedIndex, 1);
      // Every view and action after that is on it
      await page.click(page.all('#studio-main button').find(b => b.dataset.t === 'users'));
      assert.ok(heading(page).startsWith('Table: users on reports'));
      assert.ok(page.calls.filter(c => c.url.includes('db/rows')).every(c => connectionOf(c.url) === REPORTS));
      await choose(0);
      time.pass(300);
      await page.idle();
      assert.ok(heading(page).startsWith('Database Tables on default'), 'the other one may not have this table: ' + heading(page));
      // It is remembered when the visitor comes back
      await choose(1);
      await go(page, 'overview', 'summary');
      time.pass(300);
      await page.idle();
      assert.ok(!main(page).includes('Database Tables'), 'not opened after going elsewhere');
      await go(page, 'db', 'tables');
      assert.ok(heading(page).includes('on reports') && page.find('#db-connection').selectedIndex === 1);
      // One that isn't there any more
      data.studio['db/connections'].connections.splice(1, 1);
      await go(page, 'db', 'tables');
      assert.ok(heading(page).startsWith('Database Tables on default') && page.find('#db-connection').selectedIndex === 0);
    },

    async withoutADefaultConnection() {
      const data = twoConnections();
      data.studio['db/connections'] = { default: null, connections: [{ name: 'a', driver: 'mysql' }, { name: 'b', driver: 'mysql' }] };
      const page = await studio(data);
      await go(page, 'db', 'migrations');
      assert.ok(heading(page).startsWith('Migrations on a'));
      assert.ok(page.button('Run Migrations on a'), 'none is the default: every one is named and asked about');
    },

    async sqlOnAConnection() {
      const time = clock();
      const answers_ = [];
      const page = await studio(twoConnections(), async (a, call) => { if (a !== 'db/query') return null; const h = held(); answers_.push(h); return h.wait; }, { globals: time.globals });
      const start = async () => { page.run('void runSql()'); for (let i = 0; i < 5; i++) await new Promise(done => setImmediate(done)); };
      const rowsOf = n => ({ body: { type: 'select', rows: [{ n }], count: 1, durationMs: 1 } });
      await go(page, 'db', 'sql');
      await page.type('#sql-input', 'SELECT 1');
      page.find('#sql-write').checked = true;
      page.run('chooseConnection(1)');
      time.pass(300);
      await page.idle();
      assert.equal(page.find('#sql-input').value, 'SELECT 1', 'what was typed stays');
      assert.equal(page.find('#sql-write').checked, false, 'writing is allowed for one database, not for the next');
      assert.ok(heading(page).startsWith('SQL Query Runner on reports'));
      // Two at once: the last one counts
      await start(); await start();
      answers_[1].give(rowsOf('second'));
      await new Promise(done => setImmediate(done));
      answers_[0].give(rowsOf('first'));
      await page.idle();
      assert.ok(page.text('#sql-out').includes('second') && page.text('#sql-out').includes('1 row(s) on reports & "co" in 1 ms'), page.text('#sql-out'));
      assert.deepEqual(sent(page, 'db/query')[0], { sql: 'SELECT 1', allowWrite: false, connection: REPORTS });
      // One that comes after another connection was chosen isn't shown under its name
      await start();
      page.run('chooseConnection(0)');
      time.pass(300);
      for (let i = 0; i < 20; i++) await new Promise(done => setImmediate(done));
      answers_[2].give(rowsOf('of reports'));
      await page.idle();
      assert.ok(heading(page).includes('on default') && !main(page).includes('of reports'), main(page));
      await start();
      answers_[3].give({ status: 403, body: { error: 'Not run' } });
      await page.idle();
      assert.equal(page.text('#sql-out'), 'Error on default Not run');
      await start();
      answers_[4].give({ body: { type: 'statement', affected: 3, durationMs: 2 } });
      await page.idle();
      assert.equal(page.text('#sql-out'), 'OK 3 row(s) affected on default in 2 ms');
      await go(page, 'db', 'tables');
      await go(page, 'db', 'sql');
      assert.equal(page.find('#sql-input').value, '', 'only kept for the choice of a connection');
    },

    async migrationsOnAnotherConnection() {
      const time = clock();
      const data = twoConnections();
      const page = await studio(data, a => a === 'migrations/run' ? { body: { ok: true, applied: ['a.php'], migrations: [] } } : a === 'migrations/rollback' ? { body: { ok: true, rolledBack: [], migrations: [] } } : null, { globals: time.globals });
      await go(page, 'db', 'migrations');
      await page.click(page.button('Run Migrations'));
      assert.deepEqual(sent(page, 'migrations/run'), [{ connection: 'default' }], 'on the default one at the first click');
      assert.match(said(page), /Ran 1 migration: a\.php \(connection default\)/);
      page.run('chooseConnection(1)');
      time.pass(300);
      await page.idle();
      // On another one it asks once more, in the same place; a double click is one click
      const run = page.button('Run Migrations on reports & "co"');
      await page.click(run);
      await page.click(run);
      assert.equal(sent(page, 'migrations/run').length, 1);
      assert.equal(run.textContent, 'Really run migrations on reports & "co"?');
      assert.equal(page.text('#said'), 'Really run migrations on reports & "co"? Press the button again.');
      time.pass(5000);
      assert.equal(run.textContent, 'Run Migrations on reports & "co"', 'not for ever');
      await page.click(run);
      run.dataset.asked = '1'; // a while ago
      await page.click(run);
      assert.deepEqual(sent(page, 'migrations/run')[1], { connection: REPORTS });
      assert.match(said(page), /\(connection reports & "co"\)/);
      const back = page.button('Roll back last batch on reports & "co"');
      await page.click(back);
      assert.equal(back.textContent, 'Really roll back on reports & "co"?');
      back.dataset.asked = '1';
      await page.click(back);
      assert.deepEqual(sent(page, 'migrations/rollback'), [{ connection: REPORTS }]);
      assert.match(said(page), /Nothing to roll back\. \(connection reports/);
      // A port that can't: no buttons, and it says so
      data.studio.migrations.runnable = false;
      await go(page, 'db', 'migrations');
      assert.ok(!page.all('#studio-main button').some(b => /igrations|oll/.test(b.textContent)) && main(page).includes('run on the default connection only'));
    },

    // A migration that ends after the visitor went elsewhere doesn't bring them back
    async migratingAndGoingElsewhere() {
      const h = held();
      const page = await studio(twoConnections(), async a => { if (a !== 'migrations/run') return null; await h.wait; return { body: { ok: true, applied: [], migrations: [] } }; });
      await go(page, 'db', 'migrations');
      page.button('Run Migrations').click();
      page.run("switchTab('activity', 'traces')");
      for (let i = 0; i < 10; i++) await new Promise(done => setImmediate(done));
      h.give();
      await page.idle();
      assert.ok(heading(page).startsWith('Traces'));
      await go(page, 'activity', 'mail');
      assert.match(said(page), /Nothing to migrate/);
    },

    async aConnectionThatHangsOrFails() {
      const time = clock();
      const h = held();
      let queueFails = false;
      const page = await studio(twoConnections(), async a => {
        const on = connectionOf(a);
        if (queueFails && a === 'queue') return { status: 500, body: { error: 'no jobs table' } };
        if (on === 'old') { await h.wait; return { status: 500, body: { error: 'too late' } }; }
        return on === REPORTS ? { status: 500, body: { error: 'could not connect to ••••••••' } } : null;
      }, { globals: time.globals });
      const choose = async i => { page.find('#db-connection').selectedIndex = i; page.run(`chooseConnection(${i})`); time.pass(300); for (let n = 0; n < 20; n++) await new Promise(done => setImmediate(done)); };
      await go(page, 'db', 'tables');
      await choose(1);
      assert.ok(heading(page).startsWith('Database & Migrations on reports') && alert(page).textContent.includes('could not connect'));
      assert.ok(page.visible('#db-connection'), 'it can be left again');
      await choose(2);
      assert.ok(main(page).includes('Opening old…'), 'one that doesn\'t answer');
      await choose(0);
      assert.ok(heading(page).startsWith('Database Tables on default'));
      h.give();
      await page.idle();
      assert.ok(heading(page).startsWith('Database Tables on default') && !alert(page), 'its answer comes when nobody waits for it any more');
      // The queue is the default connection's: it is there, without a select, whichever is chosen
      await choose(1);
      await go(page, 'db', 'queue');
      assert.ok(main(page).includes('No paper') && !alert(page), main(page).slice(0, 200));
      assert.equal(page.visible('#db-connection'), false);
      queueFails = true;
      await go(page, 'db', 'queue');
      assert.ok(alert(page).textContent.includes('no jobs table'));
      await go(page, 'db', 'tables');
      assert.ok(page.visible('#db-connection') && alert(page), 'and back at the one that fails there is the select again');
    },

    async connectionsThatCannotBeListed() {
      const page = await studio(one(), a => a === 'db/connections' ? { status: 500, body: { error: 'No settings' } } : null);
      await go(page, 'db', 'tables');
      assert.ok(alert(page).textContent.includes('No settings'));
    },

    async rowsThatWereNotCounted() {
      const data = twoConnections();
      data.studio['db/tables'].tables = [{ name: 'huge', rows: null, columns: [] }];
      const page = await studio(data);
      await go(page, 'db', 'tables');
      assert.equal(page.all('#studio-main tbody td')[1].textContent, '?');
      assert.ok(page.text('#sidebar').includes('huge?'));
    },

    // ---------------------------------------------------------------------------------------------- diagnostics
    async checkedFiles() {
      const data = one();
      const d = data.studio.diagnostics;
      const broken = d.problems[0].file;
      const clean = d.checked.find(f => Number(f.errors) === 0).file;
      d.problems.push({ file: clean, line: 4, column: 2, message: 'Not used', severity: 'warning' });
      d.checked.find(f => f.file === clean).warnings = 1;
      const page = await studio(data);
      await go(page, 'diagnostics');
      assert.ok(page.text('#sidebar').includes(`Checked files${d.checked.length}`));
      assert.ok(main(page).includes('warningNot used') || main(page).includes('warning Not used'));
      assert.equal(page.all('#studio-main .b-warn').length, 1, 'errors look as before');
      await page.click(page.all('#sidebar .nav')[1]);
      assert.equal(page.all('#studio-main tbody tr').length, d.checked.length);
      assert.equal(d.checked.length >= d.files, true, 'a row for each file');
      const show = file => page.all('#studio-main button').find(b => b.dataset.file === file);
      await page.click(show(broken));
      assert.ok(heading(page).startsWith(broken) && main(page).includes(d.problems[0].message));
      assert.ok(!main(page).includes('Not used'), 'only this file\'s');
      await page.click(page.button('Re-check'));
      assert.ok(heading(page).startsWith(broken), 'and still after a new check');
      page.find('[title="Refresh active view"]').click();
      await page.idle();
      assert.ok(heading(page).startsWith(broken));
      await page.click(page.button('← All problems'));
      assert.ok(heading(page).startsWith('Problems'));
      d.problems = [];
      await go(page, 'diagnostics', 'file:' + broken);
      assert.ok(main(page).includes('✓ No problems in this file.'));
      d.checked = [];
      await go(page, 'diagnostics', 'files');
      assert.ok(main(page).includes('No files'));
      // Not known this time
      delete d.checked;
      await go(page, 'diagnostics', 'files');
      assert.ok(heading(page).startsWith('Problems') && page.all('#sidebar .nav').length === 1);
    },

    async theFrameOfAMailIsAllThePageLets() {
      const page = await studio();
      const policy = page.all('meta').find(m => m.getAttribute('http-equiv') === 'Content-Security-Policy');
      assert.equal(policy.getAttribute('content'), "frame-src 'self'", 'whatever a mail\'s frame is made to do, it can\'t show another site');
      const scripts = page.all('script');
      const all = page.all('*');
      assert.ok(scripts.length > 0 && all.indexOf(policy) < all.indexOf(scripts[0]), 'before anything else runs');
    },
  };
} };
