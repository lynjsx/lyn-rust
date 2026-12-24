//! Built-in LSP 3.17 stdio Language Server (`lynrs lsp`) for `.lynrs` files.
//! Supports `initialize`, `didOpen`, `didChange`, `didClose` (publishing live compile diagnostics),
//! `completion`, `hover`, `definition` and `documentSymbol` across VS Code, Neovim, Zed, Helix, and Sublime.
//!
//! Lyn's own errors are published at once. When there are none, `cargo check` of the app (as `lynrs check --full`
//! does it) runs on another thread a moment after the last change, and what `rustc` says about the file is published
//! with them: names that aren't declared, types that don't fit, and the like.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::compiler::DiagnosticSeverity;
use crate::json::Json;
use crate::sync::Held;

/// What Lyn adds to Rust, and what each is for.
const LYN_WORDS: [(&str, &str); 12] = [
    ("state", "Reactive state hook: let mut x = state(initial);"),
    ("context", "Shared island context: let mut theme = context(\"theme\", \"light\");"),
    ("live", "Loaded again when there is news: let mut items = live(\"items\", list_items());"),
    ("call", "A request and what became of it: let (data, status, error, loading, run, ..) = call(get(\"/api/items\"));"),
    ("is_allowed", "Granular RBAC check: is_allowed(\"tasks.create\")"),
    ("#[route(\"GET\", \"/path\")]", "Declare page or JSON endpoint route"),
    ("#[auth]", "Require authenticated user (fail-closed)"),
    ("#[permission(\"key\")]", "Declare RBAC Permission Object"),
    ("#[admin(group = \"General\", kind = \"table\")]", "Expose handler in /_lyn/admin"),
    ("#[rate_limit(max = 60, decay = 60)]", "Apply per-IP rate limit"),
    ("#[middleware(\"name\")]", "Run the setup's s.middleware(\"name\", ...) around it, after the other guards"),
    ("#[service(\"billing\")]", "Offload RPC to microservice in --split mode"),
];

pub struct LspServer {
    docs: BTreeMap<String, String>,
    shutdown: bool,
    /// The checks with `rustc`, if this server makes them
    host: Option<HostChecks>,
}

/// How long the editor is to be still before `rustc` checks, and how long a check may take at most (the first builds
/// lyn-rust too).
const QUIET: Duration = Duration::from_millis(400);
const LIMIT: Duration = Duration::from_secs(300);

/// The thread that has `rustc` check the open files, and how far each file has come.
struct HostChecks {
    jobs: Sender<Job>,
    /// For each file, how often it has changed, been opened or closed: a check of an older text says nothing
    turns: Arc<Mutex<BTreeMap<String, u64>>>,
}

struct Job {
    uri: String,
    turn: u64,
    /// What Lyn said about it, published again with what `rustc` says
    lyn: Vec<Json>,
    /// The open files, as the editor has them
    docs: BTreeMap<String, String>,
}

impl HostChecks {
    /// Starts the thread; what it publishes goes to `out`. A check may take `limit` at most.
    fn start(out: Sender<Json>, limit: Duration) -> Self {
        let (jobs, todo) = mpsc::channel::<Job>();
        let turns = Arc::new(Mutex::new(BTreeMap::new()));
        let seen = Arc::clone(&turns);
        thread::spawn(move || host_thread(&todo, &seen, &out, limit));
        Self { jobs, turns }
    }

    /// One more text of a file: the turn of it.
    fn changed(&self, uri: &str) -> u64 {
        let mut turns = self.turns.lock().held();
        let n = turns.entry(uri.to_string()).or_insert(0);
        *n += 1;
        *n
    }
}

fn host_thread(todo: &Receiver<Job>, turns: &Mutex<BTreeMap<String, u64>>, out: &Sender<Json>, limit: Duration) {
    // (that it can't check is said once, on stderr, which editors keep as the server's log)
    static SAID: AtomicBool = AtomicBool::new(false);
    while let Ok(first) = todo.recv() {
        let mut latest = BTreeMap::new();
        latest.insert(first.uri.clone(), first);
        while let Ok(j) = todo.recv_timeout(QUIET) {
            latest.insert(j.uri.clone(), j);
        }
        for (uri, job) in latest {
            let current = |turns: &BTreeMap<String, u64>| turns.get(&uri) == Some(&job.turn);
            if !current(&turns.lock().held()) {
                continue;
            }
            let open: BTreeMap<PathBuf, String> = job.docs.iter().map(|(u, t)| (path_of(u), t.clone())).collect();
            let found = match crate::native::run::rust_errors(&path_of(&uri), &open, limit) {
                Ok(found) => found,
                Err(crate::native::run::CannotCheck(why)) => {
                    if !SAID.swap(true, Ordering::Relaxed) {
                        eprintln!("[lynrs lsp] rustc does not check the files: {}", why);
                    }
                    continue;
                }
            };
            if found.is_empty() {
                continue;
            }
            let text = job.docs.get(&uri).map_or("", String::as_str);
            let mut all = job.lyn;
            all.extend(found.iter().map(|e| rustc_diagnostic(text, e)));
            let turns = turns.lock().held();
            if current(&turns) {
                let _ = out.send(publish(&uri, all));
            }
        }
    }
}

