//! The Rust of an app: each `.lynrs` file as a `.rs` file with the same line numbers, and the `main.rs` that serves them.
//!
//! Functions, types and everything else in a file stay as they are written. In a component, markup becomes calls of
//! `lyn::rt`, and what the browser needs from the server is added before the statements it belongs to (see `emit.rs`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::ast::*;
use super::emit::{self, line_of, Comp, Known, Output, Plan, Problem};
use super::items::{is_request, scan, FileItems, Func};
use super::parse::SyntaxError;
use super::scope::{has_handlers, hook_of, turbofish, Call, Scope, ITER_MORE, ITER_START};
use super::ty::{generic, strip_ref, Ty, Types};
use crate::compiler::directives::{AdminDirective, FunctionDirectives};
use crate::compiler::diagnostics::{loc_at, Diagnostic, DiagnosticSeverity};
use crate::compiler::project::infer_route_from_file;
use crate::native::place::{line_in_file, Moved};

#[derive(Debug, Clone)]
pub struct Route {
    pub method: String,
    pub path: String,
    pub name: String,
    pub file: usize,
}

/// An app, read and translated.
#[derive(Debug, Default)]
pub struct App {
    pub files: Vec<FileItems>,
    /// The Rust of each file
    pub rust: Vec<String>,
    /// Where each file's lines are in it
    pub lines: Vec<Lines>,
    /// The browser code of each component: its name and the JavaScript
    pub scripts: Vec<(String, String)>,
    pub pages: Vec<Route>,
    pub endpoints: Vec<Route>,
    pub rpcs: Vec<(String, usize)>,
    /// The layouts, the outermost first: the folder they go around (as `path`), the function, the file
    pub layouts: Vec<Route>,
    /// For each of `pages`, the layouts around it (indexes of `layouts`), the outermost first
    pub page_layouts: Vec<Vec<usize>>,
    pub main: String,
    pub problems: Vec<Diagnostic>,
}

/// How the Rust of a file differs from it (see `Source`, which the program has).
#[derive(Debug, Default)]
pub struct Lines {
    own: u32,
    added: Vec<u32>,
    moved: Vec<Moved>,
}

impl Lines {
    /// The line of the file that a place in its Rust is about.
    pub fn in_file(&self, line: u32, column: u32) -> usize {
        line_in_file(self.own, &self.added, &self.moved, line, column) as usize
    }
}

struct Out<'a> {
    src: &'a str,
    text: String,
    line: usize,
    inserts: Vec<(usize, String, Option<usize>)>,
    next: usize,
    moved: Vec<Moved>,
}

impl<'a> Out<'a> {
    fn push(&mut self, s: &str) {
        self.text.push_str(s);
    }

    /// Line breaks, up to the line `pos` is on.
    fn sync(&mut self, pos: usize) {
        let want = line_of(self.src, pos);
        while self.line < want {
            self.text.push('\n');
            self.line += 1;
        }
    }

    fn due(&mut self, pos: usize) {
        while self.next < self.inserts.len() && self.inserts[self.next].0 <= pos {
            let (_, t, of) = self.inserts[self.next].clone();
            let from = self.column();
            self.text.push_str(&t);
            if let Some(line) = of.map(|at| line_of(self.src, at)).filter(|l| *l != self.line) {
                self.moved.push((self.line as u32, from, self.column(), line as u32));
            }
            self.text.push(' ');
            self.next += 1;
        }
    }

    /// The column that comes next, as `rustc` counts them.
    fn column(&self) -> u32 {
        self.text.rsplit('\n').next().map_or(0, |l| l.chars().count()) as u32 + 1
    }

    /// The source as it is, with what is inserted in it.
    fn copy(&mut self, from: usize, to: usize) {
        let mut at = from;
        while at < to {
            self.due(at);
            let stop = self.inserts.get(self.next).map_or(to, |i| i.0.min(to)).max(at + 1).min(to);
            self.sync(at);
            let s = &self.src[at..stop];
            self.text.push_str(s);
            self.line += s.matches('\n').count();
            at = stop;
        }
    }
}

struct Gen<'a> {
    src: &'a str,
    known: &'a Known,
    plan: Plan,
    sc: Scope<'a>,
    problems: Vec<Problem>,
    name: &'a str,
    depth: usize,
    /// The next `{expr}` is the last child of its element
    last: bool,
}

impl<'a> Gen<'a> {
    fn err(&mut self, at: usize, code: &'static str, message: impl Into<String>) {
        self.problems.push(Problem { at, code, message: message.into() });
    }

    fn function(&mut self, f: &'a Func, out: &mut Out<'a>) {
        let Some(code) = &f.code else { return };
        out.copy(f.at, code.span.start + 1);
        if !f.directives.permissions.is_empty() {
            let all: Vec<String> = f.directives.permissions.iter().map(|p| format!("lyn::rt::is_allowed({:?})", p.key)).collect();
            let none = if f.ret.starts_with("Result") { "Ok(lyn::rt::nothing())" } else { "lyn::rt::nothing()" };
            out.push(&format!(" if !({}) {{ return {}; }}", all.join(" && "), none));
        }
        if self.plan.island {
            out.push(&format!(" let __isl = lyn::rt::Island::new(&__LYN_{});", self.name));
        }
        let mut at = code.span.start + 1;
        let n = code.stmts.len();
        for (i, s) in code.stmts.iter().enumerate() {
            out.copy(at, s.span.start);
            match &s.kind {
                StmtKind::Expr(e, false) if i + 1 == n => {
                    out.due(s.span.start);
                    self.tail(e, out);
                }
                _ => self.stmt(s, out),
            }
            at = s.span.end;
        }
        out.copy(at, code.span.end);
    }

    /// The end of the body: each end of an `if` or a `match` is what the component returns.
    fn tail(&mut self, e: &'a Expr, out: &mut Out<'a>) {
        match &e.kind {
            Kind::Paren(x) if !matches!(x.kind, Kind::Jsx(_)) => {
                out.copy(e.span.start, x.span.start);
                self.tail(x, out);
                out.copy(x.span.end, e.span.end);
            }
            Kind::Return(_) => self.expr(e, out),
            Kind::Block(b) => self.tail_block(b, out),
            Kind::If(c, a, Some(b)) => {
                out.copy(e.span.start, c.span.start);
                self.expr(c, out);
                out.copy(c.span.end, a.span.start);
                self.tail_block(a, out);
                out.copy(a.span.end, b.span.start);
                self.tail(b, out);
            }
            Kind::Match(s, arms) => {
                out.copy(e.span.start, s.span.start);
                self.expr(s, out);
                let mut at = s.span.end;
                for a in arms {
                    if let Some(g) = &a.guard {
                        out.copy(at, g.span.start);
                        self.expr(g, out);
                        at = g.span.end;
                    }
                    out.copy(at, a.body.span.start);
                    self.tail(&a.body, out);
                    at = a.body.span.end;
                }
                out.copy(at, e.span.end);
            }
            _ => self.result(e, out),
        }
    }

