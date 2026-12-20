# Editors

`lynrs lsp` is a language server for `.lynrs` files. Any editor that can start a language server can use it.

| Feature | What it does |
| --- | --- |
| Errors | What [`lynrs check`](cli.md#check) finds, as you type, with the other files of the project in mind. Errors of `rustc` aren't found: see [below](#errors-in-rust-code). |
| Hover | What a name is: the signature, guards and comment of a function, component or type of the project, the `let` of a state, and what Lyn's own words do. It doesn't know the types of Rust expressions |
| Go to definition | For the same names, in this file or another `.lynrs` file. Not in `.rs` files |
| Completion | Lyn's functions and attributes. The same list everywhere; names from your code aren't in it |
| Outline | Components and functions of the file |

The examples below assume that `lynrs` is on your `PATH`, and an app with a `lyn.json` at its top.

## VS Code

The folder `editors/vscode` of the repository is an extension with syntax highlighting and snippets (`lynpage`, `lynperm`, `lynadmin`). Link it into your extensions and restart VS Code:

```bash
ln -s "$PWD/lyn-rust/editors/vscode" ~/.vscode/extensions/lyn-rust
```

It doesn't start the language server. An extension for generic language servers can do that: command `lynrs`, argument `lsp`, language `lynrs`.

### Debug in VS Code

`lynrs new` writes `.vscode/launch.json`, `tasks.json` and `settings.json`. Click left of a line in a `.lynrs` file to set a breakpoint, choose one of
these in **Run and Debug**, and press F5:

| Option | Stops in | Address |
| --- | --- | --- |
| **Lyn: full stack (server + browser)** | Both | `http://127.0.0.1:8090` |
| **Lyn: server only** | What runs on the server: the body of a component, server functions, endpoints | `http://127.0.0.1:8090` |
| **Lyn: browser only** | Event handlers, and values computed from state | `http://127.0.0.1:8080`, of `lynrs serve` |

- The browser options need Chrome. `browser only` starts `lynrs serve --reuse`: when your app is served there already, it uses that one.
- The server options need the extension [CodeLLDB](https://marketplace.visualstudio.com/items?itemName=vadimcn.vscode-lldb). They build the app with
  `lynrs build --debug` and run it on a port of its own, next to `lynrs serve`. After a change, start the option again.
- The body of a component runs on the server, and what depends on state runs again in the browser. A breakpoint there can stop in both.
- Put the code of a handler on lines of its own, as in `onClick={|| {`, a new line, `count += 1;`. The line with `onClick` also holds markup.
- With Chrome's DevTools open as well, both stop, and you have to continue in both.
- Pages carry a source map only with hot reloading, never in production. Of your file, it has the text of the event handlers.

A project without `.vscode` gets the files from a new one:

```bash
lynrs new /tmp/new-app --minimal && cp -R /tmp/new-app/.vscode .
```

In a terminal, `lynrs build --debug` and then `lldb .lyn-cache/app/debug/app -- --hot --port 8090` work too:
`breakpoint set -f index.lynrs -l 12`.

## Neovim

Neovim 0.11 or newer, in `init.lua`:

```lua
vim.filetype.add({ extension = { lynrs = 'lynrs' } })
vim.lsp.config('lynrs', { cmd = { 'lynrs', 'lsp' }, filetypes = { 'lynrs' }, root_markers = { 'lyn.json' } })
vim.lsp.enable('lynrs')
vim.treesitter.language.register('rust', 'lynrs')   -- highlighting as Rust, if you have its parser
```

## Helix

In `~/.config/helix/languages.toml`:

```toml
[language-server.lynrs]
command = "lynrs"
args = ["lsp"]

[[language]]
name = "lynrs"
scope = "source.lynrs"
file-types = ["lynrs"]
roots = ["lyn.json"]
language-servers = ["lynrs"]
grammar = "rust"
comment-token = "//"
```

`hx --health lynrs` says whether the server is found. For highlighting as Rust, copy Helix's `runtime/queries/rust` to `~/.config/helix/runtime/queries/lynrs`.

## Errors in Rust code

rust-analyzer doesn't read `.lynrs` files. Keep `lynrs serve` in a terminal: it shows `rustc`'s errors a second or two after you save, with the line in your file. `lynrs check --full` shows them once.

The setup file and its modules are plain Rust. For completion in them, open the package that Lyn makes of the app, `.lyn-cache/app`, as a second folder in your editor: it names your setup file by its
path, so rust-analyzer finds it. `lynrs serve` or `lynrs cache` must have run once. In VS Code, add it to the settings instead:

```json
{ "rust-analyzer.linkedProjects": [".lyn-cache/app/Cargo.toml"] }
```

Larger pieces of Rust are easier to write in `.rs` files for this reason.

## Is it running?

```bash
printf 'Content-Length: 58\r\n\r\n{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}' | lynrs lsp
# Content-Length: 291
#
# {"jsonrpc":"2.0","id":1,"result":{"capabilities":{…},"serverInfo":{"name":"lynrs-lsp","version":"0.2.0"}}}
```