/// An error of `rustc` as the editor shows it: on what it marks, when that is in the line, or else on the line. (The
/// names that the browser's code of a closure uses are checked on the closure's first line: a name that is there only
/// once below it is shown where it is.)
fn rustc_diagnostic(text: &str, e: &crate::native::run::RustError) -> Json {
    let lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let n = e.line.saturating_sub(1).min(lines.len().saturating_sub(1));
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    // (where it is in a line, as a whole)
    let places = |line: &str| -> Vec<usize> {
        if e.snippet.trim().is_empty() {
            return Vec::new();
        }
        line.match_indices(e.snippet.as_str())
            .map(|(at, _)| at)
            .filter(|&at| {
                let (b, s) = (line.as_bytes(), e.snippet.as_bytes());
                !(word(s[0]) && at > 0 && word(b[at - 1])) && !(word(s[s.len() - 1]) && b.get(at + s.len()).is_some_and(|c| word(*c)))
            })
            .collect()
    };
    let here = places(lines.get(n).copied().unwrap_or(""));
    let found = match here.as_slice() {
        [at] => Some((n, *at)),
        [] => {
            let below: Vec<(usize, usize)> = lines.iter().enumerate().skip(n + 1).flat_map(|(i, l)| places(l).into_iter().map(move |at| (i, at))).collect();
            (below.len() == 1 && e.snippet.bytes().all(word)).then(|| below[0])
        }
        _ => None,
    };
    let (n, start, end) = match found {
        Some((n, at)) => (n, at, at + e.snippet.len()),
        None => {
            let line = lines.get(n).copied().unwrap_or("");
            (n, line.len() - line.trim_start().len(), line.trim_end().len())
        }
    };
    let line = lines.get(n).copied().unwrap_or("");
    let at = |c: usize| Json::from_pairs([("line", Json::Int(n as i64)), ("character", Json::Int(line[..c].encode_utf16().count() as i64))]);
    let mut item = Json::from_pairs([
        ("range", Json::from_pairs([("start", at(start)), ("end", at(end.max(start)))])),
        ("severity", Json::Int(1)),
        ("source", Json::from("rustc")),
        ("message", Json::from(e.message.as_str())),
    ]);
    if !e.code.is_empty() {
        item.insert("code", Json::from(e.code.as_str()));
    }
    item
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LspServer {
    /// A server of Lyn's own errors only.
    pub fn new() -> Self {
        Self {
            docs: BTreeMap::new(),
            shutdown: false,
            host: None,
        }
    }

    /// A server that has `rustc` check the files too: what it says later is sent to `out`.
    pub fn with_host_checks(out: Sender<Json>) -> Self {
        Self { host: Some(HostChecks::start(out, LIMIT)), ..Self::new() }
    }

    /// The same, with checks that may take `limit` at most.
    #[cfg(test)]
    fn with_host_checks_limit(out: Sender<Json>, limit: Duration) -> Self {
        Self { host: Some(HostChecks::start(out, limit)), ..Self::new() }
    }

    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let mut reader = BufReader::new(stdin.lock());
        // (one thread writes, as the checks publish what they find while a request is answered)
        let (out, outbox) = mpsc::channel::<Json>();
        let writer = thread::spawn(move || -> io::Result<()> {
            let stdout = io::stdout();
            let mut w = stdout.lock();
            for m in outbox {
                write_lsp_message(&mut w, &m)?;
            }
            Ok(())
        });
        if std::env::var("LYN_LSP_RUSTC").as_deref() != Ok("0") {
            self.host = Some(HostChecks::start(out.clone(), LIMIT));
        }

        while let Some(msg) = read_lsp_message(&mut reader)? {
            let responses = self.handle_message(&msg);
            for r in responses {
                if out.send(r).is_err() {
                    break;
                }
            }
            if msg.get("method").and_then(Json::as_str) == Some("exit") {
                break;
            }
        }
        self.host = None;
        drop(out);
        // (what is still to be said; a check that runs isn't waited for)
        if writer.is_finished() {
            return writer.join().unwrap_or(Ok(()));
        }
        thread::sleep(Duration::from_millis(50));
        Ok(())
    }

    /// Lyn's errors in a file, published now; and, when there are none, a check with `rustc` later.
    fn opened(&mut self, uri: String, text: String) -> Vec<Json> {
        self.docs.insert(uri.clone(), text.clone());
        let lyn = lyn_diagnostics(&uri, &text);
        if let Some(h) = &self.host {
            let turn = h.changed(&uri);
            if lyn.is_empty() {
                let _ = h.jobs.send(Job { uri: uri.clone(), turn, lyn: lyn.clone(), docs: self.docs.clone() });
            }
        }
        vec![publish(&uri, lyn)]
    }

    /// The word that a request is about.
    fn at(&self, params: &Json) -> Option<Word> {
        let uri = params.get("textDocument")?.get("uri")?.as_str()?;
        let text = self.docs.get(uri)?;
        let pos = params.get("position")?;
        let line_no = usize::try_from(pos.get("line")?.as_i64()?).ok()?;
        let column = usize::try_from(pos.get("character")?.as_i64()?).ok()?;
        let line = text.split('\n').nth(line_no)?;
        // (the protocol counts in UTF-16)
        let mut units = 0;
        let in_line = line.char_indices().find(|(_, c)| { let here = units; units += c.len_utf16(); here >= column }).map_or(line.len(), |(i, _)| i);
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        let start = line[..in_line].char_indices().rev().take_while(|(_, c)| is_word(*c)).last().map_or(in_line, |(i, _)| i);
        let end = in_line + line[in_line..].find(|c| !is_word(c)).unwrap_or(line.len() - in_line);
        let word = line[start..end].to_string();
        if word.is_empty() || line[..start].contains("//") && !line[..start].contains("://") {
            return None;
        }
        let before: usize = text.split('\n').take(line_no).map(|l| l.len() + 1).sum();
        Some(Word { attribute: line.trim_start().starts_with("#["), word, pos: before + start, uri: uri.into(), text: text.clone(), others: self.docs.clone() })
    }

    pub fn handle_message(&mut self, msg: &Json) -> Vec<Json> {
        let method = msg.get("method").and_then(Json::as_str).unwrap_or("");
        let id = msg.get("id").cloned();
        let params = msg.get("params").cloned().unwrap_or(Json::Null);

        match method {
            "initialize" => {
                let mut sync = Json::object();
                sync.insert("openClose", Json::Bool(true));
                sync.insert("change", Json::Int(1)); // Full sync
                let mut comp = Json::object();
                comp.insert(
                    "triggerCharacters",
                    Json::Array(vec![Json::from("<"), Json::from("#"), Json::from("."), Json::from(":")]),
                );
                let mut caps = Json::object();
                caps.insert("textDocumentSync", sync);
                caps.insert("completionProvider", comp);
                caps.insert("documentSymbolProvider", Json::Bool(true));
                caps.insert("hoverProvider", Json::Bool(true));
                caps.insert("definitionProvider", Json::Bool(true));

                let mut info = Json::object();
                info.insert("name", Json::from("lynrs-lsp"));
                info.insert("version", Json::from(env!("CARGO_PKG_VERSION")));

                let mut result = Json::object();
                result.insert("capabilities", caps);
                result.insert("serverInfo", info);
                vec![jsonrpc_result(id.unwrap_or(Json::Null), result)]
            }
            "shutdown" => {
                self.shutdown = true;
                vec![jsonrpc_result(id.unwrap_or(Json::Null), Json::Null)]
            }
            "textDocument/didOpen" => {
                if let Some(td) = params.get("textDocument") {
                    let uri = td.get("uri").and_then(Json::as_str).unwrap_or("").to_string();
                    let text = td.get("text").and_then(Json::as_str).unwrap_or("").to_string();
                    return self.opened(uri, text);
                }
                vec![]
            }
            "textDocument/didChange" => {
                let uri = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Json::as_str)
                    .unwrap_or("")
                    .to_string();
                if let Some(changes) = params.get("contentChanges").and_then(Json::as_array) {
                    if let Some(last) = changes.last().and_then(|c| c.get("text")).and_then(Json::as_str) {
                        return self.opened(uri, last.to_string());
                    }
                }
                vec![]
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Json::as_str)
                {
                    self.docs.remove(uri);
                    // (a check that is waiting says nothing, also when the file is opened again before it runs)
                    if let Some(h) = &self.host {
                        h.changed(uri);
                    }
                    // (the editor keeps a closed file's errors, rustc's too, until they are cleared)
                    return vec![publish(uri, Vec::new())];
                }
                vec![]
            }
            "textDocument/documentSymbol" => {
                let uri = params
                    .get("textDocument")
                    .and_then(|t| t.get("uri"))
                    .and_then(Json::as_str)
                    .unwrap_or("");
                let syms = if let Some(text) = self.docs.get(uri) {
                    crate::native::items::scan(uri, text)
                        .funcs
                        .into_iter()
                        .map(|f| {
                            let line0 = text[..f.at].matches('\n').count() as i64;
                            let mut pos = Json::object();
                            pos.insert("line", Json::Int(line0));
                            pos.insert("character", Json::Int(0));
                            let mut range = Json::object();
                            range.insert("start", pos.clone());
                            range.insert("end", pos);
                            let mut sym = Json::object();
                            let is_component = f.returns_markup();
                            sym.insert("name", Json::from(f.name));
                            sym.insert("kind", Json::Int(if is_component { 5 } else { 12 })); // Class vs Function
                            sym.insert("range", range.clone());
                            sym.insert("selectionRange", range);
                            sym
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                vec![jsonrpc_result(id.unwrap_or(Json::Null), Json::Array(syms))]
            }
            "textDocument/hover" => {
                let said = self.at(&params).and_then(|w| w.hover());
                let result = said.map_or(Json::Null, |text| Json::from_pairs([("contents", Json::from_pairs([("kind", Json::from("markdown")), ("value", Json::from(text))]))]));
                vec![jsonrpc_result(id.unwrap_or(Json::Null), result)]
            }
            "textDocument/definition" => {
                let places = self.at(&params).map(|w| w.definitions()).unwrap_or_default();
                let list = places.into_iter().map(|p| {
                    let at = |n: usize| Json::from_pairs([("line", Json::Int(p.line as i64)), ("character", Json::Int(n as i64))]);
                    Json::from_pairs([("uri", Json::from(p.uri.as_str())), ("range", Json::from_pairs([("start", at(0)), ("end", at(0))]))])
                });
                vec![jsonrpc_result(id.unwrap_or(Json::Null), Json::Array(list.collect()))]
            }
            "textDocument/completion" => {
                let items = LYN_WORDS;
                let arr: Vec<Json> = items
                    .iter()
                    .map(|(label, detail)| {
                        let mut m = Json::object();
                        m.insert("label", Json::from(*label));
                        m.insert("detail", Json::from(*detail));
                        m.insert("kind", Json::Int(3));
                        m
                    })
                    .collect();
                vec![jsonrpc_result(id.unwrap_or(Json::Null), Json::Array(arr))]
            }
            _ => {
                if let Some(req_id) = id {
                    vec![jsonrpc_result(req_id, Json::Null)]
                } else {
                    vec![]
                }
            }
        }
    }
}

fn path_of(uri: &str) -> PathBuf {
    PathBuf::from(crate::http::security::percent_decode(uri.strip_prefix("file://").unwrap_or(uri)).unwrap_or_else(|| uri.to_string()))
}

/// A name in a file that is open in the editor.
struct Word {
    word: String,
    /// Whether it is in a line like `#[auth]`
    attribute: bool,
    pos: usize,
    uri: String,
    text: String,
    /// The files as the editor has them
    others: BTreeMap<String, String>,
}

struct Place {
    uri: String,
    /// Its path in the project
    file: String,
    line: usize,
    /// The attributes and the first lines of it
    code: String,
    about: String,
}

impl Word {
    fn hover(&self) -> Option<String> {
        let lyn = LYN_WORDS.iter().find(|(label, _)| match label.strip_prefix("#[") {
            Some(rest) => self.attribute && rest.split(['(', ']']).next() == Some(self.word.as_str()),
            None => !self.attribute && *label == self.word,
        });
        let show = |code: &str| format!("```rust\n{}\n```", code);
        if let Some((_, about)) = lyn {
            return Some((*about).to_string());
        }
        if self.attribute {
            return None;
        }
        if let Some((_, code)) = self.local() {
            return Some(show(&code));
        }
        let all: Vec<String> = self.places().iter().map(|p| format!("{}\n{}{}:{}", show(&p.code), if p.about.is_empty() { String::new() } else { format!("{}\n\n", p.about) }, p.file, p.line + 1)).collect();
        (!all.is_empty()).then(|| all.join("\n\n---\n\n"))
    }

    fn definitions(&self) -> Vec<Place> {
        if self.attribute {
            return Vec::new();
        }
        match self.local() {
            Some((line, code)) => vec![Place { uri: self.uri.clone(), file: String::new(), line, code, about: String::new() }],
            None => self.places(),
        }
    }

    /// The `let` of this name above it in the same function, or its parameter: the line, and what it says.
    fn local(&self) -> Option<(usize, String)> {
        let file = crate::native::items::scan("", &self.text);
        let f = file.funcs.iter().find(|f| f.at <= self.pos && self.pos < f.body.end)?;
        let body = self.text.get(f.body.start..self.pos.max(f.body.start))?;
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        // (the word itself may be what the `let` is followed by)
        let declares = |line: &str| {
            let rest = line.trim_start().strip_prefix("let ")?;
            let names = rest.split(" = ").next()?.split(':').next()?;
            names.split(|c| !is_word(c)).any(|n| n == self.word).then(|| line.trim().to_string())
        };
        let first = self.text[..f.body.start].matches('\n').count();
        let whole: Vec<&str> = self.text.split('\n').collect();
        for i in (0..=body.matches('\n').count()).rev() {
            if let Some(code) = whole.get(first + i).and_then(|l| declares(l)) {
                return Some((first + i, code));
            }
        }
        // (a name with a dot or :: before it is something else's)
        let behind = self.text[..self.pos].trim_end();
        if behind.ends_with('.') || behind.ends_with("::") {
            return None;
        }
        let p = f.params.iter().find(|p| p.name == self.word)?;
        Some((self.text[..f.at].matches('\n').count(), format!("{}: {}", p.name, p.ty)))
    }

    /// Where the project has a function, component, type or constant of this name: in this file, or else in the others.
    fn places(&self) -> Vec<Place> {
        let path = path_of(&self.uri);
        let own = self.items_of(path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned()), &self.uri, &self.text, true);
        if !own.is_empty() {
            return own;
        }
        let Some(dir) = crate::native::run::project_of(&path) else { return Vec::new() };
        let Ok(config) = crate::native::settings::load(&dir) else { return Vec::new() };
        let open: BTreeMap<PathBuf, &String> = self.others.iter().map(|(u, t)| (path_of(u), t)).collect();
        let mut found = Vec::new();
        for (rel, text) in crate::native::run::sources(&dir, &config) {
            let at = dir.join(&rel);
            let text = open.get(&at).map_or(text, |t| t.to_string());
            let uri = format!("file://{}", at.to_string_lossy().split('/').map(crate::http::security::percent_encode_segment).collect::<Vec<_>>().join("/"));
            found.extend(self.items_of(rel, &uri, &text, false));
        }
        found
    }

    fn items_of(&self, file: String, uri: &str, text: &str, private: bool) -> Vec<Place> {
        if !text.contains(&self.word) {
            return Vec::new();
        }
        let f = crate::native::items::scan(&file, text);
        let funcs = f.funcs.iter().filter(|x| x.name == self.word && (x.is_pub || private)).map(|x| (x.at, x.body.start));
        let items = f.items.iter().filter(|x| x.name == self.word && (x.is_pub || private)).map(|x| {
            let rest = &text[x.at..];
            let end = match x.kind {
                "struct" | "enum" => rest.find(['{', ';']).map_or(rest.len(), |n| if rest.as_bytes()[n] == b'{' { n + rest[n..].find('}').map_or(0, |e| e + 1) } else { n }),
                _ => rest.find(['\n', ';']).unwrap_or(rest.len()),
            };
            (x.at, x.at + end)
        });
        funcs.chain(items).map(|(at, end)| {
            let line = text[..at].matches('\n').count();
            // What is right above it: its attributes, and what its comments say
            let (mut attributes, mut about) = (Vec::new(), Vec::new());
            for l in text[..at].lines().rev() {
                let l = l.trim();
                if l.starts_with("#[") {
                    attributes.insert(0, l);
                } else if let Some(c) = l.strip_prefix("//").filter(|_| !l.starts_with("//lyn:")) {
                    about.insert(0, c.trim_start_matches(['/', '!']).trim());
                } else {
                    break;
                }
            }
            let mut code = attributes.join("\n");
            if !code.is_empty() {
                code.push('\n');
            }
            code.push_str(text[at..end.max(at)].trim_end());
            Place { uri: uri.into(), file: file.clone(), line, code, about: about.join(" ") }
        }).collect()
    }
}