    fn tail_block(&mut self, b: &'a Block, out: &mut Out<'a>) {
        let mut at = b.span.start;
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            out.copy(at, s.span.start);
            match &s.kind {
                StmtKind::Expr(e, false) if i + 1 == n => {
                    out.due(s.span.start);
                    self.tail(e, out);
                }
                _ => self.stmt(s, out),
            }
            at = s.span.end;
        }
        out.copy(at, b.span.end);
    }

    /// What the component returns.
    fn result(&mut self, e: &'a Expr, out: &mut Out<'a>) {
        if self.plan.island {
            out.push("__isl.finish(");
        }
        let block = self.plan.blocks.remove(&e.id);
        if let Some(b) = block {
            out.push(&format!("lyn::rt::block({}, ", b));
        }
        self.expr(e, out);
        if block.is_some() {
            out.push(")");
        }
        if self.plan.island {
            out.push(")");
        }
    }

    fn stmt(&mut self, s: &'a Stmt, out: &mut Out<'a>) {
        if self.plan.dropped.contains(&s.span) {
            out.due(s.span.start);
            return;
        }
        match &s.kind {
            StmtKind::Item(_) => out.copy(s.span.start, s.span.end),
            StmtKind::Let(_, _, v, b) => {
                let mut at = s.span.start;
                if let Some(e) = v {
                    out.copy(at, e.span.start);
                    self.expr(e, out);
                    at = e.span.end;
                }
                if let Some(b) = b {
                    out.copy(at, b.span.start);
                    self.block(b, out);
                    at = b.span.end;
                }
                out.copy(at, s.span.end);
            }
            StmtKind::Expr(e, _) => {
                out.copy(s.span.start, e.span.start);
                self.expr(e, out);
                out.copy(e.span.end, s.span.end);
            }
        }
    }

    fn block(&mut self, b: &'a Block, out: &mut Out<'a>) {
        let mut at = b.span.start;
        for s in &b.stmts {
            out.copy(at, s.span.start);
            self.stmt(s, out);
            at = s.span.end;
        }
        out.copy(at, b.span.end);
    }

    fn expr(&mut self, e: &'a Expr, out: &mut Out<'a>) {
        if let Some(k) = self.plan.asked.get(&e.id).copied() {
            out.due(e.span.start);
            out.sync(e.span.start);
            out.push(&format!("__isl.at({}, || (", k));
            self.plan.asked.remove(&e.id);
            self.expr(e, out);
            out.push("))");
            return;
        }
        match &e.kind {
            Kind::Jsx(el) => self.element(el, out),
            Kind::Ternary(c, a, b) => {
                out.sync(e.span.start);
                out.push("(if ");
                self.expr(c, out);
                out.push(" { ");
                self.expr(a, out);
                out.push(" } else { ");
                self.expr(b, out);
                out.push(" })");
            }
            Kind::Object(fs) => {
                out.sync(e.span.start);
                out.push("lyn::rt::object(vec![");
                for (k, v) in fs {
                    out.sync(v.span.start);
                    out.push(&format!("({:?}, lyn::rt::to_json(&(", k));
                    self.expr(v, out);
                    out.push("))), ");
                }
                out.push("])");
                out.sync(e.span.end);
            }
            Kind::Call(_, args) if hook_of(e).is_some_and(|h| h.0 == "call") => {
                out.sync(e.span.start);
                let given = turbofish(self.src, e);
                out.push("(");
                match Call::read(args) {
                    Ok(c) => match (c.option("initial"), given, c.passes_to()) {
                        (Some(v), t, _) => {
                            out.push(&t.map_or("(".into(), |t| format!("lyn::rt::typed::<{}>(", t)));
                            self.expr(&v[0], out);
                            out.push(")");
                        }
                        (None, Some(t), _) => out.push(&format!("None::<{}>", t)),
                        (None, None, Some((f, a))) if self.known.fns.contains_key(f) => {
                            let how = if self.known.results.contains(f) { "lyn::rt::ok_of" } else { "lyn::rt::none_of" };
                            let values = vec!["lyn::rt::any()"; a.len() + self.known.requests.get(f).map_or(0, Vec::len)];
                            out.push(&format!("{}(|| {}({}))", how, f, values.join(", ")));
                        }
                        _ => out.push("None::<lyn::Json>"),
                    },
                    Err(_) => out.push("()"),
                }
                out.push(", \"idle\", None::<String>, false, (), 0i64, None::<lyn::Json>, 0i64)");
                out.sync(e.span.end);
            }
            // `context("theme")`: the setup of the app has its first value
            Kind::Call(_, args) if args.len() == 1 && hook_of(e).is_some_and(|h| h.0 == "context") => {
                out.sync(e.span.start);
                out.push("lyn::rt::given_context(");
                self.expr(&args[0], out);
                out.push(")");
                out.sync(e.span.end);
            }
            Kind::Call(f, args) if f.name() == Some("cx") => {
                out.sync(e.span.start);
                out.push("lyn::cx!(");
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push(", ");
                    }
                    self.expr(a, out);
                }
                out.push(")");
                out.sync(e.span.end);
            }
            Kind::Return(Some(v)) if self.depth == 0 => {
                out.copy(e.span.start, v.span.start);
                self.result(v, out);
            }
            Kind::Closure(_, body) => {
                out.copy(e.span.start, body.span.start);
                self.depth += 1;
                self.expr(body, out);
                self.depth -= 1;
            }
            Kind::If(c, a, b) => {
                out.copy(e.span.start, c.span.start);
                self.expr(c, out);
                out.copy(c.span.end, a.span.start);
                self.block(a, out);
                if let Some(b) = b {
                    out.copy(a.span.end, b.span.start);
                    self.expr(b, out);
                }
            }
            Kind::Block(b) => self.block(b, out),
            Kind::While(c, b) | Kind::For(_, c, b) => {
                out.copy(e.span.start, c.span.start);
                self.expr(c, out);
                out.copy(c.span.end, b.span.start);
                self.block(b, out);
            }
            Kind::Loop(b) => {
                out.copy(e.span.start, b.span.start);
                self.block(b, out);
            }
            _ => {
                let mut parts = Vec::new();
                e.children(&mut |c| parts.push(c));
                parts.sort_by_key(|p| p.span.start);
                let mut at = e.span.start;
                for p in parts {
                    if p.span.start < at {
                        continue; // `Point { x }`: the name is its own value
                    }
                    out.copy(at, p.span.start);
                    self.expr(p, out);
                    at = p.span.end;
                }
                out.copy(at, e.span.end);
            }
        }
    }

    // --- markup -------------------------------------------------------------------------------------------------------

    fn check(&mut self, el: &Element) {
        /// What other frameworks call it: here it would be an attribute that nobody reads
        const GUARDS: &[&str] = &["auth", "can", "ability", "requires", "require", "guard", "permit", "authorize"];
        const EVENTS: &[&str] = &[
            "onclick", "ondblclick", "ondoubleclick", "onchange", "oninput", "onbeforeinput", "onsubmit", "onreset", "oninvalid", "onselect", "onkeydown", "onkeyup", "onkeypress", "onfocus", "onblur", "onfocusin", "onfocusout",
            "onmousedown", "onmouseup", "onmousemove", "onmouseenter", "onmouseleave", "onmouseover", "onmouseout", "oncontextmenu", "onwheel", "onscroll", "onpointerdown", "onpointerup", "onpointermove",
            "onpointerenter", "onpointerleave", "onpointerover", "onpointerout", "onpointercancel", "ontouchstart", "ontouchend", "ontouchmove", "ontouchcancel", "ondrag", "ondragstart", "ondragend", "ondragenter",
            "ondragleave", "ondragover", "ondrop", "oncopy", "oncut", "onpaste", "onplay", "onpause", "onended", "onload", "onerror", "onabort", "ontoggle", "onclose", "oncancel",
        ];
        // (an element of the app's own, `<role-editor>`, has attributes and events of its own; what a component takes is known)
        let own = el.tag.contains('-');
        for a in &el.attrs {
            let lower = a.name.to_ascii_lowercase();
            let at = a.span.start;
            if lower == "srcdoc" {
                self.err(at, "LYNRS005", "srcdoc is not allowed: its value would run as a page of its own. Use src with an address of yours");
            } else if lower.starts_with("on") && !a.is_event() && !el.component && lower.len() > 2 {
                self.err(at, "LYNRS006", format!("event handlers are written like onClick={{|| ...}}, not {}", a.name));
            } else if a.is_event() && !matches!(a.value, AttrValue::Expr(_)) {
                self.err(at, "LYNRS006", format!("{} needs a closure: {}={{|| ...}}", a.name, a.name));
            } else if a.name == "html" && !el.children.is_empty() {
                self.err(at, "LYNRS002", "an element with html={...} can't have children too");
            } else if a.name == "permission" && !matches!(&a.value, AttrValue::Str(s) if !s.trim().is_empty()) {
                self.err(at, "LYNRS004", "permission is a key in quotes: permission=\"tasks.edit\"");
            } else if a.name != "permission" && !el.component && (super::settings::distance("permission", &lower) <= 2 && !(own && lower == "permissions") || !own && GUARDS.contains(&lower.as_str())) {
                self.err(at, "LYNRS004", format!("{} hides nothing: what only some may see has permission=\"...\"", a.name));
            } else if let Some(e) = EVENTS.iter().find(|e| a.is_event() && !el.component && !own && !EVENTS.contains(&lower.as_str()) && !lower.starts_with(**e) && super::settings::distance(e, &lower) == 1) {
                self.err(at, "LYNRS006", format!("there is no event {}: is it on{}{}?", a.name, e[2..3].to_ascii_uppercase(), &e[3..]));
            }
        }
    }

    fn element(&mut self, el: &'a Element, out: &mut Out<'a>) {
        out.sync(el.span.start);
        self.check(el);
        let permission = match el.attr("permission").map(|a| &a.value) {
            Some(AttrValue::Str(s)) => Some(s.clone()),
            _ => None,
        };
        if let Some(p) = &permission {
            out.push(&format!("lyn::rt::allowed({:?}, || ", p));
        }
        if el.component {
            self.component(el, out);
        } else if el.tag == "lyn-slot" {
            out.push("lyn::rt::slot()");
        } else {
            if el.fragment {
                out.push("lyn::rt::fragment(vec![");
            } else {
                out.push(&format!("lyn::rt::el({:?}, vec![", el.tag));
                if let Some(n) = self.plan.elements.remove(&el.span.start) {
                    out.push(&format!("lyn::rt::attr_str(\"data-pe-e\", \"{}\"), ", n));
                }
                for a in &el.attrs {
                    if a.is_event() || a.name == "permission" || a.name == "key" {
                        continue;
                    }
                    out.sync(a.span.start);
                    match &a.value {
                        AttrValue::True => out.push(&format!("lyn::rt::attr({:?}, &true), ", a.name)),
                        AttrValue::Str(s) => out.push(&format!("lyn::rt::attr_str({:?}, {:?}), ", a.name, s)),
                        AttrValue::Expr(e) if a.name == "style" && matches!(e.bare().kind, Kind::Object(_)) => {
                            out.push("lyn::rt::attr_str(\"style\", &lyn::rt::css(");
                            self.expr(e, out);
                            out.push(")), ");
                        }
                        AttrValue::Expr(e) => {
                            out.push(&format!("lyn::rt::attr({:?}, &(", a.name));
                            self.expr(e, out);
                            out.push(")), ");
                        }
                    }
                }
                out.push("], vec![");
            }
            self.children(el, out);
            out.push("])");
        }
        if permission.is_some() {
            out.push(")");
        }
        out.sync(el.span.end);
    }

    fn children(&mut self, el: &'a Element, out: &mut Out<'a>) {
        for (i, c) in el.children.iter().enumerate() {
            match c {
                Child::Text(t, at) => {
                    out.sync(*at);
                    out.push(&format!("lyn::rt::text({:?})", t));
                }
                Child::Element(x) => self.element(x, out),
                Child::Expr(e) => {
                    out.sync(e.span.start);
                    self.last = i + 1 == el.children.len();
                    self.node(e, out);
                }
            }
            out.push(", ");
        }
    }

    /// A block whose value becomes markup.
    fn node_block(&mut self, b: &'a Block, out: &mut Out<'a>) {
        let mut at = b.span.start;
        let n = b.stmts.len();
        let mut done = false;
        for (i, s) in b.stmts.iter().enumerate() {
            out.copy(at, s.span.start);
            at = s.span.end;
            match &s.kind {
                StmtKind::Expr(e, false) if i + 1 == n => {
                    self.node(e, out);
                    done = true;
                }
                _ => self.stmt(s, out),
            }
        }
        out.copy(at, b.span.end - 1);
        if !done {
            out.push(" lyn::rt::nothing() ");
        }
        out.copy(b.span.end - 1, b.span.end);
    }

    /// `{expr}` between tags, as a Node: with its marker when the browser writes it again.
    fn node(&mut self, e: &'a Expr, out: &mut Out<'a>) {
        let last = std::mem::take(&mut self.last);
        if let Some(n) = self.plan.texts.remove(&e.id) {
            out.push(&format!("lyn::rt::text_slot({}, {}, ", n, last));
            self.node_in(e, out);
            out.push(")");
        } else if let Some(n) = self.plan.blocks.remove(&e.id) {
            out.push(&format!("lyn::rt::block({}, ", n));
            self.node_in(e, out);
            out.push(")");
        } else {
            self.node_in(e, out);
        }
    }

    fn node_in(&mut self, e: &'a Expr, out: &mut Out<'a>) {
        match &e.kind {
            Kind::Jsx(el) => self.element(el, out),
            Kind::Paren(x) => self.node(x, out),
            Kind::Block(b) => self.node_block(b, out),
            Kind::If(c, a, b) => {
                out.sync(e.span.start);
                out.push("if ");
                self.expr(c, out);
                out.push(" ");
                self.node_block(a, out);
                match b {
                    Some(b) => {
                        out.push(" else ");
                        self.node(b, out);
                    }
                    None => out.push(" else { lyn::rt::nothing() }"),
                }
            }
            Kind::Ternary(c, a, b) => {
                out.push("if ");
                self.expr(c, out);
                out.push(" { ");
                self.node(a, out);
                out.push(" } else { ");
                self.node(b, out);
                out.push(" }");
            }
            Kind::Binary("&&", a, b) if b.has_markup() => {
                out.push("if ");
                self.expr(a, out);
                out.push(" { ");
                self.node(b, out);
                out.push(" } else { lyn::rt::nothing() }");
            }
            Kind::Match(s, arms) => {
                out.copy(e.span.start, s.span.start);
                self.expr(s, out);
                let mut at = s.span.end;
                for a in arms {
                    if let Some(g) = &a.guard {
                        out.copy(at, g.span.start);
                        self.expr(g, out);
                        at = g.span.end;
                    }
                    out.copy(at, a.body.span.start);
                    self.node(&a.body, out);
                    at = a.body.span.end;
                }
                out.copy(at, e.span.end);
            }
            Kind::Macro(n, _) if matches!(n.as_str(), "panic" | "unreachable" | "todo" | "unimplemented") => self.expr(e, out),
            _ => {
                let t = self.sc.ty(e);
                let listed = matches!(t, Ty::Iter(_))
                    || t == Ty::Unknown && matches!(&e.kind, Kind::Method(_, n, _, _) if ITER_MORE.contains(&n.as_str()) || ITER_START.contains(&n.as_str()));
                let place = matches!(e.kind, Kind::Path(_) | Kind::Field(..) | Kind::Index(..) | Kind::Unary("*", _));
                out.push(if listed { "lyn::rt::nodes(" } else if place { "lyn::rt::node(&(" } else { "lyn::rt::node(" });
                self.expr(e, out);
                out.push(if place && !listed { "))" } else { ")" });
            }
        }
    }

    fn component(&mut self, el: &'a Element, out: &mut Out<'a>) {
        let Some(comp) = self.known.comps.get(&el.tag) else {
            self.err(el.span.start, "LYNRS013", format!("there is no component <{}>: a component is a function with a capital letter that returns Node", el.tag));
            out.push("lyn::rt::nothing()");
            return;
        };
        let params = comp.params.clone();
        // The values in the order they are written, then the call in the order of the parameters
        let mut given: Vec<(String, String)> = Vec::new();
        out.push("match (");
        for a in &el.attrs {
            if matches!(a.name.as_str(), "key" | "permission") {
                continue;
            }
            let Some((_, ty)) = params.iter().find(|p| p.0 == a.name) else {
                let names: Vec<&str> = params.iter().map(|p| p.0.as_str()).filter(|n| *n != "children").collect();
                let has = if names.is_empty() { "no attributes".to_string() } else { names.join(", ") };
                self.err(a.span.start, "LYNRS013", format!("<{}> has no `{}`: it takes {}", el.tag, a.name, has));
                continue;
            };
            let name = format!("__a{}", given.len());
            let text = strip_ref(ty) == "str" || ty == "String";
            let option = generic(ty).0 == "Option";
            let pass = if strip_ref(ty) == "str" { format!("lyn::rt::s({})", name) } else if text { format!("lyn::rt::string({})", name) } else { name.clone() };
            match &a.value {
                AttrValue::True => out.push("true"),
                AttrValue::Str(s) => {
                    let lit = format!("{:?}", s);
                    let own = option && generic(ty).1.first() == Some(&"String");
                    let lit = if own { format!("{}.to_string()", lit) } else { lit };
                    out.push(&if option { format!("Some({})", lit) } else { lit });
                }
                AttrValue::Expr(e) => {
                    out.sync(e.span.start);
                    let some = option && !matches!(self.sc.ty(e), Ty::Opt(_) | Ty::Unknown);
                    out.push(if text { "&(" } else if some { "Some(" } else { "(" });
                    if strip_ref(ty) == "Node" {
                        self.node(e, out);
                    } else {
                        self.expr(e, out);
                    }
                    out.push(")");
                }
            }
            out.push(", ");
            given.push((a.name.clone(), pass));
        }
        let takes_children = params.iter().any(|p| p.0 == "children");
        if takes_children && !given.iter().any(|g| g.0 == "children") {
            out.push("lyn::rt::fragment(vec![");
            self.children(el, out);
            out.push("]), ");
            given.push(("children".into(), format!("__a{}", given.len())));
        } else if !el.children.is_empty() {
            self.err(el.span.start, "LYNRS013", format!("<{}> takes nothing between its tags: give it a parameter `children: Node`", el.tag));
        }
        let mut args = Vec::new();
        for (p, ty) in &params {
            match given.iter().find(|g| g.0 == *p) {
                Some((_, v)) => args.push(v.clone()),
                None if generic(ty).0 == "Option" => args.push("None".into()),
                None => self.err(el.span.start, "LYNRS013", format!("<{}> needs `{}`", el.tag, p)),
            }
        }
        let names: Vec<String> = (0..given.len()).map(|i| format!("__a{}, ", i)).collect();
        out.push(&format!(") {{ ({}) => {}({}) }}", names.concat(), el.tag, args.join(", ")));
    }
}

