/*
 * The Lyn panel beside a page, without DevTools: the page in one frame, panel.html in another, and a stand-in
 * for chrome.devtools between them (panel.js uses window.parent.__lynDevtoolsMock when chrome.devtools isn't
 * there). The page must come from the same origin as this file: devtools/test/run.mjs serves both.
 * ?app=/path chooses the page, ?theme=dark the panel's theme.
 */
(function () {
  const params = new URLSearchParams(location.search);
  const app = document.getElementById('app');
  const panel = document.getElementById('panel');
  const onRequest = [];
  const onNavigated = [];

  window.__lynDevtoolsMock = {
    inspectedWindow: {
      eval(expression, done) {
        let result;
        try {
          result = app.contentWindow.eval(expression);
        } catch (err) {
          done(undefined, { isException: true, value: String(err) });
          return;
        }
        Promise.resolve().then(() => done(result));
      }
    },
    network: {
      onRequestFinished: { addListener: (fn) => onRequest.push(fn) },
      onNavigated: { addListener: (fn) => onNavigated.push(fn) }
    },
    panels: { themeName: params.get('theme') || 'default' }
  };

  app.addEventListener('load', () => {
    const win = app.contentWindow;
    // DevTools gives the code it evaluates inspect(); here it records the element
    win.inspect = (el) => {
      window.inspected = el;
    };
    // DevTools reports each finished request; here the page's fetch does
    const fetch = win.fetch;
    win.fetch = async function (url, init) {
      const started = new Date();
      const t0 = performance.now();
      const res = await fetch.apply(this, arguments);
      const copy = res.clone();
      const entry = {
        startedDateTime: started.toISOString(),
        time: performance.now() - t0,
        request: {
          method: (init && init.method) || 'GET',
          url: String(url),
          headers: Object.entries((init && init.headers) || {}).map(([name, value]) => ({ name, value })),
          postData: { text: init && typeof init.body === 'string' ? init.body : '' }
        },
        response: { status: res.status },
        getContent(done) {
          copy.text().then((text) => done(text, ''));
        }
      };
      for (const fn of onRequest) fn(entry);
      return res;
    };
    for (const fn of onNavigated) fn(win.location.href);
  });

  app.src = params.get('app') || '/';
  panel.src = '../panel.html';
})();