fn lyn_diagnostics(uri: &str, text: &str) -> Vec<Json> {
    let found = crate::native::run::check_file(&path_of(uri), text);
    found
        .into_iter()
        .map(|d| {
            let mut start = Json::object();
            start.insert("line", Json::Int(d.line.saturating_sub(1) as i64));
            start.insert("character", Json::Int(d.col.saturating_sub(1) as i64));
            let mut range = Json::object();
            range.insert("start", start.clone());
            range.insert("end", start);
            let mut item = Json::object();
            item.insert("range", range);
            item.insert(
                "severity",
                Json::Int(match d.severity {
                    DiagnosticSeverity::Error => 1,
                    DiagnosticSeverity::Warning => 2,
                    DiagnosticSeverity::Info => 3,
                }),
            );
            item.insert("code", Json::from(d.code));
            item.insert("source", Json::from("lynrs"));
            item.insert("message", Json::from(d.message));
            item
        })
        .collect()
}

fn publish(uri: &str, diags: Vec<Json>) -> Json {
    let mut params = Json::object();
    params.insert("uri", Json::from(uri));
    params.insert("diagnostics", Json::Array(diags));
    let mut notif = Json::object();
    notif.insert("jsonrpc", Json::from("2.0"));
    notif.insert("method", Json::from("textDocument/publishDiagnostics"));
    notif.insert("params", params);
    notif
}