// --- the functions around the app's own ---------------------------------------------------------------------------------

/// How a value from outside becomes a parameter: the type it is read as, and how it is passed.
fn own(ty: &str, name: &str) -> Option<(String, String)> {
    let t = ty.trim();
    if t.contains("&mut ") || t.contains("impl ") || t.contains("dyn ") {
        return None;
    }
    if t.starts_with('&') {
        let inner = strip_ref(t);
        if inner == "str" {
            return Some(("::std::string::String".into(), format!("&{}", name)));
        }
        if let Some(item) = inner.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            let (item, _) = own_item(item)?;
            return Some((format!("::std::vec::Vec<{}>", item), format!("&{}", name)));
        }
        return Some((inner.to_string(), format!("&{}", name)));
    }
    let (g, args) = generic(t);
    if g == "Option" && args.len() == 1 && args[0].starts_with('&') {
        let inner = strip_ref(args[0]);
        return Some(if inner == "str" {
            ("::std::option::Option<::std::string::String>".into(), format!("{}.as_deref()", name))
        } else {
            (format!("::std::option::Option<{}>", inner), format!("{}.as_ref()", name))
        });
    }
    if t.contains('&') || t.contains('\'') {
        return None;
    }
    Some((t.to_string(), name.to_string()))
}

fn own_item(t: &str) -> Option<(String, ())> {
    (!t.contains('&') && !t.contains('\'')).then(|| (t.trim().to_string(), ()))
}

fn result_parts(ret: &str) -> Option<String> {
    let (g, args) = generic(ret);
    (g == "Result" && !args.is_empty()).then(|| args[0].to_string())
}

/// What a function answers a browser with.
fn reply(ret: &str, call: &str) -> String {
    if result_parts(ret).is_some() { format!("lyn::rt::reply_result({})", call) } else { format!("lyn::rt::reply({})", call) }
}

/// The function that reads the parameters of `f` with `read` and calls it.
fn wrap_params(f: &Func, req: &str, read: &dyn Fn(&str, &str) -> String, problems: &mut Vec<Problem>, what: &str) -> (String, String) {
    let mut lets = String::new();
    let mut args = Vec::new();
    for (i, p) in f.params.iter().enumerate() {
        if is_request(&p.ty) {
            args.push(match p.ty.trim() {
                t if t.starts_with("&mut") => format!("&mut {}.clone()", req),
                t if t.starts_with('&') => format!("&*{}", req),
                _ => format!("{}.clone()", req),
            });
            continue;
        }
        let name = format!("__a{}", i);
        match own(&p.ty, &name) {
            Some((ty, pass)) => {
                lets.push_str(&format!("let {}: {} = {}; ", name, ty, read(&p.name, &ty)));
                args.push(pass);
            }
            None => problems.push(Problem { at: f.at, code: "LYNRS016", message: format!("`{}` of {}() is a {}, which {} can't give: use String, numbers, bool, Vec, Option, Json or a struct of a source file", p.name, f.name, p.ty, what) }),
        }
    }
    (lets, format!("{}({})", f.name, args.join(", ")))
}

/// An option of a struct in the text of a program.
fn some(o: &Option<String>) -> String {
    o.as_ref().map_or("None".into(), |o| format!("Some({:?})", o))
}

/// The fields of the form that the Admin Console makes of a function's parameters, and whether one of them is a file.
/// `place`: the method and the parts of the address of an endpoint. `kind`: how the Console calls it.
fn admin_params(f: &Func, types: &Types, import: bool, place: Option<(&str, &[String])>, kind: &str) -> (Vec<String>, bool) {
    let params: Vec<(&str, bool, Ty, bool)> = f
        .params
        .iter()
        .filter(|p| !is_request(&p.ty))
        .map(|p| {
            let file = p.ty.contains("UploadedFile");
            match types.parse(&p.ty) {
                Ty::Opt(t) => (p.name.as_str(), false, *t, file),
                t => (p.name.as_str(), true, t, file),
            }
        })
        .collect();
    let any_file = params.iter().any(|p| p.3);
    // What gets the file: by its name, or else the first that can hold it. (Only `invoke` can give it another name.)
    let csv = if !import || any_file { None } else {
        let is = |t: &Ty| matches!(t, Ty::List(_) | Ty::Str);
        params.iter().position(|p| matches!(p.0, "csv" | "rows") && is(&p.2)).or_else(|| params.iter().position(|p| matches!(p.2, Ty::List(_)))).or_else(|| if kind == "admin_rpc" { params.iter().position(|p| p.2 == Ty::Str) } else { None })
    };
    let fields = params.iter().enumerate().map(|(i, (name, required, t, file))| {
        let own = f.directives.fields.iter().find(|o| o.name == *name);
        let has = |words: &[&str]| words.iter().any(|w| name.contains(w));
        let mut options: Vec<(String, String)> = Vec::new();
        let (value, input) = match t {
            _ if *file => ("mixed", "file"),
            Ty::Int(..) => ("int", "number"),
            Ty::Float => ("float", "number"),
            Ty::Bool if *required || kind == "rpc" => ("bool", "checkbox"),
            Ty::Bool => {
                options = vec![("true".into(), "Yes".into()), ("false".into(), "No".into())];
                ("string", "select")
            }
            Ty::Enum(e) => {
                options = types.enums.get(e).into_iter().flatten().map(|v| (v.clone(), String::new())).collect();
                ("string", "select")
            }
            Ty::Str | Ty::Char => ("string", match () {
                _ if has(&["password", "passwd", "secret", "token"]) => "password",
                _ if has(&["email"]) => "email",
                _ if *name == "date" || name.ends_with("_date") => "date",
                _ if *name == "url" || name.ends_with("_url") || has(&["website", "webhook"]) => "url",
                _ if has(&["body", "content", "description", "note", "bio", "message", "reason", "sql", "json", "payload", "markdown", "html", "csv"]) => "textarea",
                _ => "text",
            }),
            Ty::List(_) => ("array", "json"),
            _ => ("mixed", "json"),
        };
        let mut input = input.to_string();
        if let Some(o) = own {
            if !o.options.is_empty() {
                (options, input) = (o.options.clone(), "select".into());
            }
            if let Some(i) = &o.input {
                input = i.trim().to_ascii_lowercase();
            }
        }
        let source = match place {
            Some((_, parts)) if parts.iter().any(|p| p == name) => "path",
            Some(_) if *file => "file",
            Some(("GET" | "HEAD" | "DELETE", _)) => "query",
            Some(_) => "body",
            None => "arg",
        };
        let needs = own.and_then(|o| o.required).unwrap_or(*required && input != "checkbox");
        let mut text = format!("lyn::rt::serve::AdminParam {{ name: {:?}, value: {:?}, input: {:?}, source: {:?}, required: {}, nullable: {}, csv: {}", name, value, input, source, needs, !required, csv == Some(i));
        if !options.is_empty() {
            text.push_str(&format!(", options: &{:?}, labels: &{:?}", options.iter().map(|o| &o.0).collect::<Vec<_>>(), options.iter().map(|o| &o.1).collect::<Vec<_>>()));
        }
        if let Some(o) = own {
            for (key, v) in [("label", &o.label), ("placeholder", &o.placeholder), ("help", &o.help), ("default", &o.default), ("min", &o.min), ("max", &o.max), ("step", &o.step)] {
                if v.is_some() {
                    text.push_str(&format!(", {}: {}", key, some(v)));
                }
            }
            if let Some(n) = o.rows {
                text.push_str(&format!(", rows: {}", n));
            }
        }
        text + ", ..lyn::rt::serve::AdminParam::NEW }"
    });
    (fields.collect(), any_file)
}

