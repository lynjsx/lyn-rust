//! The component graph that Lyn Studio draws: every component with its props, the components it renders (and the props
//! it gives them), the pages and the layouts around them, and the contexts each component reads or writes: shared
//! browser state (`context("cart", vec![])`) and the request's values on the server (`req.context("plan")`).
//!
//! It is read from the compiler's own work: `items.rs` finds the functions and their parameters, `parse.rs` the markup,
//! `scope.rs` the contexts and every place that changes them, and `codegen.rs` the pages and their layouts.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use super::ast::*;
use super::codegen::{known_of, translate, App};
use super::emit::line_of;
use super::items::Func;
use super::parse::is_ident_byte;
use super::run::{pages_dir, sources};
use super::scope::Scope;
use super::ty::generic;
use crate::compiler::LynConfig;
use crate::json::Json;

/// The graph of the project in `dir`, as `GET /_lyn/studio/api/graph` answers it.
pub fn graph(dir: &Path) -> Json {
    let config = LynConfig::load(dir);
    let setup = config.bootstrap.as_ref().and_then(|b| std::fs::read_to_string(dir.join(b)).ok().map(|t| (b.clone(), t)));
    graph_of(sources(dir, &config), &pages_dir(&config), setup)
}

/// The graph of these sources (each file's path and text). `setup`: the path and the text of the app's setup file.
pub fn graph_of(sources: Vec<(String, String)>, pages_dir: &str, setup: Option<(String, String)>) -> Json {
    let app: App = translate(sources, pages_dir);
    let known = known_of(&app.files, &mut Vec::new());
    let files = &app.files;

    // The components: functions with markup whose name starts with a capital. One whose body couldn't be read is left out
    let mut comps: Vec<(usize, &Func)> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        for func in f.funcs.iter().filter(|x| x.code.is_some() && x.name.starts_with(|c: char| c.is_ascii_uppercase())) {
            comps.push((i, func));
        }
    }
    let mut times: HashMap<&str, usize> = HashMap::new();
    for (_, func) in &comps {
        *times.entry(func.name.as_str()).or_default() += 1;
    }
    // A component is known by its name; two of one name (not `pub`, in two files) by their file too
    let id_of = |i: usize, func: &Func| if times[func.name.as_str()] > 1 { format!("{}::{}", files[i].path, func.name) } else { func.name.clone() };
    // `<Card>` in a file: the file's own Card, or the `pub` one of another file
    let resolve = |i: usize, tag: &str| -> Option<String> {
        let name = tag.rsplit("::").next().unwrap_or(tag);
        comps
            .iter()
            .find(|(j, f)| *j == i && f.name == name)
            .or_else(|| comps.iter().find(|(_, f)| f.name == name && f.is_pub))
            .map(|(j, f)| id_of(*j, f))
    };

    let mut pages: HashMap<(usize, &str), (&str, Vec<String>)> = HashMap::new();
    for (k, p) in app.pages.iter().enumerate() {
        let around = app.page_layouts.get(k).map_or(vec![], |l| l.iter().filter_map(|n| app.layouts.get(*n)).filter_map(|l| resolve(l.file, &l.name)).collect());
        pages.entry((p.file, p.name.as_str())).or_insert((p.path.as_str(), around));
    }
    let is_layout = |i: usize, name: &str| app.layouts.iter().any(|l| l.file == i && l.name == name);

    let mut contexts: BTreeMap<String, Context> = BTreeMap::new();
    let mut components = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let src = f.source.as_str();
        for func in &f.funcs {
            let body = &src[func.body.start.min(src.len())..func.body.end.min(src.len())];
            let comp = func.code.is_some() && func.name.starts_with(|c: char| c.is_ascii_uppercase());
            let who = if comp { id_of(i, func) } else { func.name.clone() };
            // The request's values on the server: any function can read them
            let server = server_reads(body);
            for key in &server {
                use_context(&mut contexts, "server", key, &who, false, None);
            }
            if !comp {
                continue;
            }
            let code = func.code.as_ref().unwrap();

            let mut renders: Vec<(usize, Json)> = Vec::new();
            code.exprs(&mut |e| component_tags(e, &mut |el| {
                let mut props: Vec<String> = Vec::new();
                for a in &el.attrs {
                    if !props.contains(&a.name) {
                        props.push(a.name.clone());
                    }
                }
                if !el.children.is_empty() && !props.iter().any(|p| p == "children") {
                    props.push("children".into());
                }
                renders.push((el.span.start, Json::from_pairs([
                    ("component", resolve(i, &el.tag).map_or(Json::Null, Json::from)),
                    ("tag", Json::from(el.tag.as_str())),
                    ("props", Json::Array(props.into_iter().map(Json::from).collect())),
                    ("line", Json::from(line_of(src, el.span.start))),
                ])));
            }));
            renders.sort_by_key(|r| r.0);

            // Shared browser state: `let mut cart = context("cart", vec![]);`, written where the compiler sees it change
            let mut uses = Vec::new();
            let scope = Scope::new(&known.types, func, src);
            for d in scope.decls.iter().filter(|d| d.context.is_some()) {
                let key = d.context.clone().unwrap();
                let default = context_default(code, d.pos, src);
                let write = !d.writes.is_empty();
                use_context(&mut contexts, "client", &key, &who, false, default);
                if write {
                    use_context(&mut contexts, "client", &key, &who, true, None);
                }
                uses.push(Json::from_pairs([
                    ("id", Json::from(format!("client:{}", key))),
                    ("key", Json::from(key.as_str())),
                    ("kind", Json::from("client")),
                    ("access", Json::from(if write { "write" } else { "read" })),
                    ("variable", Json::from(d.name.as_str())),
                ]));
            }
            for key in &server {
                uses.push(Json::from_pairs([
                    ("id", Json::from(format!("server:{}", key))),
                    ("key", Json::from(key.as_str())),
                    ("kind", Json::from("server")),
                    ("access", Json::from("read")),
                ]));
            }

            let page = pages.get(&(i, func.name.as_str()));
            let kind = if page.is_some() { "page" } else if is_layout(i, &func.name) { "layout" } else { "component" };
            let props = func.params.iter().map(|p| {
                let optional = generic(p.ty.trim()).0.trim() == "Option";
                Json::from_pairs([
                    ("name", Json::from(p.name.as_str())),
                    ("type", Json::from(p.ty.as_str())),
                    ("required", Json::Bool(!optional)),
                    // (Rust has no default values: one left out of an `Option` is `None`)
                    ("default", if optional { Json::from("None") } else { Json::Null }),
                ])
            });
            components.push((f.path.clone(), line_of(src, name_at(src, func)), Json::from_pairs([
                ("id", Json::from(who.as_str())),
                ("name", Json::from(func.name.as_str())),
                ("file", Json::from(f.path.as_str())),
                ("line", Json::from(line_of(src, name_at(src, func)))),
                ("kind", Json::from(kind)),
                ("route", page.map_or(Json::Null, |p| Json::from(p.0))),
                ("layouts", Json::Array(page.map_or(vec![], |p| p.1.iter().map(|l| Json::from(l.as_str())).collect()))),
                ("props", Json::Array(props.collect())),
                ("renders", Json::Array(renders.into_iter().map(|r| r.1).collect())),
                ("contexts", Json::Array(uses)),
            ])));
        }
    }

    // What the setup gives every request: `s.context(...)` is the first value of a shared context (and the server can
    // read it too), `s.server_context(...)` is the server's alone
    if let Some((path, text)) = &setup {
        for (key, server_only) in setup_contexts(text) {
            if server_only {
                use_context(&mut contexts, "server", &key, path, true, None);
            } else {
                use_context(&mut contexts, "client", &key, path, true, None);
                if contexts.contains_key(&format!("server:{}", key)) {
                    use_context(&mut contexts, "server", &key, path, true, None);
                }
            }
        }
    }

    let problems = files.iter().flat_map(|f| {
        f.errors.iter().map(move |e| Json::from_pairs([("file", Json::from(f.path.as_str())), ("line", Json::from(line_of(&f.source, e.at))), ("message", Json::from(e.message.as_str()))]))
    });
    components.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    Json::from_pairs([
        ("components", Json::Array(components.into_iter().map(|c| c.2).collect())),
        ("contexts", Json::Array(contexts.into_values().map(Context::json).collect())),
        ("problems", Json::Array(problems.collect())),
    ])
}

