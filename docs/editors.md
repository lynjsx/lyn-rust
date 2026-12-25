# Editors

`lynrs lsp` is a language server for `.lynrs` and `.lrs` files, which are [the same](project-structure.md#file-extensions). Any editor that can start a language server can use it.

| Feature | What it does |
| --- | --- |
| Errors | What [`lynrs check`](cli.md#check) finds, as you type, with the other files of the project in mind. When it finds nothing, `rustc`'s errors too: names that aren't declared, types that don't fit. See [below](#errors-in-rust-code). |
| Hover | What a name is: the signature, guards and comment of a function, component or type of the project, the `let` of a state, and what Lyn's own words do. It doesn't know the types of Rust expressions |
| Go to definition | For the same names, in this file or another `.lynrs` or `.lrs` file. Not in `.rs` files |
| Completion | Lyn's functions and attributes. The same list everywhere; names from your code aren't in it |
| Outline | Components and functions of the file |

The examples below assume that `lynrs` is on your `PATH`, and an app with a `lyn.json` at its top.

## VS Code

The Lyn extension colours `.lynrs`, suggests names, jumps to definitions and shows this language server's errors. It covers
every Lyn language and works in VS Code, Cursor, Windsurf and VSCodium. Download the `.vsix` of its latest `vscode-v…` release
from [lynjsx/lyn-editors](https://github.com/lynjsx/lyn-editors/releases?q=vscode-v&expanded=true) and run "Extensions:
Install from VSIX". Plugins for the other editors are in the same repository.

## Neovim

Neovim 0.11 or newer, in `init.lua`:

```lua
vim.filetype.add({ extension = { lynrs = 'lynrs', lrs = 'lynrs' } })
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
file-types = ["lynrs", "lrs"]
roots = ["lyn.json"]
language-servers = ["lynrs"]
grammar = "rust"
comment-token = "//"
```

`hx --health lynrs` says whether the server is found. For highlighting as Rust, copy Helix's `runtime/queries/rust` to `~/.config/helix/runtime/queries/lynrs`.

## Errors in Rust code

rust-analyzer doesn't read `.lynrs` files. The language server has `rustc` check the app instead, as `lynrs check --full`
does, with the text in the editor: a moment after you stop typing, and only when Lyn itself finds nothing wrong. Its errors
are shown at their line of the `.lynrs` file, on the name they are about. The package it checks is in `.lyn-cache/lsp`: the
first check compiles lyn-rust too and takes a while (as long as a first `cargo check`), the ones after it a second or two.
It needs Rust, and the sources of lyn-rust that `lynrs serve` needs; without them the server says so once in its log and
shows Lyn's errors only. `LYN_LSP_RUSTC=0` turns it off. An error in another file of the project is shown in that file, and
closing a file clears its errors.

`lynrs serve` in a terminal shows the same errors after you save. `lynrs check --full` shows them once.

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
# {"jsonrpc":"2.0","id":1,"result":{"capabilities":{…},"serverInfo":{"name":"lynrs-lsp","version":"0.6.1"}}}
```