/// What the Admin Console makes of a function without `#[admin]` that is one of its own by where it is or what it is
/// called: an address below `/admin` or `/api/admin`, a name `admin_...`, a file in a folder `admin`, `#[auth("admin")]`.
fn found_for_admin(f: &Func, file: &str, place: Option<(&str, &str)>) -> Option<AdminDirective> {
    let lower = f.name.to_ascii_lowercase();
    let path = place.map_or(String::new(), |p| format!("{}/", p.1.to_ascii_lowercase()));
    let ability = f.directives.auth.as_ref().and_then(|a| a.ability.as_ref()).is_some_and(|a| a.to_ascii_lowercase().contains("admin"));
    if !(path.contains("/admin/") || lower.starts_with("admin_") || file.contains("/admin/") || ability) {
        return None;
    }
    let skip = ["ui", "api", "admin", "actions", "pages", "components"];
    let part = match place {
        Some((_, p)) => p.split('/').find(|s| !s.is_empty() && !s.starts_with(['{', ':']) && !skip.contains(&s.to_ascii_lowercase().as_str())),
        None => file.rsplit_once('/').and_then(|d| d.0.rsplit('/').next()).filter(|d| !skip.contains(&d.to_ascii_lowercase().as_str())),
    };
    // (word by word: "login" is no log)
    let words: Vec<&str> = lower.strip_prefix("admin_").unwrap_or(&lower).split('_').filter(|w| !w.is_empty()).collect();
    let has = |of: &[&str]| words.iter().any(|w| of.contains(w));
    let starts = |of: &[&str]| words.first().is_some_and(|w| of.contains(w));
    let danger = place.is_some_and(|p| p.0 == "DELETE") || has(&["delete", "remove", "purge", "prune", "clear", "flush", "revoke", "reset", "drop", "destroy", "ban", "suspend"]);
    let import = has(&["import", "csv", "bulk"]) || ["import", "csv", "bulk"].iter().any(|w| path.contains(w));
    let file_of_rows = import && f.params.iter().any(|p| p.ty.contains("UploadedFile"));
    // (a function that changes something is no report, whatever it is about)
    let asks = place.map_or(!starts(&["save", "add", "create", "update", "set", "edit", "send", "sign", "login", "logout", "import", "run", "trigger", "dispatch", "approve", "reject", "toggle", "move", "post", "mark"]), |p| p.0 == "GET");
    use crate::compiler::AdminPanelType as T;
    let kind = match () {
        // (what deletes is never asked just to show something)
        _ if danger => if f.params.iter().any(|p| !is_request(&p.ty)) { T::Form } else { T::Action },
        _ if file_of_rows || starts(&["import"]) || (starts(&["csv", "bulk"]) && has(&["import"])) => T::ImportCsv,
        _ if !asks => if starts(&["run", "trigger", "dispatch"]) || !f.params.iter().any(|p| !is_request(&p.ty)) { T::Action } else { T::Form },
        _ if has(&["stats", "metrics", "kpi", "summary", "overview", "counts"]) => T::Stats,
        _ if has(&["audit", "log", "logs", "activity", "activities", "events", "feed", "history"]) => T::Log,
        _ if has(&["chart", "breakdown", "series", "trend", "distribution"]) => T::Chart,
        _ if has(&["health", "status", "info", "config", "detail", "details", "inspect"]) || starts(&["get", "show"]) => T::Detail,
        _ if place.is_some() || starts(&["list", "all", "search", "find", "browse", "fetch"]) => T::Table,
        _ if !f.params.iter().any(|p| !is_request(&p.ty)) => T::Action,
        _ => T::Form,
    };
    let title = crate::admin::humanize(&f.name);
    let reads = matches!(kind, T::Stats | T::Log | T::Chart | T::Detail | T::Table);
    Some(AdminDirective {
        group: part.map_or("General".into(), crate::admin::humanize),
        panel_type: Some(kind),
        confirm: danger.then(|| format!("Are you sure you want to run {}?", title)),
        title: Some(title),
        danger,
        // (nothing runs by itself that may change something)
        auto_load: if reads && place.is_none_or(|p| p.0 == "GET") { None } else { Some(false) },
        ..Default::default()
    })
}

/// Where a component asks for a permission: `permission="..."` in its markup, `is_allowed("...")` in it or before it.
fn grants_in(f: &Func, file: &str, src: &str, out: &mut Vec<String>) {
    struct Walk<'a> {
        add: &'a mut dyn FnMut(&str, &str, String, usize),
    }
    impl Walk<'_> {
        fn expr(&mut self, e: &Expr, inside: bool) {
            match &e.kind {
                Kind::Jsx(el) => return self.element(el),
                Kind::Call(f, args) if f.name() == Some("is_allowed") => {
                    if let Some(Kind::Str(key)) = args.first().map(|a| &a.bare().kind) {
                        (self.add)(key, if inside { "jsx_flow" } else { "component_body" }, "is_allowed()".into(), e.span.start);
                    }
                }
                _ => {}
            }
            e.children(&mut |x| self.expr(x, inside));
        }
        fn element(&mut self, el: &Element) {
            for a in &el.attrs {
                match &a.value {
                    AttrValue::Str(key) if a.name == "permission" => (self.add)(key, if el.component { "jsx_component" } else { "jsx_tag" }, format!("<{} permission>", el.tag), a.span.start),
                    AttrValue::Expr(e) => self.expr(e, true),
                    _ => {}
                }
            }
            for c in &el.children {
                match c {
                    Child::Element(x) => self.element(x),
                    Child::Expr(e) => self.expr(e, true),
                    Child::Text(..) => {}
                }
            }
        }
    }
    let mut add = |key: &str, kind: &str, tag: String, at: usize| {
        for key in key.split('|').map(str::trim).filter(|k| !k.is_empty()) {
            out.push(format!("lyn::admin::PermissionSource {{ key: {:?}, kind: {:?}, tag: {:?}, component: {:?}, file: {:?}, line: {} }}", key, kind, tag, f.name, file, line_of(src, at)));
        }
    };
    for p in &f.directives.permissions {
        add(&p.key, if f.is_component() { "component_attr" } else { "function_attr" }, "#[permission]".into(), f.at);
    }
    if let Some(code) = &f.code {
        let mut w = Walk { add: &mut add };
        code.exprs(&mut |e| w.expr(e, false));
    }
}

fn guard_text(d: &FunctionDirectives, file: &str) -> String {
    let opt = |s: &Option<String>| s.as_ref().map_or("None".to_string(), |s| format!("Some({:?})", s));
    let perms: Vec<String> = d.permissions.iter().map(|p| format!("{:?}", p.key)).collect();
    let rate = d.rate_limit.as_ref().map_or("None".into(), |r| format!("Some(({}, {}, {:?}))", r.max, r.decay_seconds, r.key.as_deref().unwrap_or("")));
    let _ = file;
    format!(
        "lyn::rt::serve::Guard {{ admin: {}, auth: {}, ability: {}, redirect: {}, permissions: &[{}], middleware: &{:?}, rate: {} }}",
        // What is made for the Admin Console is for those it lets in, unless it says itself who may
        d.admin.is_some() && d.auth.is_none() && d.permissions.is_empty(),
        d.auth.is_some(),
        opt(&d.auth.as_ref().and_then(|a| a.ability.clone())),
        opt(&d.auth.as_ref().and_then(|a| a.redirect.clone())),
        perms.join(", "),
        d.middlewares,
        rate
    )
}

/// Attributes that would guard nothing: code must not look safer than it is. `exposed`: a page, or a function browsers
/// call; `used`: other code of the project has its name.
fn idle_guards(f: &Func, exposed: bool, used: bool) -> Vec<Problem> {
    let d = &f.directives;
    let mut out = Vec::new();
    let mut say = |message: String| out.push(Problem { at: f.at, code: "LYNRS011", message });
    if d.admin.is_some() && f.code.is_some() {
        say(format!("#[admin] is for functions that return data: {} returns markup", f.name));
    }
    if f.rate_by {
        say("#[rate_limit] counts by the visitor's address: it has no `by`. Count by something else with lyn::http::RateLimiter in the function".into());
    }
    if d.admin.as_ref().is_some_and(|a| a.hidden) && d.route.is_none() {
        say(format!("{} is hidden from the Admin Console and has no #[route], so nobody can call it: remove `hidden`, or the attribute", f.name));
    }
    let component = f.code.is_some();
    let guard = if d.auth.is_some() {
        "#[auth]"
    } else if d.rate_limit.is_some() {
        "#[rate_limit]"
    } else if !d.middlewares.is_empty() {
        "#[middleware]"
    } else if !d.permissions.is_empty() && !component {
        "#[permission]" // (a component without it renders nothing)
    } else {
        return out;
    };
    if exposed {
        return out;
    }
    if component {
        say(format!("{} guards a page, an endpoint or a server function, and {} is a component: put it on the page, or #[permission] on the component", guard, f.name));
    } else if used {
        say(format!("no browser calls {}(), so {} guards nothing: remove it, or put it on what is called", f.name, guard));
    }
    out
}

pub(super) fn known_of(files: &[FileItems], problems: &mut Vec<(usize, Problem)>) -> Known {
    let mut k = Known::default();
    let mut where_is: HashMap<String, (usize, usize)> = HashMap::new();
    let mut types = Types::default();
    for (fi, f) in files.iter().enumerate() {
        for it in &f.items {
            match it.kind {
                "struct" => drop(types.structs.insert(it.name.clone(), it.parts.clone())),
                "enum" if it.parts.iter().all(|p| p.1.is_empty()) => {
                    types.enums.insert(it.name.clone(), it.parts.iter().map(|p| p.0.clone()).collect());
                }
                "type" => drop(types.aliases.insert(it.name.clone(), it.parts.first().map_or(String::new(), |p| p.1.clone()))),
                "const" => drop(types.consts.insert(it.name.clone(), it.parts.first().map_or(String::new(), |p| p.1.clone()))),
                _ => {}
            }
        }
        for func in &f.funcs {
            if let Some((other, _)) = where_is.get(&func.name) {
                if *other != fi && func.is_pub && !is_special(&files[fi].path) && !is_special(&files[*other].path) {
                    problems.push((fi, Problem { at: func.at, code: "LYNRS010", message: format!("{} is also in {}: pages and browsers name functions without their file, so give one another name", func.name, files[*other].path) }));
                }
            }
            if func.is_pub {
                where_is.insert(func.name.clone(), (fi, func.at));
            }
            if func.is_component() {
                let code = func.code.as_ref();
                let mut closed = false;
                if let Some(c) = code {
                    c.exprs(&mut |e| {
                        closed |= has_handlers(e) || e.any(&mut |x| hook_of(x).is_some() || matches!(&x.kind, Kind::Jsx(el) if tags(el)));
                    });
                }
                let params = func.params.iter().map(|p| (p.name.clone(), p.ty.clone())).collect();
                k.comps.insert(func.name.clone(), Comp { params, closed, file: fi });
            }
        }
    }
    k.types = types;
    for public in [false, true] {
        // (a name that two files have is the one others can use)
        for func in files.iter().flat_map(|f| &f.funcs).filter(|f| f.is_pub == public && !f.is_component()) {
            learn(&mut k, func);
        }
    }
    k
}

/// What code that calls `func` has to know of it.
fn learn(k: &mut Known, func: &Func) {
    let name = func.name.clone();
    k.results.remove(&name);
    k.admin.remove(&name);
    k.fns.remove(&name);
    k.types.fns.insert(name.clone(), func.ret.clone());
    if func.code.is_some() || func.generic {
        return;
    }
    k.fns.insert(name.clone(), func.params.iter().filter(|p| !is_request(&p.ty)).map(|p| p.ty.clone()).collect());
    k.requests.insert(name.clone(), func.params.iter().enumerate().filter(|(_, p)| is_request(&p.ty)).map(|(i, _)| i).collect());
    if func.directives.admin.is_some() {
        k.admin.insert(name.clone());
    }
    if let Some(ok) = result_parts(&func.ret) {
        // (a handler gets the value: an error ends it, unless it looks at both with match)
        k.types.fns.insert(name.clone(), ok);
        k.results.insert(name);
    }
}