struct Context {
    id: String,
    key: String,
    kind: &'static str,
    default: Option<String>,
    readers: Vec<String>,
    writers: Vec<String>,
}

impl Context {
    fn json(self) -> Json {
        let list = |v: Vec<String>| Json::Array(v.into_iter().map(Json::from).collect());
        Json::from_pairs([
            ("id", Json::from(self.id)),
            ("key", Json::from(self.key)),
            ("kind", Json::from(self.kind)),
            ("default", self.default.map_or(Json::Null, Json::from)),
            ("readers", list(self.readers)),
            ("writers", list(self.writers)),
        ])
    }
}

fn use_context(all: &mut BTreeMap<String, Context>, kind: &'static str, key: &str, who: &str, write: bool, default: Option<String>) {
    let id = format!("{}:{}", kind, key);
    let c = all.entry(id.clone()).or_insert_with(|| Context { id, key: key.into(), kind, default: None, readers: vec![], writers: vec![] });
    if c.default.is_none() {
        c.default = default;
    }
    let list = if write { &mut c.writers } else { &mut c.readers };
    if !list.iter().any(|w| w == who) {
        list.push(who.into());
    }
}

/// Where the function's name is: after `fn`.
fn name_at(src: &str, func: &Func) -> usize {
    let head = &src[func.at.min(src.len())..func.body.start.min(src.len())];
    head.find(&format!("fn {}", func.name)).map_or(func.at, |n| func.at + n + 3)
}

