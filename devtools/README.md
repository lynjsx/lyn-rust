# Lyn DevTools

A **Lyn** panel in the browser's DevTools, for the page you are looking at:

- **Components**: the page's islands and, inside them, the components with state that the browser renders
  (each row of a list with its `key`). Select one to see its state and its props.
- **Change state**: double-click a value (or tick a bool) and the page re-renders, as it does when a handler
  changes it. Lists and maps are edited as JSON.
- **Find it on the page**: hovering a row outlines the component; the crosshair button selects the one you
  click on the page. "Show in Elements" jumps to its root element, and "Log to console" puts it in `$lyn`
  (`$lyn.state`, `$lyn.props`, `$lyn.el`) to work with there.
- **Server calls**: each server function the page calls while DevTools is open, with its arguments, its
  result or error, and whether a handler or re-rendering markup asked for it.
- **Errors**: what the runtime reports (`lyn:error`): failed handlers, bindings and server calls, with the
  component and the stack.

The Elements panel also gets a **Lyn** pane in its sidebar: the component the selected element belongs to,
with its live state.

It works on any page that uses Lyn, in development and in production; nothing is added to the app. Components
without state or handlers don't appear: the server rendered them as plain HTML, and the browser has nothing
of them.

## Install

It isn't in the browsers' stores yet. Load it from this folder:

- **Chrome, Edge, Brave**: open `chrome://extensions`, turn on "Developer mode", choose "Load unpacked" and
  pick this `devtools` folder. Close and reopen DevTools on the page; "Lyn" is among its tabs (under `»` when
  there are many).
- **Firefox**: `about:debugging` → "This Firefox" → "Load Temporary Add-on" → `manifest.json`. It uses only
  APIs Firefox has too, but it has not been tried there.

It asks for no permissions: it runs only while DevTools is open, on the page DevTools inspects.

## What it shows of a component

| | State | Props |
|---|---|---|
| Island | its `state()` variables, and the `context()` values it uses | the ones its code in the browser reads, as the server gave them |
| Component the browser renders | its `state()` variables | everything the markup around it gives it; handlers show as `function` |

State changed from the panel goes through the same path as a handler's change, so what the panel shows
afterwards is what the page rendered from. Props can't be changed here: they are the parent's to give.

For stepping through a handler, use the Sources panel: under `lyn serve` the `.lyn` files are listed there
and breakpoints stop on their lines (see [debugging in the browser](../docs/php-in-the-browser.md#debugging-in-the-browser)).

## How it works

| File | Runs in | Does |
|---|---|---|
| `devtools.js` | DevTools | adds the panel and the Elements sidebar pane |
| `panel.html`, `panel.js`, `panel.css` | the panel | asks the page for its components twice a second while the panel is shown; lists the RPC requests DevTools reports |
| `agent.js` | the inspected page | evaluated there by the panel: finds islands (`[data-pe-id]`, state in `el.__peState`) and components (their `Instance` in their root element's `__lynC`), encodes values, sets state, outlines elements, keeps `lyn:error` events |

There is no content script and no background worker: the panel reaches the page with
`chrome.devtools.inspectedWindow.eval`.

## Working on it

```bash
node devtools/test/run.mjs          # the checks, in a headless Chrome, against examples/board
node devtools/test/run.mjs --keep   # serves the panel beside the example, to try by hand in any browser
```

`test/harness.html` shows the page in one frame and the panel in another, with a stand-in for
`chrome.devtools` between them, so the panel can be worked on with a reload instead of reloading the extension.
The checks click through both frames: the tree, editing state, the outline, picking, server calls, errors, a
reload. They don't cover `devtools.js` or the browser's own side of the `chrome.devtools` API; after changing
those, load the folder as an extension and look. `CHROME=/path/to/chrome` chooses the browser.