/// The component of a file of the pages folder that is its page, when none has a #[route].
fn page_of<'a>(f: &'a FileItems, prefix: &str) -> Result<Option<&'a Func>, Vec<&'a Func>> {
    if !f.path.starts_with(prefix) || f.funcs.iter().any(|x| x.returns_markup() && x.directives.route.is_some()) {
        return Ok(None);
    }
    let name = stem(&f.path);
    let comps: Vec<&Func> = f.funcs.iter().filter(|x| x.returns_markup() && x.is_pub && x.name.starts_with(char::is_uppercase)).collect();
    let wanted = name.replace(['_', '-', '[', ']', '.'], "");
    match comps.as_slice() {
        [] => Ok(None),
        [one] => Ok(Some(*one)),
        many => match many.iter().find(|c| c.name.to_ascii_lowercase() == wanted) {
            Some(c) => Ok(Some(*c)),
            None => Err(comps),
        },
    }
}

/// The functions that pages come to: from each page, what its code names, and so on. Browser code of a component that no
/// page has is in no browser.
fn reached(files: &[FileItems], prefix: &str) -> BTreeSet<(usize, usize)> {
    let mut by_name: HashMap<&str, Vec<(usize, usize)>> = HashMap::new();
    let mut seen: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut texts: Vec<&str> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let mut at = 0;
        for (j, func) in f.funcs.iter().enumerate() {
            by_name.entry(&func.name).or_default().push((i, j));
            if func.directives.route.is_some() || page_of(f, prefix).ok().flatten().is_some_and(|p| std::ptr::eq(p, func)) {
                seen.insert((i, j));
            }
            texts.push(&f.source[at.min(func.at)..func.at]); // (constants, methods...)
            at = func.body.end;
        }
        texts.push(&f.source[at..]);
    }
    let mut todo: Vec<(usize, usize)> = seen.iter().copied().collect();
    loop {
        while let Some((i, j)) = todo.pop() {
            let b = files[i].funcs[j].body;
            texts.push(&files[i].source[b.start..b.end]);
        }
        let Some(t) = texts.pop() else { return seen };
        for w in t.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            for f in by_name.get(w).into_iter().flatten() {
                if seen.insert(*f) {
                    todo.push(*f);
                }
            }
        }
    }
}


/// Whether markup has a component in it.
fn tags(el: &Element) -> bool {
    el.component || el.children.iter().any(|c| matches!(c, Child::Element(x) if tags(x)))
}

fn is_special(path: &str) -> bool {
    let n = stem(path);
    n == "layout" || n == "not_found" || n == "notfound"
}

fn stem(path: &str) -> String {
    crate::compiler::source_file::name(path).to_ascii_lowercase()
}

/// Reads and translates an app. `sources`: each file's path from the project's folder, and its text.
pub fn translate(sources: Vec<(String, String)>, pages_dir: &str) -> App {
    let dir = pages_dir.to_string();
    // (deeply nested code takes more stack than a thread usually has)
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || translate_here(sources, &dir))
        .expect("a thread")
        .join()
        .unwrap_or_else(|e| std::panic::resume_unwind(e))
}

