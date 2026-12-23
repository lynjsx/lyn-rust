# Hot Reloading

With `lynrs serve` running, save a file and look at the browser: the open page shows the change by itself.

| You change | What happens |
| --- | --- |
| A `.lynrs` or `.lrs` file, `lyn.json`, `.env`, the setup file or another `.rs` file beside it, or a migration | The app is built again and restarted, and then the page is fetched and swapped in place. What was in `state()`, the scroll position and the fields stay |
| A `.css` file directly in `public/` | The stylesheets load again, within a second, without a build |
| Another file in `public/` | Nothing. Reload the page |
| The sources of Lyn Rust | Nothing. Stop `lynrs serve` and start it again |

A build takes a second or two for a small app. `lynrs serve` looks for changes three times a second, and the page asks twice a second.

## When the change doesn't compile

The last build keeps running, and the open page shows the errors over its content:

```text
ui/pages/index.lynrs:11: error[E0425]: cannot find value `zero` in this scope
    let mut count = state(zero);
  not found in this scope

Save the fix: the page updates by itself.
```

A page that you open meanwhile shows the errors too. The terminal has the same text. Only a browser on this computer gets it: others read that something went wrong.

A page that compiles and then fails shows its message, file and line in the same way: [Errors in a page](pages.md#errors-in-a-page).

## What starts over

- **The app restarts with each build.** What is in memory is gone: `Cache::memory`, sessions of an `AuthManager` without a database, rate limits, jobs in a `Queue::memory()`. The
  setup file runs again, with its migrations.
- A component keeps its state by its name and place on the page. A changed first value, `state(5)`, shows after a reload of the page only.
- `onMount` runs again for elements that were replaced.

## Turning it off

`lynrs serve --no-hot` builds the app once and leaves everything as it is when a file changes. In production there is no reloading, and `/_lyn/hmr` doesn't exist.

## When the page doesn't update

| What you see | Cause |
| --- | --- |
| Nothing, for every file | The address isn't `localhost` or `127.0.0.1`. Reloading only answers this computer, not a phone on your network or a tunnel |
| Nothing, for one file | It is outside the folders in `sources` of `lyn.json` |
| An old stylesheet | It is in a folder below `public/`. Reload the page |
| `can't listen on 127.0.0.1:8080: Address already in use` in the terminal | Another app has the port, perhaps another `lynrs serve` |