/// Calls `visit` for every component tag in `e`, nested ones (in attributes, in `{...}`, in closures) included.
fn component_tags<'a>(e: &'a Expr, visit: &mut dyn FnMut(&'a Element)) {
    if let Kind::Jsx(el) = &e.kind {
        element_tags(el, visit);
        return;
    }
    e.children(&mut |x| component_tags(x, visit));
}

fn element_tags<'a>(el: &'a Element, visit: &mut dyn FnMut(&'a Element)) {
    if el.component {
        visit(el);
    }
    for a in &el.attrs {
        if let AttrValue::Expr(e) = &a.value {
            component_tags(e, visit);
        }
    }
    for c in &el.children {
        match c {
            Child::Element(x) => element_tags(x, visit),
            Child::Expr(e) => component_tags(e, visit),
            Child::Text(..) => {}
        }
    }
}

/// The first value of the context declared at `pos`, as written: `vec![]` of `context("cart", vec![])`.
fn context_default(code: &Block, pos: usize, src: &str) -> Option<String> {
    code.stmts.iter().find(|s| s.span.start == pos).and_then(|s| match &s.kind {
        StmtKind::Let(_, _, Some(e), _) => match &e.bare().kind {
            Kind::Call(_, args) if args.len() == 2 => Some(src[args[1].span.start..args[1].span.end].trim().to_string()),
            _ => None,
        },
        _ => None,
    })
}

/// The names in `.context("plan")` and `.context::<String>("plan")`: the request's values that the code reads.
fn server_reads(code: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (key, _) in calls(code, ".context") {
        if !out.contains(&key) {
            out.push(key);
        }
    }
    out
}

/// What the setup gives: each name, and whether it is the server's alone (`s.server_context`).
fn setup_contexts(code: &str) -> Vec<(String, bool)> {
    let mut all: Vec<(usize, String, bool)> = calls(code, ".context").into_iter().map(|(k, at)| (at, k, false)).collect();
    all.extend(calls(code, ".server_context").into_iter().map(|(k, at)| (at, k, true)));
    all.sort();
    let mut out: Vec<(String, bool)> = Vec::new();
    for (_, key, server) in all {
        if !out.contains(&(key.clone(), server)) {
            out.push((key, server));
        }
    }
    out
}