fn translate_here(sources: Vec<(String, String)>, pages_dir: &str) -> App {
    let mut app = App::default();
    let mut problems: Vec<(usize, Problem)> = Vec::new();
    for (path, text) in &sources {
        app.files.push(scan(path, text));
    }
    for (i, f) in app.files.iter().enumerate() {
        for SyntaxError { at, message } in &f.errors {
            problems.push((i, Problem { at: *at, code: "LYNRS001", message: message.clone() }));
        }
        for SyntaxError { at, message } in &f.misread {
            problems.push((i, Problem { at: *at, code: "LYNRS011", message: message.clone() }));
        }
    }
    let known = known_of(&app.files, &mut problems);
    let files = std::mem::take(&mut app.files);

    // Components
    let prefix = format!("{}/", pages_dir.trim_matches('/'));
    let on_pages = reached(&files, &prefix);
    // What browser code calls: the file and the function. Nothing else is registered, so nothing else can be called
    let mut rpcs: BTreeSet<(usize, String)> = BTreeSet::new();
    // (also from components no page has)
    let mut named: BTreeSet<(usize, String)> = BTreeSet::new();
    let mut channels: BTreeSet<(String, String)> = BTreeSet::new();
    let mut texts: Vec<String> = Vec::new();
    let mut extras: Vec<Vec<(usize, String)>> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let mut out = Out { src: &f.source, text: String::new(), line: 1, inserts: vec![], next: 0, moved: vec![] };
        out.push(&imports(i, &files));
        // (a function of the file itself comes before one of another file with its name)
        let mut mine = None;
        for func in f.funcs.iter().filter(|x| !x.is_component()) {
            if files.iter().enumerate().any(|(j, g)| j != i && g.funcs.iter().any(|x| x.name == func.name)) {
                learn(mine.get_or_insert_with(|| known.clone()), func);
            }
        }
        let known = mine.as_ref().unwrap_or(&known);
        let mut at = 0;
        let mut extra: Vec<(usize, String)> = Vec::new();
        let mut spans: Vec<(Span, Option<&Func>)> = f.lyn_attrs.iter().map(|s| (*s, None)).collect();
        for func in &f.funcs {
            if func.code.is_some() {
                spans.push((Span { start: func.at, end: func.body.end }, Some(func)));
            }
        }
        // `//! ...` and `#![...]` can't follow what is added on the first line
        let b = f.source.as_bytes();
        let mut p = 0;
        loop {
            while p < b.len() && b[p].is_ascii_whitespace() {
                p += 1;
            }
            let end = if f.source[p..].starts_with("//!") {
                p + f.source[p..].find('\n').unwrap_or(f.source.len() - p)
            } else if f.source[p..].starts_with("#![") {
                super::parse::skip_balanced(b, p + 2)
            } else {
                break;
            };
            spans.retain(|s| s.0.start != p);
            spans.push((Span { start: p, end }, None));
            p = end;
        }
        spans.sort_by_key(|s| s.0.start);
        for (span, func) in spans {
            out.copy(at, span.start);
            at = span.end;
            let Some(func) = func else {
                out.sync(span.end);
                continue;
            };
            let Output { plan, js, helpers, rpcs: calls, channels: chans, features, problems: found } = emit::compile(&f.source, func, known);
            problems.extend(found.into_iter().map(|p| (i, p)));
            let here = f.funcs.iter().position(|x| std::ptr::eq(x, func)).is_some_and(|j| on_pages.contains(&(i, j)));
            for name in calls {
                let has = |j: usize| files[j].funcs.iter().any(|x| x.name == name && (j == i || x.is_pub));
                let Some(j) = has(i).then_some(i).or_else(|| (0..files.len()).find(|j| has(*j))) else {
                    problems.push((i, Problem { at: func.at, code: "LYNRS012", message: format!("{} calls {}(), which is another file's alone: make it `pub`", func.name, name) }));
                    continue;
                };
                if here {
                    if let Some((other, _)) = rpcs.iter().find(|r| r.1 == name && r.0 != j) {
                        problems.push((i, Problem { at: func.at, code: "LYNRS010", message: format!("browser code calls {}() of {} and of {}: browsers name functions without their file, so give one another name", name, files[*other].path, files[j].path) }));
                    }
                    rpcs.insert((j, name.clone()));
                }
                named.insert((j, name));
            }
            if here {
                channels.extend(chans);
            }
            let send = plan.send.clone();
            let island = plan.island;
            let mut inserts: Vec<(usize, String, Option<usize>)> = Vec::new();
            for (pos, list) in &plan.inserts {
                inserts.extend(list.iter().map(|(t, of)| (*pos, t.clone(), *of)));
            }
            let mut g = Gen { known, plan, sc: Scope::new(&known.types, func, &f.source), src: &f.source, problems: vec![], name: &func.name, depth: 0, last: false };
            let mut o = Out { src: &f.source, text: std::mem::take(&mut out.text), line: out.line, inserts, next: 0, moved: std::mem::take(&mut out.moved) };
            g.function(func, &mut o);
            // Every place the browser's code writes to must be marked in what the server sends, or it would go stale
            if !(g.plan.texts.is_empty() && g.plan.blocks.is_empty() && g.plan.elements.is_empty() && o.next == o.inserts.len()) {
                g.err(func.at, "LYNRS014", format!("a part of {} that changes with state isn't marked in its markup. This is a bug of lynrs: please report it with the component", func.name));
            }
            out.text = o.text;
            out.line = o.line;
            out.moved = o.moved;
            problems.extend(g.problems.into_iter().map(|p| (i, p)));
            if island {
                let asks: BTreeSet<usize> = js.split("__p.c").skip(1).filter_map(|s| s.chars().take_while(char::is_ascii_digit).collect::<String>().parse().ok()).collect();
                let flag = |b: bool, n: u8| if b { n } else { 0 };
                let bits = flag(features.blocks, 1) | flag(features.context, 2) | flag(features.server, 4) | flag(features.live, 8) | flag(features.call, 16);
                let line = line_of(&f.source, func.at);
                extra.push((line, format!(
                    "#[allow(non_upper_case_globals)] pub(crate) static __LYN_{}: lyn::rt::Comp = lyn::rt::Comp {{ name: {:?}, js: {:?}, helpers: &{:?}, features: {}, asks: &{:?}, send: |__isl| {{ {} }} }};",
                    func.name, func.name, js, helpers.iter().collect::<Vec<_>>(), bits, asks.iter().collect::<Vec<_>>(), send
                )));
                app.scripts.push((func.name.clone(), js));
            }
        }
        out.copy(at, f.source.len());
        texts.push(out.text);
        app.lines.push(Lines { own: f.source.matches('\n').count() as u32 + 1, added: vec![], moved: out.moved });
        extras.push(extra);
    }

    // Pages, endpoints, server functions, admin panels
    let mut spec = Spec::default();
    let mut words: HashMap<&str, usize> = HashMap::new();
    for f in &files {
        for w in f.source.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            *words.entry(w).or_default() += 1;
        }
    }
    // Those of the folders above a page are around it, the topmost first
    let mut layouts: Vec<LayoutFile> = Vec::new();
    let mut page_files: Vec<usize> = Vec::new();
    let times = |name: &str| words.get(name).copied().unwrap_or(0);
    let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
    for (i, f) in files.iter().enumerate() {
        let in_pages = f.path.starts_with(&prefix);
        let name = stem(&f.path);
        let routed = f.funcs.iter().any(|x| x.returns_markup() && x.directives.route.is_some());
        let page = page_of(f, &prefix).unwrap_or_else(|comps| {
            let names: Vec<&str> = comps.iter().map(|c| c.name.as_str()).collect();
            problems.push((i, Problem { at: comps[0].at, code: "LYNRS010", message: format!("which of {} is the page? Put #[route(\"GET\", \"/...\")] above it, or move the others to ui/components", names.join(", ")) }));
            None
        });
        if in_pages && !routed && is_special(&f.path) {
            if let Some(p) = page {
                let mut probs = idle_guards(p, false, true);
                if !p.directives.permissions.is_empty() {
                    probs.push(Problem { at: p.at, code: "LYNRS011", message: format!("{} is part of every page: put #[permission] on the pages", p.name) });
                }
                let layout = name == "layout";
                if layout {
                    if let Some(other) = layouts.iter().find(|l| l.name == p.name) {
                        probs.push(Problem { at: p.at, code: "LYNRS010", message: format!("{} is also the layout in {}: browsers know a layout by its function, so give this one another name", p.name, files[other.file].path) });
                    } else if let Some(other) = layouts.iter().find(|l| f.path.strip_prefix(&l.dir).is_some_and(|rest| !rest.contains('/'))) {
                        probs.push(Problem { at: p.at, code: "LYNRS010", message: format!("{} has the layout of this folder already: keep one of the two files", files[other.file].path) });
                    }
                }
                let mut args = Vec::new();
                for a in &p.params {
                    if layout && a.name == "children" {
                        args.push("lyn::rt::slot()".to_string());
                    } else if is_request(&a.ty) && a.ty.trim().starts_with("&") && !a.ty.contains("mut") {
                        args.push("__req".into());
                    } else {
                        probs.push(Problem { at: p.at, code: "LYNRS016", message: format!("{} can only take `children: Node` (the layout) and `&Request`, not `{}`", p.name, a.name) });
                    }
                }
                extras[i].push((line_of(&f.source, p.at), format!("pub(crate) fn __page_{}(__req: &mut lyn::Request) -> ::std::result::Result<lyn::Node, lyn::Response> {{ Ok({}({})) }}", p.name, p.name, args.join(", "))));
                let entry = format!("file{}::__page_{}", i, p.name);
                if layout {
                    let dir = f.path.rsplit_once('/').map_or("", |d| d.0).to_string() + "/";
                    layouts.push(LayoutFile { dir, name: p.name.clone(), file: i });
                } else {
                    if spec.not_found.is_some() {
                        let first = files[..i].iter().find(|o| o.path.starts_with(&prefix) && is_special(&o.path) && stem(&o.path) != "layout").map_or("", |o| &o.path);
                        probs.push(Problem { at: p.at, code: "LYNRS010", message: format!("{} is the not-found page of all pages already. Make this a component that the pages show", first) });
                    }
                    spec.not_found = Some(entry);
                }
                problems.extend(probs.into_iter().map(|p| (i, p)));
            }
            continue;
        }
        for func in &f.funcs {
            let line = line_of(&f.source, func.at);
            let d = &func.directives;
            let here: Option<(String, String)> = match &d.route {
                Some(r) => Some((r.method.to_ascii_uppercase(), r.path.clone())),
                None if page.is_some_and(|p| std::ptr::eq(p, func)) => Some(("GET".into(), infer_route_from_file(&f.path, pages_dir))),
                None => None,
            };
            let mut probs = Vec::new();
            let exposed = here.is_some() || (func.code.is_none() && (named.contains(&(i, func.name.clone())) || d.admin.is_some()));
            probs.extend(idle_guards(func, exposed, times(&func.name) > 1));
            if exposed && (func.is_async || func.generic) {
                probs.push(Problem { at: func.at, code: "LYNRS016", message: format!("{}() can't be {}: the server calls it with plain values", func.name, if func.is_async { "async" } else { "generic" }) });
            }
            for p in &d.permissions {
                spec.permissions.push(format!("({:?}, {:?}, {:?}, {:?}, {:?})", p.key, p.label.clone().unwrap_or_default(), p.group.clone().unwrap_or_default(), p.description.clone().unwrap_or_default(), f.path));
            }
            grants_in(func, &f.path, &f.source, &mut spec.grants);
            for o in &d.fields {
                if d.admin.is_none() {
                    probs.push(Problem { at: func.at, code: "LYNRS011", message: format!("#[field] is for a function with #[admin], and {}() has none", func.name) });
                } else if !func.params.iter().any(|p| p.name == o.name) {
                    probs.push(Problem { at: func.at, code: "LYNRS011", message: format!("#[field({:?})]: {}() has no parameter of that name", o.name, func.name) });
                }
            }
            let mut endpoint: Option<(String, String, Vec<String>)> = None;
            if let Some((method, path)) = here {
                let path = if path.starts_with('/') { path } else { format!("/{}", path) };
                if let Some(other) = seen.insert((method.clone(), path.clone()), format!("{} in {}", func.name, f.path)) {
                    probs.push(Problem { at: func.at, code: "LYNRS010", message: format!("{} {} is already {}", method, path, other) });
                }
                let in_path: Vec<String> = path.split('/').filter_map(|s| s.strip_prefix('{').and_then(|s| s.strip_suffix('}')).or_else(|| s.strip_prefix(':'))).map(str::to_string).collect();
                let in_path: Vec<String> = in_path.iter().map(|p| p.strip_suffix('*').unwrap_or(p).to_string()).collect();
                if path.trim_end_matches('/').split('/').rev().skip(1).any(|s| s.ends_with("*}")) {
                    probs.push(Problem { at: func.at, code: "LYNRS010", message: format!("{}: a parameter for several segments (`{{name*}}`) can only be the last", path) });
                }
                let route = Route { method: method.clone(), path: path.clone(), name: func.name.clone(), file: i };
                if func.returns_markup() {
                    for p in &func.params {
                        if !is_request(&p.ty) && !in_path.contains(&p.name) {
                            probs.push(Problem { at: func.at, code: "LYNRS016", message: format!("`{}` isn't in the page's address {}: a page gets what is in its address (`/{{{}}}`), and reads the rest itself (Page::query(\"{}\", \"\"), a `&Request` parameter)", p.name, path, p.name, p.name) });
                        }
                    }
                    let (lets, call) = wrap_params(func, "__req", &|n, t| format!("lyn::rt::path_param::<{}>(__req, {:?})?", t, n), &mut probs, "an address");
                    let call = if result_parts(&func.ret).is_some() { format!("lyn::rt::page_result({})", call) } else { format!("Ok({})", call) };
                    extras[i].push((line, format!("pub(crate) fn __page_{}(__req: &mut lyn::Request) -> ::std::result::Result<lyn::Node, lyn::Response> {{ {}{} }}", func.name, lets, call)));
                    spec.pages.push(format!("lyn::rt::serve::Page {{ method: {:?}, path: {:?}, name: {:?}, file: {:?}, render: file{}::__page_{}, guard: {}, layouts: ", method, path, func.name, f.path, i, func.name, guard_text(d, &f.path)));
                    page_files.push(i);
                    app.pages.push(route);
                } else {
                    let (lets, call) = wrap_params(func, "__req", &|n, t| if strip_ref(t).ends_with("UploadedFile") { format!("lyn::rt::upload(__req, {:?})?", n) } else { format!("lyn::rt::request_value::<{}>(__req, {:?})?", t, n) }, &mut probs, "a request");
                    let (ok, tried) = match result_parts(&func.ret) {
                        Some(ok) => (ok, format!("lyn::rt::tried({})?", call)),
                        None => (func.ret.clone(), call),
                    };
                    let kind = match strip_ref(&ok).rsplit("::").next().unwrap_or("") {
                        "Response" => "respond",
                        "str" | "String" => "respond_text",
                        "" | "()" => "respond_empty",
                        _ => "respond_json",
                    };
                    extras[i].push((line, format!("pub(crate) fn __end_{}(__req: &mut lyn::Request) -> ::std::result::Result<lyn::Response, lyn::Response> {{ {}Ok(lyn::rt::{}({})) }}", func.name, lets, kind, tried)));
                    spec.endpoints.push(format!("lyn::rt::serve::Endpoint {{ method: {:?}, path: {:?}, name: {:?}, file: {:?}, call: file{}::__end_{}, guard: {} }}", method, path, func.name, f.path, i, func.name, guard_text(d, &f.path)));
                    app.endpoints.push(route);
                    endpoint = Some((method, path, in_path));
                }
            }
            if rpcs.contains(&(i, func.name.clone())) && func.code.is_none() && d.admin.is_none() {
                let (lets, call) = wrap_params(func, "__req", &|n, t| {
                    let i = func.params.iter().filter(|p| !is_request(&p.ty)).position(|p| p.name == n).unwrap_or(0);
                    format!("lyn::rt::arg::<{}>(__args, {}, {:?})?", t, i, n)
                }, &mut probs, "a browser");
                extras[i].push((line, format!("pub(crate) fn __rpc_{}(__req: &lyn::Request, __args: &[lyn::Json]) -> ::std::result::Result<lyn::Json, lyn::RpcError> {{ {}{} }}", func.name, lets, reply(&func.ret, &call))));
                let names: Vec<String> = func.params.iter().filter(|p| !is_request(&p.ty)).map(|p| format!("{:?}", p.name)).collect();
                spec.rpcs.push(format!("lyn::rt::serve::Rpc {{ name: {:?}, file: {:?}, params: &[{}], call: file{}::__rpc_{}, service: {:?}, guard: {} }}", func.name, f.path, names.join(", "), i, func.name, d.service.clone().unwrap_or_default(), guard_text(d, &f.path)));
                app.rpcs.push((func.name.clone(), i));
            }
            let called = rpcs.contains(&(i, func.name.clone())) && d.admin.is_none();
            let place = endpoint.as_ref().map(|(m, p, _)| (m.as_str(), p.as_str()));
            let found = (d.admin.is_none() && func.code.is_none() && (called || endpoint.is_some())).then(|| found_for_admin(func, &f.path, place)).flatten();
            if let Some(a) = d.admin.as_ref().filter(|a| func.code.is_none() && !a.hidden).or(found.as_ref()) {
                // An endpoint is called at its address, and what browsers call by its name; the rest only here
                let kind = if endpoint.is_some() { "endpoint" } else if called { "rpc" } else { "admin_rpc" };
                let call = if kind == "admin_rpc" {
                    let (lets, call) = wrap_params(func, "__req", &|n, t| format!("lyn::rt::admin_arg::<{}>(__args, {:?})?", t, n), &mut probs, "a form");
                    extras[i].push((line, format!("pub(crate) fn __admin_{}(__req: &lyn::Request, __args: &lyn::Json) -> ::std::result::Result<lyn::Json, lyn::RpcError> {{ {}{} }}", func.name, lets, reply(&func.ret, &call))));
                    if func.params.iter().any(|p| p.ty.contains("UploadedFile")) {
                        probs.push(Problem { at: func.at, code: "LYNRS016", message: format!("{}() gets a file only at an address: add #[route(\"POST\", \"/api/admin/...\")], or take the text of the file as `csv: String`", func.name) });
                    }
                    format!("Some(file{}::__admin_{})", i, func.name)
                } else {
                    "None".into()
                };
                let cols: Vec<String> = a.columns.iter().flat_map(|c| c.split(',')).map(|c| format!("{:?}", c.trim())).collect();
                let (params, upload) = admin_params(func, &known.types, a.panel_type == Some(crate::compiler::AdminPanelType::ImportCsv), endpoint.as_ref().map(|e| (e.0.as_str(), e.2.as_slice())), kind);
                let (method, path) = place.unwrap_or(("POST", ""));
                // (the Console writes the values into `/orders/{id}`)
                let path = path.split('/').map(|s| if let Some(p) = s.strip_prefix(':') { format!("{{{}}}", p) } else { s.replace("*}", "}") }).collect::<Vec<_>>().join("/");
                spec.admin.push(format!(
                    "lyn::rt::serve::Admin {{ name: {:?}, file: {:?}, line: {}, called: {:?}, method: {:?}, path: {:?}, in_path: &{:?}, upload: {}, found: {}, group: {:?}, group_order: {:?}, kind: {:?}, title: {:?}, description: {:?}, icon: {:?}, order: {}, columns: &[{}], confirm: {}, danger: {}, ability: {}, submit: {:?}, auto_load: {:?}, params: &[{}], call: {}, guard: {} }}",
                    func.name, f.path, line, kind, method, path, endpoint.as_ref().map_or(vec![], |e| e.2.clone()), upload, found.is_some(), a.group, a.group_order, a.panel_type.unwrap_or(crate::compiler::AdminPanelType::Table).as_str(),
                    a.title.clone().unwrap_or_default(), a.description.clone().or_else(|| d.doc_summary.clone()).unwrap_or_default(), a.icon.clone().unwrap_or_default(),
                    a.order, cols.join(", "), some(&a.confirm), a.danger, some(&a.ability), a.submit_label.clone().unwrap_or_default(), a.auto_load, params.join(", "), call, guard_text(d, &f.path)
                ));
            }
            problems.extend(probs.into_iter().map(|p| (i, p)));
        }
        // JSON for the project's own types
        for it in &f.items {
            let line = line_of(&f.source, it.at);
            if it.lifetimes_or_types {
                continue;
            }
            if it.kind == "struct" && it.parts.iter().all(|(_, t)| known.types.sendable(t, &mut vec![it.name.clone()])) {
                let to: Vec<String> = it.parts.iter().map(|(n, _)| format!("({:?}, lyn::rt::to_json(&self.{}))", n, n)).collect();
                let from: Vec<String> = it.parts.iter().map(|(n, _)| format!("{}: lyn::rt::field(__v, {:?})?", n, n)).collect();
                extras[i].push((line, format!("impl lyn::rt::ToJson for {} {{ fn to_json(&self) -> lyn::Json {{ lyn::rt::object(vec![{}]) }} }}", it.name, to.join(", "))));
                extras[i].push((line, format!("impl lyn::rt::FromJson for {} {{ fn from_json(__v: &lyn::Json) -> ::std::result::Result<Self, ::std::string::String> {{ lyn::rt::expect_object(__v)?; Ok({} {{ {} }}) }} }}", it.name, it.name, from.join(", "))));
            }
            if it.kind == "enum" && !it.parts.is_empty() && it.parts.iter().all(|p| p.1.is_empty()) {
                let to: Vec<String> = it.parts.iter().map(|(n, _)| format!("{}::{} => {:?}", it.name, n, n)).collect();
                let from: Vec<String> = it.parts.iter().map(|(n, _)| format!("Some({:?}) => Ok({}::{})", n, it.name, n)).collect();
                extras[i].push((line, format!("impl lyn::rt::ToJson for {} {{ fn to_json(&self) -> lyn::Json {{ lyn::Json::from(match self {{ {} }}) }} }}", it.name, to.join(", "))));
                extras[i].push((line, format!("impl lyn::rt::ToNode for {} {{ fn to_node(&self) -> lyn::Node {{ lyn::rt::node(&lyn::rt::to_json(self)) }} }}", it.name)));
                extras[i].push((line, format!("impl lyn::rt::ToAttr for {} {{ fn to_attr(&self) -> lyn::core::AttrValue {{ lyn::rt::ToAttr::to_attr(&lyn::rt::to_json(self)) }} }}", it.name)));
                extras[i].push((line, format!("impl lyn::rt::FromJson for {} {{ fn from_json(__v: &lyn::Json) -> ::std::result::Result<Self, ::std::string::String> {{ match __v.as_str() {{ {}, _ => Err(\"isn't one of its values\".into()) }} }} }}", it.name, from.join(", "))));
            }
        }
    }
    for (i, mut text) in texts.into_iter().enumerate() {
        text.push('\n');
        for (line, t) in &extras[i] {
            text.push_str(&t.replace('\n', " "));
            text.push('\n');
            app.lines[i].added.push(*line as u32);
        }
        app.rust.push(text);
    }
    layouts.sort_by(|a, b| (a.dir.len(), &a.dir).cmp(&(b.dir.len(), &b.dir)));
    let around = |path: &str| -> Vec<usize> {
        // (a page elsewhere, with a #[route], has the one of all pages)
        let path = if path.starts_with(&prefix) { path } else { &prefix };
        layouts.iter().enumerate().filter(|(_, l)| path.starts_with(&l.dir)).map(|(n, _)| n).collect()
    };
    for (p, i) in spec.pages.iter_mut().zip(&page_files) {
        p.push_str(&format!("&{:?} }}", around(&files[*i].path)));
        app.page_layouts.push(around(&files[*i].path));
    }
    app.layouts = layouts.iter().map(|l| Route { method: String::new(), path: l.dir.clone(), name: l.name.clone(), file: l.file }).collect();
    spec.outer = around(&prefix);
    spec.layouts = layouts.iter().map(|l| format!("lyn::rt::serve::Layout {{ name: {:?}, file: {:?}, render: file{}::__page_{} }}", l.name, files[l.file].path, l.file, l.name)).collect();
    app.main = spec.main(&files, &app.lines, &channels);
    for (i, p) in problems {
        let at = loc_at(&files[i].source, p.at);
        app.problems.push(Diagnostic { file: files[i].path.clone(), line: at.line, col: at.col, severity: DiagnosticSeverity::Error, code: p.code.into(), message: p.message, hint: None });
    }
    app.problems.sort_by(|a, b| (&a.file, a.line, a.col).cmp(&(&b.file, b.line, b.col)));
    app.problems.dedup();
    app.files = files;
    app
}

