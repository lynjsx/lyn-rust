//! Built-in LSP 3.17 stdio Language Server (`lynrs lsp`) for `.lynrs` files.
//! Supports `initialize`, `didOpen`, `didChange`, `didClose` (publishing live compile diagnostics),
//! `completion`, `hover`, `definition` and `documentSymbol` across VS Code, Neovim, Zed, Helix, and Sublime.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Write};
use std::path::PathBuf;

use crate::compiler::DiagnosticSeverity;
use crate::json::Json;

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
}

impl Default for LspServer {
    fn default() -> Self {
        Self::new()
    }
}

impl LspServer {
    pub fn new() -> Self {
        Self {
            docs: BTreeMap::new(),
            shutdown: false,
        }
    }

    pub fn run_stdio(&mut self) -> io::Result<()> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = stdout.lock();

        while let Some(msg) = read_lsp_message(&mut reader)? {
            let responses = self.handle_message(&msg);
            for r in responses {
                write_lsp_message(&mut writer, &r)?;
            }
            if msg.get("method").and_then(Json::as_str) == Some("exit") {
                break;
            }
        }
        Ok(())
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
                    self.docs.insert(uri.clone(), text.clone());
                    return vec![publish_diagnostics(&uri, &text)];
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
                        self.docs.insert(uri.clone(), last.to_string());
                        return vec![publish_diagnostics(&uri, last)];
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

fn publish_diagnostics(uri: &str, text: &str) -> Json {
    let found = crate::native::run::check_file(&path_of(uri), text);
    let diags: Vec<Json> = found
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
        .collect();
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
    Ok(Json::parse(&text).ok())
}

fn write_lsp_message<W: Write>(writer: &mut W, msg: &Json) -> io::Result<()> {
    let body = msg.to_json_string();
    write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn lsp_says_what_a_name_is_and_where_it_comes_from() {
        let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("lyn lsp {}", crate::crypto::random_hex(6).unwrap()));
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
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