/// Calls of the method `.name(...)` (with or without `::<T>`) whose first argument is a text in quotes: the text, and
/// where the call is. Comments are left out.
fn calls(code: &str, name: &str) -> Vec<(String, usize)> {
    let b = code.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(n) = code[from..].find(name) {
        let at = from + n;
        from = at + name.len();
        let line = &code[code[..at].rfind('\n').map_or(0, |l| l + 1)..at];
        if line.contains("//") || b.get(from).is_some_and(|c| is_ident_byte(*c)) {
            continue;
        }
        let mut i = skip_ws(b, from);
        if code[i..].starts_with("::<") {
            let mut depth = 0;
            i += 2;
            while i < b.len() {
                match b[i] {
                    b'<' => depth += 1,
                    b'>' => depth -= 1,
                    b'(' | b';' | b'{' => break,
                    _ => {}
                }
                i += 1;
                if depth == 0 {
                    break;
                }
            }
            i = skip_ws(b, i);
        }
        if b.get(i) != Some(&b'(') {
            continue;
        }
        i = skip_ws(b, i + 1);
        if b.get(i) != Some(&b'"') {
            continue;
        }
        if let Some(end) = code[i + 1..].find('"') {
            let key = &code[i + 1..i + 1 + end];
            if !key.is_empty() && !key.contains('\\') {
                out.push((key.to_string(), at));
            }
        }
    }
    out
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(files: &[(&str, &str)]) -> Vec<(String, String)> {
        files.iter().map(|(p, t)| (p.to_string(), t.to_string())).collect()
    }

    fn find<'a>(list: &'a Json, id: &str) -> &'a Json {
        list.as_array().unwrap().iter().find(|c| c["id"].as_str() == Some(id)).unwrap_or_else(|| panic!("no {id} in {}", list.to_json_string()))
    }

    const CARD: &str = "// ui/components/card.lynrs\npub fn Card(title: &str, count: Option<i64>, children: Node, req: &Request) -> Node {\n    let plan: String = req.context(\"plan\").unwrap_or_default();\n    return (<div><h2>{title}</h2>{children}</div>);\n}\n\npub fn Unused() -> Node {\n    return (<p>x</p>);\n}\n";
    const LAYOUT: &str = "pub fn Layout(children: Node) -> Node {\n    let mut cart: Vec<i64> = context(\"cart\", vec![]);\n    return (<main><span>{cart.len()}</span>{children}</main>);\n}\n";
    const INDEX: &str = "pub fn Index(req: &Request) -> Node {\n    let mut cart: Vec<i64> = context(\"cart\", vec![]);\n    let items = vec![1, 2];\n    return (\n        <section>\n            <Card title=\"Cart\" count={cart.len() as i64} req={req}>\n                <button onClick={|| cart.push(1)}>Add</button>\n            </Card>\n            {items.iter().map(|i| (<Card title={i.to_string()} req={req}></Card>)).collect::<Vec<_>>()}\n            <Missing />\n        </section>\n    );\n}\n";
    const SETUP: &str = "pub fn setup(s: &mut Setup) -> Result<(), String> {\n    // s.context(\"commented\", |_| 1);\n    s.server_context(\"plan\", |req| \"free\");\n    s.context(\"theme\", |req| \"light\");\n    Ok(())\n}\n";

    /// Props, what renders what (with the props given), pages, layouts and contexts.
    #[test]
    fn draws_the_components_of_a_project() {
        let files = [("ui/components/card.lynrs", CARD), ("ui/pages/layout.lynrs", LAYOUT), ("ui/pages/index.lynrs", INDEX)];
        let g = graph_of(src(&files), "ui/pages", Some(("setup.rs".into(), SETUP.into())));
        assert_eq!(g["problems"].to_json_string(), "[]");
        let ids: Vec<&str> = g["components"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["Card", "Unused", "Index", "Layout"], "by file, then line");

        let card = find(&g["components"], "Card");
        assert_eq!((card["kind"].as_str(), card["file"].as_str(), card["line"].as_i64()), (Some("component"), Some("ui/components/card.lynrs"), Some(2)));
        assert_eq!(
            card["props"].to_json_string(),
            r#"[{"name":"title","type":"&str","required":true,"default":null},{"name":"count","type":"Option<i64>","required":false,"default":"None"},{"name":"children","type":"Node","required":true,"default":null},{"name":"req","type":"&Request","required":true,"default":null}]"#
        );
        assert_eq!(card["contexts"].to_json_string(), r#"[{"id":"server:plan","key":"plan","kind":"server","access":"read"}]"#);

        let index = find(&g["components"], "Index");
        assert_eq!((index["kind"].as_str(), index["route"].as_str()), (Some("page"), Some("/")));
        assert_eq!(index["layouts"].to_json_string(), r#"["Layout"]"#);
        assert_eq!(
            index["renders"].to_json_string(),
            r#"[{"component":"Card","tag":"Card","props":["title","count","req","children"],"line":6},{"component":"Card","tag":"Card","props":["title","req"],"line":9},{"component":null,"tag":"Missing","props":[],"line":10}]"#,
            "tags inside {{...}} count too"
        );
        assert_eq!(index["contexts"].to_json_string(), r#"[{"id":"client:cart","key":"cart","kind":"client","access":"write","variable":"cart"}]"#, "a handler changes it");
        let layout = find(&g["components"], "Layout");
        assert_eq!((layout["kind"].as_str(), layout["route"].to_json_string().as_str()), (Some("layout"), "null"));
        assert_eq!(layout["contexts"][0]["access"].as_str(), Some("read"));

        let ctx = &g["contexts"];
        let ids: Vec<&str> = ctx.as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["client:cart", "client:theme", "server:plan"]);
        let cart = find(ctx, "client:cart");
        assert_eq!((cart["default"].as_str(), cart["writers"].to_json_string(), cart["readers"].to_json_string()), (Some("vec![]"), r#"["Index"]"#.into(), r#"["Layout","Index"]"#.into()));
        let plan = find(ctx, "server:plan");
        assert_eq!((plan["writers"].to_json_string(), plan["readers"].to_json_string()), (r#"["setup.rs"]"#.into(), r#"["Card"]"#.into()), "the setup gives it");
        assert_eq!(find(ctx, "client:theme")["writers"].to_json_string(), r#"["setup.rs"]"#);

        // A file that can't be read is said, and the rest is still drawn
        let broken = "pub fn Broken() -> Node {\n    return (<div>);\n}\n\npub fn Fine() -> Node {\n    return (<Card title=\"x\" />);\n}\n";
        let mut more = src(&files);
        more.push(("ui/components/broken.lynrs".into(), broken.into()));
        let g = graph_of(more, "ui/pages", None);
        let problems = g["problems"].as_array().unwrap();
        assert_eq!((problems.len(), problems[0]["file"].as_str()), (1, Some("ui/components/broken.lynrs")));
        assert_eq!(g["components"].as_array().unwrap().len(), 5, "all but the broken one");
        assert_eq!(find(&g["components"], "Fine")["renders"][0]["component"].as_str(), Some("Card"));
    }

    #[test]
    fn finds_the_requests_values() {
        assert_eq!(server_reads("let a: String = req.context(\"a\")?; let b = req.context::<Vec<i64>>( \"b\").ok(); // req.context(\"c\")\nreq.context_of(\"d\")"), ["a", "b"]);
        assert_eq!(setup_contexts("s.context(\"t\", |r| 1);\n s.server_context(\"p\", |r| 2);"), [("t".to_string(), false), ("p".to_string(), true)]);
        // What only looks like one: no call, a name that isn't there to read, a type that doesn't end
        for (code, names) in [
            ("let f = s.context; s.context (\"a\")", &["a"][..]), ("s.context(NAME); s.context(\"\"); s.context(\"b\\n\"); s.context(\"c", &[]), ("s.context::<(i64, i64)>(\"d\"); s.context::<Vec<i64; s.context(\"e\")", &["e"]),
            ("s.context::<Option<Vec<String>>>(\n    \"f\",\n)", &["f"]), ("s.context(\"g\"); s.context(\"g\")", &["g"]), ("s.context", &[]),
        ] {
            assert_eq!(server_reads(code), names, "{code}");
        }
        // One that both have: the browser's and the server's
        let both = "s.server_context(\"plan\", |_| 1); s.context(\"plan\", |_| 1);";
        let g = graph_of(src(&[("ui/components/card.lynrs", CARD)]), "ui/pages", Some(("setup.rs".into(), both.into())));
        assert_eq!(["client:plan", "server:plan"].map(|id| find(&g["contexts"], id)["writers"].to_json_string()), [r#"["setup.rs"]"#; 2].map(String::from));
        // The first value, when it is written another way
        let odd = "pub fn Odd() -> Node {\n    let (a, b) = context(\"pair\", (1, 2));\n    let mut c: i64 = context(\"alone\");\n    return (<p>{a}{b}{c}</p>);\n}\n";
        let g = graph_of(src(&[("ui/components/odd.lynrs", odd)]), "ui/pages", None);
        assert!(g["contexts"].as_array().is_some() && g["components"][0]["id"].as_str() == Some("Odd"), "{g:?}");
    }
}