/// What a file can use of the others: everything `pub` in them that it has no name for itself.
fn imports(i: usize, files: &[FileItems]) -> String {
    let mine: BTreeSet<&str> = files[i].funcs.iter().map(|f| f.name.as_str()).chain(files[i].items.iter().map(|t| t.name.as_str())).collect();
    let mut from: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (j, f) in files.iter().enumerate() {
        if i == j || is_special(&f.path) {
            continue;
        }
        for n in f.funcs.iter().filter(|f| f.is_pub).map(|f| f.name.as_str()).chain(f.items.iter().filter(|t| t.is_pub).map(|t| t.name.as_str())) {
            let l = from.entry(n).or_default();
            if !l.contains(&j) {
                l.push(j);
            }
        }
    }
    let words: BTreeSet<&str> = files[i].source.split(|c: char| !(c.is_alphanumeric() || c == '_')).collect();
    let own_use = |n: &str| {
        // `use crate::x::name;` of the file's own
        files[i].source.lines().any(|l| l.trim_start().starts_with("use ") && l.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == n))
    };
    let mut out = String::from("use lyn::rt::prelude::*; ");
    for (n, l) in from {
        if l.len() == 1 && words.contains(n) && !mine.contains(n) && !own_use(n) {
            out.push_str(&format!("use crate::file{}::{}; ", l[0], n));
        }
    }
    out
}

struct LayoutFile {
    /// Its folder, with a / at the end
    dir: String,
    name: String,
    file: usize,
}

#[derive(Default)]
struct Spec {
    pages: Vec<String>,
    endpoints: Vec<String>,
    rpcs: Vec<String>,
    admin: Vec<String>,
    permissions: Vec<String>,
    grants: Vec<String>,
    layouts: Vec<String>,
    outer: Vec<usize>,
    not_found: Option<String>,
}

impl Spec {
    fn main(&self, files: &[FileItems], lines: &[Lines], channels: &BTreeSet<(String, String)>) -> String {
        let mut s = String::from("// Written by lynrs: the app's pages, endpoints and server functions, and the server that runs them.\n#![allow(warnings)]\n");
        for (i, f) in files.iter().enumerate() {
            s.push_str(&format!("mod file{}; // {}\n", i, f.path));
        }
        s.push_str("/*BOOTSTRAP*/\n");
        let opt = |o: &Option<String>| o.as_ref().map_or("None".to_string(), |o| format!("Some({})", o));
        s.push_str("static SPEC: lyn::rt::serve::Spec = lyn::rt::serve::Spec {\n");
        s.push_str(&format!("    pages: &[{}],\n", self.pages.join(",\n        ")));
        s.push_str(&format!("    endpoints: &[{}],\n", self.endpoints.join(",\n        ")));
        s.push_str(&format!("    rpcs: &[{}],\n", self.rpcs.join(",\n        ")));
        s.push_str(&format!("    admin: &[{}],\n", self.admin.join(",\n        ")));
        s.push_str(&format!("    permissions: &[{}],\n", self.permissions.join(", ")));
        s.push_str(&format!("    grants: &[{}],\n", self.grants.join(", ")));
        s.push_str(&format!("    channels: &{:?},\n", channels.iter().collect::<Vec<_>>()));
        s.push_str(&format!("    layouts: &[{}],\n    outer: &{:?},\n    not_found: {},\n    setup: SETUP,\n", self.layouts.join(", "), self.outer, opt(&self.not_found)));
        let sources: Vec<String> = files.iter().zip(lines).map(|(f, l)| format!("lyn::native::place::Source {{ path: {:?}, lines: {}, added: &{:?}, moved: &{:?} }}", f.path, l.own, l.added, l.moved)).collect();
        s.push_str(&format!("    sources: &[{}],\n}};\n", sources.join(",\n        ")));
        s.push_str("fn main() -> std::process::ExitCode {\n    lyn::rt::serve::main(&SPEC)\n}\n");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::AdminPanelType as T;

    fn func(params: &str, name: &str) -> Func {
        scan("ui/admin/shop.lynrs", &format!("pub fn {name}({params}) -> i64 {{ 1 }}")).funcs.remove(0)
    }

    /// Errors name a line of the app's file. In every app of this repository each statement is on that line of its Rust, and what
    /// is computed ahead of its markup is known to be of another.
    #[test]
    fn statements_stay_on_their_lines() {
        let words = |t: &str| t.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|w| !w.is_empty()).map(str::to_string).collect::<BTreeSet<_>>();
        let is_text = |made: &str, line: &str| made.split(line).next().and_then(|b| b.rsplit_once("lyn::rt::text(\"")).is_some_and(|(_, b)| !b.contains("\")"));
        let (mut stay, mut ahead) = (0, 0);
        for dir in ["examples/coop", "examples/kanban", "examples/roster", "examples/site", "examples/taskboard", "tests/accounts_app", "tests/activity_app", "tests/native_app", "tests/pages_app", "tests/parity_app", "tests/server_app"] {
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
            let config = crate::compiler::LynConfig::load(&dir);
            let app = translate(crate::native::run::sources(&dir, &config), &crate::native::run::pages_dir(&config));
            assert!(app.problems.is_empty() && !app.files.is_empty(), "{:?}", app.problems);
            for ((f, rust), lines) in app.files.iter().zip(&app.rust).zip(&app.lines) {
                let source: Vec<&str> = f.source.split('\n').map(str::trim).collect();
                let made: Vec<&str> = rust.lines().take(source.len()).collect();
                assert_eq!(rust.lines().count(), source.len() + lines.added.len(), "{}", f.path);
                for (n, line) in source.iter().enumerate().filter(|(_, l)| l.len() > 8 && source.iter().filter(|o| o.contains(**l)).count() == 1) {
                    let there: Vec<usize> = (0..made.len()).filter(|i| made[*i].contains(line) && !is_text(made[*i], line)).collect();
                    // (markup, and what only a browser runs, is written otherwise)
                    assert!(there.is_empty() || there == [n], "{}:{} is on {there:?}: {line}", f.path, n + 1);
                    stay += there.len();
                }
                for (line, from, to, of) in &lines.moved {
                    let text: String = made[*line as usize - 1].chars().skip(*from as usize - 1).take((to - from) as usize).collect();
                    assert!(text.contains("__isl.") && text.ends_with([';', '}']) && words(&text).intersection(&words(source[*of as usize - 1])).next().is_some(), "{}:{of}: {text}", f.path);
                    assert_eq!((lines.in_file(*line, *from), lines.in_file(*line, to - 1), lines.in_file(*line, *to)), (*of as usize, *of as usize, *line as usize));
                    ahead += 1;
                }
            }
        }
        assert!(stay > 1500 && ahead > 50, "{stay} {ahead}");
    }