fn jsonrpc_result(id: Json, result: Json) -> Json {
    let mut obj = Json::object();
    obj.insert("jsonrpc", Json::from("2.0"));
    obj.insert("id", id);
    obj.insert("result", result);
    obj
}

fn read_lsp_message<R: BufRead>(reader: &mut R) -> io::Result<Option<Json>> {
    let mut content_len: Option<usize> = None;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.strip_prefix("Content-Length:") {
            content_len = rest.trim().parse().ok();
        }
    }
    let Some(len) = content_len else {
        return Ok(None);
    };
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    // (a message that isn't JSON is passed over, not the end of the session)
    Ok(Some(Json::parse(&text).unwrap_or(Json::Null)))
}

fn write_lsp_message<W: Write>(writer: &mut W, msg: &Json) -> io::Result<()> {
    let body = msg.to_json_string();
    write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;

    #[test]
    fn lsp_handles_initialize_diagnostics_and_symbols() {
        let mut srv = LspServer::new();
        let init = Json::parse(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
        let res = srv.handle_message(&init);
        assert!(res[0].to_json_string().contains("lynrs-lsp"));

        let open = Json::parse(
            r#"{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{"textDocument":{"uri":"file:///a.lynrs","text":"pub fn App() -> Node { return (<div html={x}><span>bad</span></div>); }"}}}"#,
        )
        .unwrap();
        let diags = srv.handle_message(&open);
        assert!(diags[0].to_json_string().contains("LYNRS002"));
    }

    /// The diagnostics of a publish
    fn said(publish: &Json) -> Vec<(i64, i64, i64, String, String)> {
        let list = publish["params"]["diagnostics"].as_array().map(<[Json]>::to_vec).unwrap_or_default();
        list.iter()
            .map(|d| {
                let at = |p: &str, k: &str| d["range"][p][k].as_i64().unwrap_or(-1);
                (at("start", "line"), at("start", "character"), at("end", "character"), d["source"].as_str().unwrap_or("").to_string(), d["message"].as_str().unwrap_or("").to_string())
            })
            .collect()
    }

    #[test]
    fn rustc_says_what_lyn_does_not() {
        let dir = Temp::new("lyn lsp rustc");
        std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        let clean = "pub fn Index() -> Node {\n    let mut n = state(0);\n    let total = n * 2;\n    return (<div><p>{total}</p><button onClick={|| n += 1}>add</button></div>);\n}\n";
        let file = dir.join("ui/pages/index.lynrs");
        std::fs::write(&file, clean).unwrap();
        let uri = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
        let check = |text: &str| {
            let open = BTreeMap::from([(file.clone(), text.to_string())]);
            crate::native::run::rust_errors(&file, &open, LIMIT).unwrap_or_else(|e| panic!("{}", e.0))
        };

        // (c) a clean page: nothing
        assert!(check(clean).is_empty());
        // (a) a name that isn't declared: at its line, and on it
        let undefined = clean.replace("n * 2", "nosuchvar * 2");
        let found = check(&undefined);
        assert_eq!(found.len(), 1, "{:?}", found);
        assert_eq!((found[0].line, found[0].code.as_str(), found[0].message.as_str()), (3, "E0425", "cannot find value `nosuchvar` in this scope"));
        assert_eq!(said(&publish(&uri, vec![rustc_diagnostic(&undefined, &found[0])])), vec![(2, 16, 25, "rustc".into(), "cannot find value `nosuchvar` in this scope".into())]);
        // ... the type of what is given
        let found = check(&clean.replace("let total = n * 2;", "let total: String = n * 2;"));
        assert_eq!((found.len(), found[0].line, found[0].code.as_str()), (1, 3, "E0308"), "{:?}", found);
        // ... a name the browser's code of a closure reads: rustc says it of the closure's line, the editor shows it where it is
        let closure = "pub fn Index() -> Node {\n    let mut n = state(0);\n    let add = || {\n        n += nosuchvar;\n    };\n    return (<button onClick={add}>{n}</button>);\n}\n";
        let found = check(closure);
        assert_eq!(said(&publish(&uri, found.iter().map(|e| rustc_diagnostic(closure, e)).collect())), vec![(3, 13, 22, "rustc".into(), "cannot find value `nosuchvar` in this scope".into())]);

        // The server: Lyn's errors at once, then rustc's when there are none
        let (out, inbox) = mpsc::channel();
        let mut srv = LspServer::with_host_checks(out);
        let open = |srv: &mut LspServer, text: &str| {
            let doc = Json::from_pairs([("uri", Json::from(uri.as_str())), ("text", Json::from(text))]);
            srv.handle_message(&Json::from_pairs([("method", Json::from("textDocument/didOpen")), ("params", Json::from_pairs([("textDocument", doc)]))])).remove(0)
        };
        assert!(said(&open(&mut srv, &undefined)).is_empty());
        let later = inbox.recv_timeout(LIMIT).expect("rustc's errors");
        assert_eq!(said(&later), vec![(2, 16, 25, "rustc".into(), "cannot find value `nosuchvar` in this scope".into())]);
        // (b) a trailing `+`: Lyn's parser says it, at its line, and rustc isn't asked
        let plus = said(&open(&mut srv, &clean.replace("n * 2;", "n * 2 +;")));
        assert_eq!((plus.len(), plus[0].0, plus[0].3.as_str()), (1, 2, "lynrs"), "{:?}", plus);
        // (c) and a clean page: nothing, then or later
        assert!(said(&open(&mut srv, clean)).is_empty());
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        // A check of a text that has changed since says nothing
        open(&mut srv, &undefined);
        open(&mut srv, clean);
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        drop(srv);
    }

    #[test]
    fn lsp_says_what_a_name_is_and_where_it_comes_from() {
        let dir = Temp::new("lyn lsp");
        std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        std::fs::write(dir.join("ui/shop.lynrs"), "#[derive(Clone)]\npub struct Tea {\n    pub id: i64,\n}\n\n// What is in stock\n#[auth]\npub fn teas(most: i64) -> Vec<Tea> { vec![] }\n\nfn secret() -> i64 { 1 }\n").unwrap();
        let page = "#[auth]\npub fn Index() -> Node {\n    let mut é = state(\"ü𝄞\"); let mut list = state(teas(3));\n    let mut n = state(0);\n    return (<button onClick={|| n += secret()}>{n}</button>);\n}\n";
        std::fs::write(dir.join("ui/pages/index.lynrs"), page).unwrap();
        let uri = |f: &str| format!("file://{}/{f}", dir.to_string_lossy().replace(' ', "%20"));
        let mut srv = LspServer::new();
        let doc = Json::from_pairs([("uri", Json::from(uri("ui/pages/index.lynrs"))), ("text", Json::from(page))]);
        srv.handle_message(&Json::from_pairs([("method", Json::from("textDocument/didOpen")), ("params", Json::from_pairs([("textDocument", doc.clone())]))]));
        let mut ask = |what: &str, line: usize, of: &str| {
            let text = page.lines().nth(line).unwrap();
            let column = text[..text.find(of).unwrap()].encode_utf16().count() as i64 + 1;
            let pos = Json::from_pairs([("line", Json::Int(line as i64)), ("character", Json::Int(column))]);
            let params = Json::from_pairs([("textDocument", doc.clone()), ("position", pos)]);
            srv.handle_message(&Json::from_pairs([("id", Json::Int(1)), ("method", Json::from(what)), ("params", params)])).remove(0)["result"].clone()
        };
        let mut says = |line, of: &str| ask("textDocument/hover", line, of)["contents"]["value"].as_str().unwrap_or("").to_string();
        assert!(says(0, "auth").contains("authenticated"));
        assert!(says(2, "state").starts_with("Reactive state"));
        assert_eq!(says(2, "teas"), "```rust\n#[auth]\npub fn teas(most: i64) -> Vec<Tea>\n```\nWhat is in stock\n\nui/shop.lynrs:8");
        assert_eq!(says(4, "n}"), "```rust\nlet mut n = state(0);\n```");
        // A private function of another file isn't this one
        assert_eq!((says(4, "secret").as_str(), says(4, "button").as_str()), ("", ""));
        let there = ask("textDocument/definition", 2, "teas");
        assert_eq!((there[0]["uri"].as_str().unwrap(), there[0]["range"]["start"]["line"].as_i64()), (uri("ui/shop.lynrs").as_str(), Some(7)));
        assert_eq!(ask("textDocument/definition", 4, "n}")[0]["range"]["start"]["line"].as_i64(), Some(3));
    }

    /// Files of both extensions know each other, and a mistake is shown in either.
    #[test]
    fn lsp_reads_both_extensions() {
        let (dir, _, page) = project("both", "pub fn Index() -> Node {\n    return (<Tag />);\n}\n");
        std::fs::create_dir_all(dir.join("ui/components")).unwrap();
        let tag = dir.join("ui/components/tag.lrs");
        std::fs::write(&tag, "// A label\npub fn Tag() -> Node {\n    return (<i>x</i>);\n}\n").unwrap();
        let mut srv = LspServer::new();
        let open = |srv: &mut LspServer, uri: &str, text: &str| {
            let out = srv.handle_message(&message("textDocument/didOpen", Json::from_pairs([("textDocument", Json::from_pairs([("uri", Json::from(uri)), ("text", Json::from(text))]))])));
            out[0]["params"]["diagnostics"].as_array().unwrap().iter().map(|d| d["message"].as_str().unwrap().to_string()).collect::<Vec<_>>()
        };
        assert!(open(&mut srv, &page, &std::fs::read_to_string(dir.join("ui/pages/index.lynrs")).unwrap()).is_empty());
        let mut ask = |what: &str| {
            let params = Json::from_pairs([("textDocument", Json::from_pairs([("uri", Json::from(page.as_str()))])), ("position", Json::from_pairs([("line", Json::Int(1)), ("character", Json::Int(14))]))]);
            srv.handle_message(&Json::from_pairs([("id", Json::Int(1)), ("method", Json::from(what)), ("params", params)])).remove(0)["result"].clone()
        };
        let there = ask("textDocument/definition");
        assert!(there[0]["uri"].as_str().unwrap().ends_with("/ui/components/tag.lrs") && there[0]["range"]["start"]["line"].as_i64() == Some(1), "{}", there.to_json_string());
        assert!(ask("textDocument/hover")["contents"]["value"].as_str().unwrap().ends_with("ui/components/tag.lrs:2"));
        let uri = format!("file://{}", tag.to_string_lossy().replace(' ', "%20"));
        assert_eq!(open(&mut srv, &uri, "pub fn Tag() -> Node {\n    return (<i>x</b>);\n}\n").len(), 1);
    }

    /// A project in a new temporary folder, with `ui/pages/index.lynrs`: its folder, the page and its URI.
    fn project(name: &str, page: &str) -> (Temp, PathBuf, String) {
        let dir = Temp::new(&format!("lyn lsp {name}"));
        std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
        std::fs::write(dir.join("lyn.json"), "{}").unwrap();
        let file = dir.join("ui/pages/index.lynrs");
        std::fs::write(&file, page).unwrap();
        let uri = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
        (dir, file, uri)
    }

    fn message(method: &str, params: Json) -> Json {
        Json::from_pairs([("jsonrpc", Json::from("2.0")), ("method", Json::from(method)), ("params", params)])
    }

    fn doc(uri: &str) -> Json {
        Json::from_pairs([("textDocument", Json::from_pairs([("uri", Json::from(uri))]))])
    }

    const CLEAN: &str = "pub fn Index() -> Node {\n    let mut n = state(0);\n    let total = n * 2;\n    return (<div><p>{total}</p><button onClick={|| n += 1}>add</button></div>);\n}\n";

    fn error(line: usize, snippet: &str, code: &str) -> crate::native::run::RustError {
        crate::native::run::RustError { file: "ui/pages/index.lynrs".into(), line, code: code.into(), message: "m".into(), text: String::new(), snippet: snippet.into() }
    }

    /// Where an error of rustc is shown: odd lines and snippets, without running rustc.
    #[test]
    fn rustc_errors_are_shown_on_what_they_mark() {
        let place = |text: &str, e: &crate::native::run::RustError| {
            let d = rustc_diagnostic(text, e);
            let at = |p: &str, k: &str| d["range"][p][k].as_i64().unwrap_or(-1);
            (at("start", "line"), at("start", "character"), at("end", "character"), d["code"].as_str().map(str::to_string))
        };
        // Once in its line: on it, in UTF-16 units ("é" is 1, "😀" is 2)
        assert_eq!(place("let a = \"é😀\" + nosuch;\n", &error(1, "nosuch", "E0425")), (0, 16, 22, Some("E0425".into())));
        // A name inside another word isn't it
        assert_eq!(place("    nosuchvar + nosuch\n", &error(1, "nosuch", "")), (0, 16, 22, None));
        // Twice in its line, or nothing marked: the whole line, without its indent
        assert_eq!(place("    nosuch + nosuch  \n", &error(1, "nosuch", "")).1, 4);
        assert_eq!(place("    nosuch + nosuch  \n", &error(1, "nosuch", "")).2, 19);
        assert_eq!(place("    let x = 1;\n", &error(1, "  ", "")), (0, 4, 14, None));
        // Windows line endings: the \r isn't in the line
        assert_eq!(place("a\r\n    nosuch;\r\n", &error(2, "nosuch", "")), (1, 4, 10, None));
        assert_eq!(place("a\r\n    let x = 1;\r\n", &error(2, "zzz", "")), (1, 4, 14, None));
        // Not in its line: once below it (a closure's body), there; more than once, or not a name, the line
        let closure = "let add = || {\n    n += nosuch;\n};\n";
        assert_eq!(place(closure, &error(1, "nosuch", "")), (1, 9, 15, None));
        assert_eq!(place("let add = || {\n    nosuch;\n    nosuch;\n};\n", &error(1, "nosuch", "")), (0, 0, 14, None));
        assert_eq!(place("let add = || {\n    a + b;\n};\n", &error(1, "a + b", "")), (0, 0, 14, None));
        // A line past the end: the last one
        assert_eq!(place("one\ntwo", &error(9, "two", "")), (1, 0, 3, None));
        assert_eq!(place("", &error(3, "x", "")), (0, 0, 0, None));
    }

    /// What `rust_errors` checks: only this file's errors, with the editor's text of the open files.
    #[test]
    fn rustc_checks_the_project_with_the_open_files() {
        // (a server function: the browser's code is Lyn's to check)
        let page = format!("{}pub fn save() -> i64 {{\n    helper(1)\n}}\n", CLEAN);
        let (dir, file, _) = project("files", &page);
        let check = |open: &BTreeMap<PathBuf, String>| crate::native::run::rust_errors(&file, open, LIMIT).unwrap_or_else(|e| panic!("{}", e.0));
        let data = dir.join("ui/data.lynrs");
        std::fs::write(&data, "pub fn other() -> i64 {\n    1\n}\n").unwrap();
        // The function is only in the editor's unsaved text of another file: found
        let unsaved = BTreeMap::from([(file.clone(), page.clone()), (data.clone(), "pub fn helper(n: i64) -> i64 {\n    n * 2\n}\n".into())]);
        assert_eq!(check(&unsaved).len(), 0);
        // ... and not, as it is on disk
        let alone = BTreeMap::from([(file.clone(), page.clone())]);
        let found = check(&alone);
        assert_eq!((found.len(), found.first().map(|e| (e.line, e.code.as_str()))), (1, Some((7, "E0425"))), "{:?}", found);
        // An error in another file is that file's, not this one's
        let broken = BTreeMap::from([(file.clone(), page.clone()), (data.clone(), "pub fn helper(n: i64) -> i64 {\n    n * nosuch\n}\n".into())]);
        assert_eq!(check(&broken).len(), 0);
        // Lyn's own error in another file: rustc isn't asked
        std::fs::write(dir.join("ui/bad.lynrs"), "pub fn Bad() -> Node {\n    return (<div html={x}><span>bad</span></div>);\n}\n").unwrap();
        assert_eq!(check(&alone).len(), 0);
        std::fs::remove_file(dir.join("ui/bad.lynrs")).unwrap();
        // A check that takes too long is stopped, and says it can't check (no time at all: a Cargo that has nothing to
        // do again ends in a few milliseconds)
        let slow = crate::native::run::rust_errors(&file, &alone, Duration::ZERO).map(|_| ()).unwrap_err();
        assert!(slow.0.contains("took more than 0 s"), "{}", slow.0);
        // A file that isn't one of the project's sources: only when it is open
        let notes = dir.join("notes.lynrs");
        assert_eq!(crate::native::run::rust_errors(&notes, &alone, LIMIT).map(|f| f.len()).ok(), Some(0));
        let open = BTreeMap::from([(notes.clone(), "pub fn x() -> i64 {\n    nosuch\n}\n".to_string())]);
        assert_eq!(crate::native::run::rust_errors(&notes, &open, LIMIT).map(|f| f.len()).ok(), Some(1));
        // Outside any project, or with a lyn.json that can't be read: nothing to check
        let outside = std::env::temp_dir().join("lyn-no-project-here").join("page.lynrs");
        assert_eq!(crate::native::run::rust_errors(&outside, &alone, LIMIT).map(|f| f.len()).ok(), Some(0));
        std::fs::write(dir.join("lyn.json"), "{ not json").unwrap();
        assert_eq!(crate::native::run::rust_errors(&file, &alone, LIMIT).map(|f| f.len()).ok(), Some(0));
    }

    /// The server's flow around the checks: change, close, a check that can't run.
    #[test]
    fn checks_follow_changes_and_closes() {
        let undefined = CLEAN.replace("n * 2", "nosuchvar * 2");
        let (_dir, _, uri) = project("flow", CLEAN);
        let (out, inbox) = mpsc::channel();
        let mut srv = LspServer::with_host_checks(out);
        let open = |srv: &mut LspServer, text: &str| {
            let d = Json::from_pairs([("uri", Json::from(uri.as_str())), ("text", Json::from(text))]);
            srv.handle_message(&message("textDocument/didOpen", Json::from_pairs([("textDocument", d)])))
        };
        let change = |srv: &mut LspServer, texts: &[&str]| {
            let changes = Json::Array(texts.iter().map(|t| Json::from_pairs([("text", Json::from(*t))])).collect());
            srv.handle_message(&message("textDocument/didChange", Json::from_pairs([("textDocument", doc(&uri)["textDocument"].clone()), ("contentChanges", changes)])))
        };
        let close = |srv: &mut LspServer| srv.handle_message(&message("textDocument/didClose", doc(&uri)));
        assert!(said(&open(&mut srv, &undefined)[0]).is_empty());
        // Closed before the check: it says nothing; the close clears what the editor shows
        let closed = close(&mut srv);
        assert_eq!((closed[0]["method"].as_str(), said(&closed[0]).len()), (Some("textDocument/publishDiagnostics"), 0));
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        // Closed and opened again, clean, before the check of the old text runs: nothing
        open(&mut srv, &undefined);
        close(&mut srv);
        open(&mut srv, CLEAN);
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        // Changes: the last text of a change counts, and only the last change is checked
        assert!(said(&change(&mut srv, &["old", &undefined.replace("nosuchvar", "nosuchva1")])[0]).is_empty());
        change(&mut srv, &["old", &undefined]);
        let later = inbox.recv_timeout(LIMIT).expect("rustc's errors");
        assert_eq!(said(&later), vec![(2, 16, 25, "rustc".into(), "cannot find value `nosuchvar` in this scope".into())]);
        assert!(inbox.recv_timeout(QUIET * 5).is_err());
        // Closed and opened again: a check of the text before it is stale, also one that is running then
        let turn = |srv: &LspServer| srv.host.as_ref().and_then(|h| h.turns.lock().unwrap().get(&uri).copied());
        let before = turn(&srv);
        close(&mut srv);
        open(&mut srv, CLEAN);
        assert!(turn(&srv) > before, "{:?} {:?}", turn(&srv), before);
        assert!(inbox.recv_timeout(QUIET * 5).is_err());
        // A change without text is passed over
        assert!(change(&mut srv, &[]).is_empty());
        assert!(srv.handle_message(&message("textDocument/didChange", Json::object())).is_empty());
        assert!(srv.handle_message(&message("textDocument/didClose", Json::object())).is_empty());
        drop(srv);

        // A check that can't run says nothing (and the log says why, once)
        let (out, inbox) = mpsc::channel();
        let mut srv = LspServer::with_host_checks_limit(out, Duration::ZERO);
        open(&mut srv, &undefined);
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        open(&mut srv, &undefined.replace("nosuchvar", "nosuchva2"));
        assert!(inbox.recv_timeout(QUIET * 10).is_err());
        drop(srv);
    }

    /// The protocol's other requests, and the frames of stdio.
    #[test]
    fn the_protocols_other_requests() {
        let (_dir, _, uri) = project("requests", CLEAN);
        let mut srv = LspServer::default();
        let ask = |srv: &mut LspServer, method: &str, params: Json| {
            srv.handle_message(&Json::from_pairs([("jsonrpc", Json::from("2.0")), ("id", Json::Int(7)), ("method", Json::from(method)), ("params", params)])).remove(0)
        };
        let init = ask(&mut srv, "initialize", Json::object());
        assert_eq!(init["result"]["serverInfo"]["version"].as_str(), Some(env!("CARGO_PKG_VERSION")));
        // Symbols of an open file; none of one that isn't
        let d = Json::from_pairs([("uri", Json::from(uri.as_str())), ("text", Json::from(CLEAN))]);
        srv.handle_message(&message("textDocument/didOpen", Json::from_pairs([("textDocument", d)])));
        let symbols = ask(&mut srv, "textDocument/documentSymbol", doc(&uri));
        assert_eq!((symbols["result"][0]["name"].as_str(), symbols["result"][0]["kind"].as_i64()), (Some("Index"), Some(5)));
        let helper = Json::from_pairs([("uri", Json::from("file:///x.lynrs")), ("text", Json::from("pub fn helper() -> i64 {\n    1\n}\n"))]);
        srv.handle_message(&message("textDocument/didOpen", Json::from_pairs([("textDocument", helper)])));
        assert_eq!(ask(&mut srv, "textDocument/documentSymbol", doc("file:///x.lynrs"))["result"][0]["kind"].as_i64(), Some(12));
        assert_eq!(ask(&mut srv, "textDocument/documentSymbol", doc("file:///none.lynrs"))["result"].as_array().map(<[Json]>::len), Some(0));
        assert_eq!(ask(&mut srv, "textDocument/documentSymbol", Json::Null)["result"].as_array().map(<[Json]>::len), Some(0));
        // Completion: Lyn's words
        let words = ask(&mut srv, "textDocument/completion", Json::Null);
        assert_eq!(words["result"].as_array().map(<[Json]>::len), Some(LYN_WORDS.len()));
        // Hover and definition without a file or a word: nothing
        assert_eq!(ask(&mut srv, "textDocument/hover", Json::Null)["result"], Json::Null);
        assert_eq!(ask(&mut srv, "textDocument/definition", Json::Null)["result"].as_array().map(<[Json]>::len), Some(0));
        // Others: null for a request, nothing for a notification
        assert_eq!(ask(&mut srv, "workspace/symbol", Json::Null)["result"], Json::Null);
        assert!(srv.handle_message(&message("$/cancelRequest", Json::Null)).is_empty());
        assert!(srv.handle_message(&message("textDocument/didOpen", Json::Null)).is_empty());
        assert_eq!(ask(&mut srv, "shutdown", Json::Null)["result"], Json::Null);
        assert!(srv.shutdown);

        // Frames: one after another, a body that isn't JSON passed over, the end of the input
        let frame = |body: &str| format!("Content-Length: {}\r\n\r\n{}", body.len(), body);
        let input = [frame(r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#), frame("{not json"), frame(r#"{"jsonrpc":"2.0","id":2,"method":"shutdown"}"#)].concat();
        let mut reader = io::Cursor::new(input.into_bytes());
        assert_eq!(read_lsp_message(&mut reader).unwrap().unwrap()["id"].as_i64(), Some(1));
        assert_eq!(read_lsp_message(&mut reader).unwrap(), Some(Json::Null));
        assert_eq!(read_lsp_message(&mut reader).unwrap().unwrap()["id"].as_i64(), Some(2));
        assert_eq!(read_lsp_message(&mut reader).unwrap(), None);
        assert_eq!(read_lsp_message(&mut io::Cursor::new(b"X-Other: 1\r\n\r\n".to_vec())).unwrap(), None);
        let mut written = Vec::new();
        write_lsp_message(&mut written, &Json::from_pairs([("id", Json::Int(3))])).unwrap();
        assert_eq!(String::from_utf8(written).unwrap(), "Content-Length: 8\r\n\r\n{\"id\":3}");
    }
}