    /// What the server computes for the browser, though the page as it is at first doesn't show it: it may fail, and the page is
    /// fine. What the component comes to anyway may not.
    #[test]
    fn what_a_page_may_do_without() {
        let source = r#"
#[derive(Clone)]
pub struct Item { name: String, tags: Vec<String> }

pub fn Index(items: Vec<Item>) -> Node {
    let mut n = state(0);
    let mut open: Vec<i64> = state(vec![]);
    let label = if n > 0 { items[1].name.clone() } else { String::new() };
    return (
        <main title={format!("{} {}", n, items[2].name)}>
            <button onClick={|| n = items[3]
                .tags // of the fourth
                .len() as i64}>{n}{label}</button>
            {if n > 1 {
                <b>{items[4]
                    /* the
                       fifth */
                    .name.clone()}</b>
            } else {
                <i>{items[5].name.clone()}</i>
            }}
            {if n > 2 && items[6].tags.is_empty() { <u>none</u> }}
            {match n { 3 => items[7].name.clone(), _ => String::new() }}
            {open.iter().map(|o| <li>{o}{items[8].name.clone()}</li>).collect::<Vec<_>>()}
            {if !items.is_empty() { <p class={if n > 0 { "on" } else { "off" }}>{format!("{}{}", items[9].name, n)}</p> }}
            <p permission="items.edit">{if n > 1 { "more" } else { "few" }}</p>
        </main>
    );
}
"#;
        let app = translate(vec![("ui/components/index.lynrs".into(), source.into())], "ui/pages");
        assert!(app.problems.is_empty(), "{:?}", app.problems);
        let (rust, lines) = (&app.rust[0], &app.lines[0]);
        let line = |text: &str| 1 + source.lines().position(|l| l.contains(text)).unwrap_or_else(|| panic!("{text}"));
        for (n, how) in [(1, "try_value"), (2, "value"), (3, "try_value"), (4, "try_value"), (5, "try_value"), (6, "try_cond"), (7, "try_value"), (8, "try_value"), (9, "value")] {
            let item = format!("items[{n}]");
            // (it is there twice: the component comes to most of them where they are)
            let (at, col) = rust.lines().enumerate().find_map(|(l, t)| Some((l, t[..t.find(&format!("&({item}")).or_else(|| t.find(&format!("|| ({item}")))?].chars().count()))).unwrap_or_else(|| panic!("{item}: {rust}"));
            let before: String = rust.lines().nth(at).unwrap().chars().take(col).collect();
            assert_eq!(before.rsplit("__isl.").next().unwrap().split('(').next(), Some(how), "{item}: {before}");
            assert_eq!(lines.in_file(at as u32 + 1, col as u32 + 1), line(&item), "{item}: {before}");
        }
        assert!(rust.contains(r#"__isl.cond("#) && !rust.contains(r#"try_cond(0, || (lyn::rt::is_allowed"#), "{rust}");
    }

    /// What the Console makes of a function by its name, its address and its folder, when nothing else says it.
    #[test]
    fn a_function_without_the_attribute() {
        let kind = |params: &str, name: &str, place: Option<(&str, &str)>| {
            let a = found_for_admin(&func(params, name), "ui/shop/admin/tools.lynrs", place).unwrap();
            (a.panel_type.unwrap(), a.danger, a.auto_load != Some(false))
        };
        for (params, name, want) in [
            ("", "admin_sales_summary", T::Stats), ("", "audit_events", T::Log), ("", "sales_by_day_chart", T::Chart), ("", "server_status", T::Detail), ("id: i64", "show_order", T::Detail),
            ("", "list_orders", T::Table), ("q: String", "search_people", T::Table),
        ] {
            assert_eq!(kind(params, name, None), (want, false, true), "{name}");
        }
        for (params, name, want) in [
            ("", "reindex", T::Action), ("id: i64", "reindex_one", T::Form), ("", "run_billing", T::Action), ("id: i64", "run_billing", T::Action), ("title: String", "create_order", T::Form),
            ("", "send_all", T::Action), ("csv: String", "import_orders", T::ImportCsv), ("text: String", "csv_import", T::ImportCsv), ("req: &Request", "refresh", T::Action),
        ] {
            assert_eq!(kind(params, name, None), (want, false, false), "{name}");
        }
        for (params, name, want) in [("", "purge_logs", T::Action), ("id: i64", "delete_order", T::Form)] {
            assert_eq!(kind(params, name, None), (want, true, false), "{name}");
        }
        // "login" is no log, and what is called stats but changes something is no report
        assert_eq!((kind("", "login_all", None).0, kind("", "update_stats", None).0), (T::Action, T::Action));
        assert_eq!(kind("", "orders", Some(("GET", "/api/admin/orders"))), (T::Table, false, true), "what only reads is shown at once");
        assert_eq!(kind("", "orders", Some(("POST", "/api/admin/orders"))), (T::Action, false, false));
        assert_eq!(kind("", "orders", Some(("DELETE", "/api/admin/orders"))), (T::Action, true, false));
        assert_eq!(kind("file: lyn::http::UploadedFile", "take", Some(("POST", "/api/admin/orders/import"))).0, T::ImportCsv);

        let group = |name: &str, file: &str, place: Option<(&str, &str)>, attr: &str| {
            let f = scan(file, &format!("{attr}\npub fn {name}() -> i64 {{ 1 }}")).funcs.remove(0);
            found_for_admin(&f, file, place).map(|a| (a.group, a.title.unwrap()))
        };
        assert_eq!(group("list_all", "ui/admin/big_shop/a.lynrs", None, ""), Some(("Big Shop".into(), "List All".into())));
        assert_eq!(group("list_all", "ui/admin/a.lynrs", None, ""), Some(("General".into(), "List All".into())));
        assert_eq!(group("one", "ui/pages/a.lynrs", Some(("GET", "/api/admin/{shop}/gift-cards")), ""), Some(("Gift Cards".into(), "One".into())));
        assert_eq!(group("admin_ping", "ui/pages/a.lynrs", None, ""), Some(("General".into(), "Admin Ping".into())));
        assert_eq!(group("ping", "ui/pages/a.lynrs", None, "#[auth(\"Admin.tools\")]"), Some(("General".into(), "Ping".into())));
        for (name, file, place) in [("list_all", "ui/pages/a.lynrs", None), ("list_all", "ui/administration/a.lynrs", None), ("badmin_x", "ui/pages/a.lynrs", None), ("x", "ui/pages/a.lynrs", Some(("GET", "/api/administrators")))] {
            assert_eq!(group(name, file, place, ""), None, "{name} {file}");
        }
    }

    /// An attribute that looks like a guard and isn't one would show the element to everybody.
    #[test]
    fn attributes_of_elements_that_are_misspelt() {
        let codes = |attr: &str| {
            let app = translate(vec![("ui/components/a.lynrs".into(), format!("pub fn A() -> Node {{\n    return (\n        <main {attr}>x</main>\n    );\n}}\n"))], "ui/pages");
            app.problems.iter().map(|p| (p.code.clone(), p.line, p.message.clone())).collect::<Vec<_>>()
        };
        for (attr, code) in [
            ("permision=\"x\"", "LYNRS004"), ("Permission=\"x\"", "LYNRS004"), ("permissions=\"x\"", "LYNRS004"), ("requires=\"x\"", "LYNRS004"), ("can=\"x\"", "LYNRS004"),
            ("onClik={|| {}}", "LYNRS006"), ("onKeydwn={|| {}}", "LYNRS006"),
        ] {
            let found = codes(attr);
            assert!(found.len() == 1 && found[0].0 == code && found[0].1 == 3, "{attr}: {found:?}");
        }
        for attr in ["permission=\"x\"", "class=\"can\"", "data-permission=\"x\"", "role=\"main\"", "onClick={|| {}}", "onKeyDown={|| {}}", "onChanged={|| {}}", "onRated={|| {}}"] {
            assert!(codes(attr).is_empty(), "{attr}: {:?}", codes(attr));
        }
        // A component has the names it asks for, and an element of the app's own too
        let codes = |markup: &str| {
            let source = format!("pub fn Editor(permissions: &[String], can: bool) -> Node {{\n    return (<p>{{permissions.len()}} {{can}}</p>);\n}}\npub fn A(all: Vec<String>) -> Node {{\n    return (<main>{markup}</main>);\n}}\n");
            translate(vec![("ui/components/a.lynrs".into(), source)], "ui/pages").problems.iter().map(|p| p.code.clone()).collect::<Vec<_>>()
        };
        for markup in ["<Editor permissions={&all} can={true} />", "<role-editor permissions=\"a b\" can=\"x\" onClik={|| {}}></role-editor>"] {
            assert!(codes(markup).is_empty(), "{markup}: {:?}", codes(markup));
        }
        assert_eq!(codes("<Editor permision=\"x\" permissions={&all} can={true} />"), ["LYNRS013"]);
        assert_eq!(codes("<role-editor permision=\"x\"></role-editor>"), ["LYNRS004"]);
    }

    /// The input that each kind of parameter gets.
    #[test]
    fn a_form_of_the_parameters() {
        let types = Types::default();
        let field = |params: &str, place: Option<(&str, &[String])>, kind: &str| {
            let (fields, file) = admin_params(&func(params, "f"), &types, false, place, kind);
            let of = |k: &str| fields[0].split(&format!("{k}: ")).nth(1).unwrap().split(',').next().unwrap().trim_matches('"').to_string();
            (format!("{} {} {} {}", of("value"), of("input"), of("source"), of("required")), file)
        };
        for (params, want) in [
            ("n: i64", "int number arg true"), ("n: Option<u8>", "int number arg false"), ("n: f64", "float number arg true"), ("on: bool", "bool checkbox arg false"), ("on: Option<bool>", "string select arg false"),
            ("api_token: String", "string password arg true"), ("email: String", "string email arg true"), ("due_date: String", "string date arg true"), ("site_url: String", "string url arg true"), ("note: String", "string textarea arg true"),
            ("name: String", "string text arg true"), ("ids: Vec<i64>", "array json arg true"), ("rest: Json", "mixed json arg true"),
        ] {
            assert_eq!(field(params, None, "admin_rpc"), (want.into(), false), "{params}");
        }
        assert_eq!(field("on: Option<bool>", None, "rpc").0, "bool checkbox arg false");
        let parts = ["shop".to_string()];
        assert_eq!(field("shop: String", Some(("GET", &parts)), "endpoint").0, "string text path true");
        assert_eq!(field("name: String", Some(("DELETE", &parts)), "endpoint").0, "string text query true");
        assert_eq!(field("name: String", Some(("PUT", &parts)), "endpoint").0, "string text body true");
        assert_eq!(field("doc: Option<lyn::http::UploadedFile>", Some(("POST", &parts)), "endpoint"), ("mixed file file false".into(), true));
    }
}
