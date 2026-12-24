//! Core SSR HTML5 rendering, island hydration wrappers, reactive `Page` metadata,
//! and shared `Context` access policies (`ServerOnly`, `Allow`, `Guard`, `Strict`).
//!
//! Security hardening baked into SSR:
//! - H-25: `safe_url(url, attr)` blocks `javascript:`, `vbscript:`, and `data:` (keeping `data:image/`
//!   ONLY on `src`, `poster`, and `srcset`; validating every candidate in `srcset`).
//! - H-25: Dynamic attributes starting with `on` or equal to `srcdoc` are never rendered from data.
//! - H-27: Island state `<script type="application/json">` uses `to_script_json()` escaping
//!   `<`, `>`, `&`, `'`, U+2028, and U+2029.
//! - H-08/H-09: `Page::redirect()` rejects CR/LF/NUL and cross-origin URLs unless `external = true`.

use std::collections::BTreeMap;
use std::sync::{Arc, RwLock};

use crate::json::Json;
use crate::sync::Held;

pub const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

pub const BOOL_ATTRS: &[&str] = &[
    "disabled", "checked", "selected", "readonly", "required", "multiple", "hidden", "open",
    "autofocus", "novalidate",
];

pub const URL_ATTRS: &[&str] = &[
    "href", "xlink:href", "src", "action", "formaction", "poster", "cite", "srcset",
];

pub const IMAGE_ATTRS: &[&str] = &["src", "poster", "srcset"];

pub const SAFE_SCHEMES: &[&str] = &["http", "https", "mailto", "tel", "sms", "blob"];

pub const STRING_BOOLEANS: &[&str] = &["draggable", "spellcheck", "contenteditable"];

#[derive(Debug, Clone)]
pub enum AttrValue {
    Str(String),
    Bool(bool),
    Null,
}

#[derive(Debug, Clone)]
pub struct Attr {
    pub name: String,
    pub value: AttrValue,
}

impl Attr {
    pub fn str(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: AttrValue::Str(value.into()),
        }
    }

    pub fn boolean(name: impl Into<String>, value: bool) -> Self {
        Self {
            name: name.into(),
            value: AttrValue::Bool(value),
        }
    }

    pub fn null(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: AttrValue::Null,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawHtml(pub String);

#[derive(Debug, Clone)]
pub enum Node {
    Empty,
    Text(String),
    Raw(String),
    Comment(String),
    Element {
        tag: String,
        attrs: Vec<Attr>,
        children: Vec<Node>,
    },
    Fragment(Vec<Node>),
    Island {
        id: String,
        component: String,
        state: Json,
        props: Json,
        live: Option<Json>,
        calls: Option<Json>,
        child: Box<Node>,
    },
}

impl Node {
    pub fn empty() -> Self {
        Node::Empty
    }

    pub fn text(s: impl Into<String>) -> Self {
        Node::Text(s.into())
    }

    pub fn raw(html: impl Into<String>) -> Self {
        Node::Raw(html.into())
    }

    pub fn comment(text: impl Into<String>) -> Self {
        Node::Comment(text.into())
    }

    pub fn el(tag: impl Into<String>, attrs: Vec<Attr>, children: Vec<Node>) -> Self {
        Node::Element {
            tag: tag.into(),
            attrs,
            children,
        }
    }

    pub fn fragment(children: Vec<Node>) -> Self {
        Node::Fragment(children)
    }

    pub fn island(
        id: impl Into<String>,
        component: impl Into<String>,
        state: Json,
        props: Json,
        child: Node,
    ) -> Self {
        Node::Island {
            id: id.into(),
            component: component.into(),
            state,
            props,
            live: None,
            calls: None,
            child: Box::new(child),
        }
    }

    /// Renders this node tree to an HTML5 string with full XSS & URL sanitization.
    pub fn render(&self) -> String {
        let mut out = String::new();
        self.render_into(&mut out);
        out
    }

    pub fn render_into(&self, out: &mut String) {
        match self {
            Node::Empty => {}
            Node::Text(s) => escape_html_into(out, s),
            Node::Raw(s) => out.push_str(s),
            Node::Comment(c) => {
                out.push_str("<!--");
                // (`>`, `->` and `--!>` end one too)
                out.push_str(&c.replace('>', "&gt;"));
                out.push_str("-->");
            }
            Node::Fragment(children) => {
                for ch in children {
                    ch.render_into(out);
                }
            }
            Node::Element { tag, attrs, children } => {
                let clean_tag = sanitize_tag_name(tag);
                if clean_tag.is_empty() {
                    return;
                }
                // HTML has no value on these two: a select shows an option that says so, a textarea what is between its tags
                let value = attrs.iter().rev().find(|a| a.name == "value" && matches!(clean_tag.as_str(), "select" | "textarea")).map(|a| text_of_value(&a.value));
                let value = value.as_deref();
                let mut chosen = Vec::new();
                let children = match value {
                    None => children,
                    Some(v) if clean_tag == "select" => {
                        let mut found = false;
                        chosen.extend(children.iter().map(|c| choose(c, v, &mut found)));
                        &chosen
                    }
                    Some(v) => {
                        // (the browser leaves out a line break right after the tag)
                        chosen.push(Node::Text(format!("{}{}", if v.starts_with(['\n', '\r']) { "\n" } else { "" }, v)));
                        &chosen
                    }
                };
                let mut raw_inner: Option<String> = None;
                out.push('<');
                out.push_str(&clean_tag);
                for attr in attrs {
                    let mapped_name = match attr.name.as_str() {
                        "className" => "class",
                        "htmlFor" => "for",
                        other => other,
                    };
                    // Never leak `permission=` into HTML DOM (RBAC parity with Lyn PHP)
                    if mapped_name == "permission" || mapped_name == "key" || (mapped_name == "value" && value.is_some()) {
                        continue;
                    }
                    if mapped_name == "html" {
                        if let AttrValue::Str(s) = &attr.value {
                            raw_inner = Some(s.clone());
                            out.push_str(" data-pe-html=\"\"");
                        }
                        continue;
                    }
                    render_attribute_into(out, mapped_name, &attr.value);
                }
                out.push('>');
                if VOID_ELEMENTS.contains(&clean_tag.as_str()) {
                    return;
                }
                if let Some(html) = raw_inner {
                    out.push_str(&html);
                } else {
                    for ch in children {
                        ch.render_into(out);
                    }
                }
                out.push_str("</");
                out.push_str(&clean_tag);
                out.push('>');
            }
            Node::Island {
                id,
                component,
                state,
                props,
                live,
                calls,
                child,
            } => {
                // Attach data-pe-id & data-pe-comp directly onto the root element if possible,
                // otherwise wrap in a `<div data-pe-id="..." data-pe-comp="...">`.
                match child.as_ref() {
                    Node::Element { tag, attrs, children } => {
                        let mut merged = Vec::with_capacity(attrs.len() + 2);
                        merged.push(Attr::str("data-pe-id", id.clone()));
                        merged.push(Attr::str("data-pe-comp", component.clone()));
                        merged.extend(attrs.iter().cloned());
                        let wrapped = Node::Element {
                            tag: tag.clone(),
                            attrs: merged,
                            children: children.clone(),
                        };
                        wrapped.render_into(out);
                    }
                    other => {
                        out.push_str("<div data-pe-id=\"");
                        escape_attr_into(out, id);
                        out.push_str("\" data-pe-comp=\"");
                        escape_attr_into(out, component);
                        out.push_str("\">");
                        other.render_into(out);
                        out.push_str("</div>");
                    }
                }
                let mut payload = Json::object();
                payload.insert("state", state.clone());
                payload.insert("props", props.clone());
                if let Some(lv) = live {
                    payload.insert("live", lv.clone());
                }
                if let Some(cl) = calls {
                    payload.insert("calls", cl.clone());
                }
                out.push_str("<script type=\"application/json\" data-pe-state=\"");
                escape_attr_into(out, id);
                out.push_str("\">");
                out.push_str(&payload.to_script_json());
                out.push_str("</script>");
            }
        }
    }
}

pub fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    escape_html_into(&mut out, s);
    out
}

pub fn escape_html_into(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
}

pub fn escape_attr_into(out: &mut String, s: &str) {
    escape_html_into(out, s);
}

/// Escapes `;`, `{`, and `}` in CSS style values (matching `Lyn\Runtime\Html::cssEscape()`).
pub fn css_escape(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut chars = css.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push('\\');
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else if matches!(c, ';' | '{' | '}') {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

/// Sanitizes a URL attribute value matching H-25 and `Lyn\Runtime\Html::safeUrl()` / `runtime/lyn.js`.
/// Blocks `javascript:`, `vbscript:`, and `data:` (allowing `data:image/` ONLY on `src`, `poster`, `srcset`).
/// For `srcset`, validates every comma-separated candidate URL; any unsafe candidate blanks the whole list.
pub fn safe_url(url: &str, attr: &str) -> String {
    let lower_attr = attr.to_ascii_lowercase();
    if lower_attr == "srcset" {
        let all_ok = url.split(',').all(|candidate| {
            let u = candidate
                .trim()
                .split(|c: char| matches!(c, '\t' | '\n' | '\x0c' | '\r' | ' '))
                .next()
                .unwrap_or("");
            safe_url(u, "src") == u
        });
        return if all_ok {
            url.to_string()
        } else {
            "about:blank".to_string()
        };
    }

    // Strip leading ASCII control chars/spaces and embedded CR/LF/TAB before scheme check
    let trimmed = url.trim_start_matches(|c: char| (c as u32) <= 0x20);
    let bare: String = trimmed
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();

    if let Some(colon) = bare.find(':') {
        let scheme = &bare[..colon];
        let valid_scheme = !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'));
        if valid_scheme {
            let lower_scheme = scheme.to_ascii_lowercase();
            if SAFE_SCHEMES.contains(&lower_scheme.as_str()) {
                return url.to_string();
            }
            if lower_scheme == "data"
                && IMAGE_ATTRS.contains(&lower_attr.as_str())
                && bare.to_ascii_lowercase().starts_with("data:image/")
            {
                return url.to_string();
            }
            return "about:blank".to_string();
        }
    }
    url.to_string()
}

/// What an input shows for a value: `true` is 1, as in the browser, and `false` and nothing are empty.
fn text_of_value(v: &AttrValue) -> std::borrow::Cow<'_, str> {
    match v {
        AttrValue::Str(s) => s.into(),
        AttrValue::Bool(true) => "1".into(),
        AttrValue::Bool(false) | AttrValue::Null => "".into(),
    }
}

/// The options of a select, with the first one for `value` selected.
fn choose(node: &Node, value: &str, found: &mut bool) -> Node {
    match node {
        Node::Fragment(all) => Node::Fragment(all.iter().map(|n| choose(n, value, found)).collect()),
        Node::Element { tag, attrs, children } if tag == "option" => {
            let is = match attrs.iter().rev().find(|a| a.name == "value").map(|a| &a.value) {
                // (without the attribute, an option's value is its text)
                None | Some(AttrValue::Null | AttrValue::Bool(false)) => text_of(children).split_whitespace().eq(value.split_whitespace()),
                Some(v) => text_of_value(v) == value,
            };
            let mut attrs: Vec<Attr> = attrs.iter().filter(|a| a.name != "selected").cloned().collect();
            if is && !*found {
                *found = true;
                attrs.push(Attr::boolean("selected", true));
            }
            Node::Element { tag: tag.clone(), attrs, children: children.clone() }
        }
        Node::Element { tag, attrs, children } => Node::Element { tag: tag.clone(), attrs: attrs.clone(), children: children.iter().map(|n| choose(n, value, found)).collect() },
        other => other.clone(),
    }
}

fn text_of(nodes: &[Node]) -> String {
    nodes.iter().map(|n| match n {
        Node::Text(s) => s.clone(),
        Node::Fragment(c) | Node::Element { children: c, .. } => text_of(c),
        _ => String::new(),
    }).collect()
}

fn sanitize_tag_name(tag: &str) -> String {
    tag.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect()
}

fn is_valid_attr_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':' | b'.'))
}

fn render_attribute_into(out: &mut String, name: &str, value: &AttrValue) {
    if !is_valid_attr_name(name) {
        return;
    }
    let lower = name.to_ascii_lowercase();
    // H-25: Never render inline `on*` event handlers or `srcdoc` from data
    if lower.starts_with("on") || lower == "srcdoc" {
        return;
    }

    match value {
        AttrValue::Null => {}
        AttrValue::Bool(b) => {
            if STRING_BOOLEANS.contains(&lower.as_str()) || lower.starts_with("aria-") {
                out.push(' ');
                out.push_str(name);
                out.push_str(if *b { "=\"true\"" } else { "=\"false\"" });
            } else if *b {
                out.push(' ');
                out.push_str(name);
            }
        }
        AttrValue::Str(s) => {
            if BOOL_ATTRS.contains(&lower.as_str()) {
                if !s.is_empty() && s != "false" && s != "0" {
                    out.push(' ');
                    out.push_str(name);
                }
                return;
            }
            let effective = if URL_ATTRS.contains(&lower.as_str()) {
                safe_url(s, &lower)
            } else {
                s.clone()
            };
            out.push(' ');
            out.push_str(name);
            out.push_str("=\"");
            escape_attr_into(out, &effective);
            out.push('"');
        }
    }
}

/// Page metadata collector (matching `Lyn\Page` in Lyn PHP).
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub title: Option<String>,
    pub description: Option<String>,
    pub meta: Vec<(String, String)>,
    pub head_html: Vec<String>,
    pub status: u16,
    pub path: String,
    pub redirect: Option<(String, u16)>,
}

impl Page {
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            status: 200,
            path: path.into(),
            ..Default::default()
        }
    }

    pub fn title(&mut self, title: impl Into<String>) -> &mut Self {
        self.title = Some(title.into());
        self
    }

    pub fn meta(&mut self, name: impl Into<String>, content: impl Into<String>) -> &mut Self {
        let n = name.into();
        let c = content.into();
        if n == "description" {
            self.description = Some(c.clone());
        }
        self.meta.push((n, c));
        self
    }

    pub fn head(&mut self, html: impl Into<String>) -> &mut Self {
        self.head_html.push(html.into());
        self
    }

    pub fn status(&mut self, status: u16) -> &mut Self {
        self.status = status;
        self
    }

    /// Safe local-only redirect (H-08 & H-09): refuses control chars and cross-origin URLs.
    pub fn redirect(&mut self, url: &str, status: u16) -> Result<&mut Self, String> {
        if !crate::http::security::is_safe_header_value(url) {
            return Err("Redirect URL contains forbidden control characters".to_string());
        }
        if !crate::http::security::is_local_redirect(url) {
            return Err(format!(
                "Cross-origin redirect '{}' refused by Page::redirect(); use redirect_external() explicitly",
                url
            ));
        }
        self.redirect = Some((url.to_string(), status));
        Ok(self)
    }

    /// Explicit external redirect (still refuses a space in front and control characters per H-08 and dangerous schemes per H-25).
    pub fn redirect_external(&mut self, url: &str, status: u16) -> Result<&mut Self, String> {
        if !crate::http::security::is_clean_address(url) {
            return Err("Redirect URL starts with a space or contains forbidden control characters".to_string());
        }
        if safe_url(url, "href") != url {
            return Err("Refused unsafe redirect URL scheme".to_string());
        }
        self.redirect = Some((url.to_string(), status));
        Ok(self)
    }

    pub fn render_head_tags(&self) -> String {
        let mut out = String::new();
        if let Some(t) = &self.title {
            out.push_str("<title>");
            escape_html_into(&mut out, t);
            out.push_str("</title>\n");
        }
        for (name, content) in &self.meta {
            out.push_str("<meta name=\"");
            escape_attr_into(&mut out, name);
            out.push_str("\" content=\"");
            escape_attr_into(&mut out, content);
            out.push_str("\">\n");
        }
        for raw in &self.head_html {
            out.push_str(raw);
            out.push('\n');
        }
        out
    }
}

/// Shared Context access policies matching `Lyn\Context::define()` in Lyn PHP.
#[derive(Clone)]
pub enum ContextPolicy {
    /// Never serialized to browser state; readable only on server.
    ServerOnly,
    /// Readable and writable by islands on the page.
    Allow,
    /// Guarded by a predicate checking whether the current user/request may read/write.
    Guard(Arc<dyn Fn(&str, &Json) -> bool + Send + Sync>),
    /// Strict: allow-listed scalar/shape validation before update.
    Strict(Arc<dyn Fn(&Json) -> bool + Send + Sync>),
}

impl std::fmt::Debug for ContextPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContextPolicy::ServerOnly => write!(f, "ServerOnly"),
            ContextPolicy::Allow => write!(f, "Allow"),
            ContextPolicy::Guard(_) => write!(f, "Guard(..)"),
            ContextPolicy::Strict(_) => write!(f, "Strict(..)"),
        }
    }
}

#[derive(Clone)]
struct ContextEntry {
    value: Json,
    policy: ContextPolicy,
}

#[derive(Clone, Default)]
pub struct ContextStore {
    entries: Arc<RwLock<BTreeMap<String, ContextEntry>>>,
}

impl ContextStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn define(&self, name: impl Into<String>, initial: Json, policy: ContextPolicy) {
        let mut map = self.entries.write().held();
        map.insert(
            name.into(),
            ContextEntry {
                value: initial,
                policy,
            },
        );
    }

    pub fn get(&self, name: &str) -> Option<Json> {
        self.entries.read().held().get(name).map(|e| e.value.clone())
    }

    pub fn set(&self, name: &str, value: Json, actor: &str) -> Result<(), String> {
        let mut map = self.entries.write().held();
        let Some(entry) = map.get_mut(name) else {
            return Err(format!("Undefined context '{}'", name));
        };
        match &entry.policy {
            ContextPolicy::ServerOnly => {
                return Err(format!("Context '{}' is server-only", name));
            }
            ContextPolicy::Allow => {}
            ContextPolicy::Guard(guard) => {
                if !guard(actor, &value) {
                    return Err(format!("Context '{}' write denied by guard", name));
                }
            }
            ContextPolicy::Strict(validator) => {
                if !validator(&value) {
                    return Err(format!("Context '{}' value failed strict validation", name));
                }
            }
        }
        entry.value = value;
        Ok(())
    }

    /// Exports only browser-visible context values (omitting `ServerOnly` entries).
    pub fn browser_snapshot(&self) -> Json {
        let map = self.entries.read().held();
        let mut obj = Json::object();
        for (k, entry) in map.iter() {
            if !matches!(entry.policy, ContextPolicy::ServerOnly) {
                obj.insert(k.clone(), entry.value.clone());
            }
        }
        obj
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_and_attribute_hardening() {
        assert_eq!(safe_url("javascript:alert(1)", "href"), "about:blank");
        assert_eq!(safe_url("  JaVa\tScRiPt:alert(1)", "href"), "about:blank");
        assert_eq!(safe_url("vbscript:msgbox(1)", "href"), "about:blank");
        assert_eq!(safe_url("data:text/html,<script>alert(1)</script>", "src"), "about:blank");
        assert_eq!(safe_url("data:image/png;base64,AAA", "src"), "data:image/png;base64,AAA");
        assert_eq!(safe_url("data:image/png;base64,AAA", "href"), "about:blank");
        assert_eq!(safe_url("https://a.test/1.png 1x, javascript:x 2x", "srcset"), "about:blank");
        assert_eq!(safe_url("https://a.test/1.png 1x, data:image/png;base64,AA 2x", "srcset"), "https://a.test/1.png 1x, data:image/png;base64,AA 2x");

        let el = Node::el(
            "iframe",
            vec![
                Attr::str("srcdoc", "<script>alert(1)</script>"),
                Attr::str("onclick", "alert(1)"),
                Attr::str("permission", "admin.view"),
                Attr::str("src", "/safe"),
            ],
            vec![],
        );
        let html = el.render();
        assert!(!html.contains("srcdoc"));
        assert!(!html.contains("onclick"));
        assert!(!html.contains("permission="));
        assert!(html.contains("src=\"/safe\""));
    }

    #[test]
    fn values_of_a_textarea_and_a_select() {
        let area = |value: AttrValue| Node::el("textarea", vec![Attr { name: "value".into(), value }], vec![Node::Text("old".into())]).render();
        for (value, shows) in [
            (AttrValue::Str("a < b & </textarea>".into()), "a &lt; b &amp; &lt;/textarea&gt;"),
            (AttrValue::Str("\nfirst".into()), "\n\nfirst"),
            (AttrValue::Str("\r\nfirst".into()), "\n\r\nfirst"),
            (AttrValue::Str(String::new()), ""),
            (AttrValue::Bool(true), "1"),
            (AttrValue::Bool(false), ""),
            (AttrValue::Null, ""),
        ] {
            assert_eq!(area(value), format!("<textarea>{shows}</textarea>"));
        }
        assert_eq!(Node::el("textarea", vec![], vec![Node::Text("old".into())]).render(), "<textarea>old</textarea>");

        let option = |attrs: Vec<Attr>, text: &str| Node::el("option", attrs, vec![Node::Text(text.into())]);
        let select = |value: AttrValue| {
            let options = vec![
                option(vec![Attr::str("value", "")], "None"),
                option(vec![Attr::str("value", "1"), Attr::boolean("selected", true)], "One"),
                Node::el("optgroup", vec![], vec![Node::Fragment(vec![option(vec![], " Two  words "), option(vec![Attr::str("value", "1")], "One again")])]),
            ];
            Node::el("select", vec![Attr { name: "value".into(), value }], options).render()
        };
        let chosen = |html: String| html.split("<option").skip(1).enumerate().filter(|(_, o)| o.split('>').next().is_some_and(|t| t.contains("selected"))).map(|(i, _)| i).collect::<Vec<_>>();
        assert_eq!(chosen(select(AttrValue::Str("1".into()))), [1], "only the first one of a value");
        assert_eq!(chosen(select(AttrValue::Bool(true))), [1]);
        assert_eq!(chosen(select(AttrValue::Str("Two words".into()))), [2]);
        assert_eq!(chosen(select(AttrValue::Bool(false))), [0]);
        assert_eq!(chosen(select(AttrValue::Null)), [0]);
        assert_eq!(chosen(select(AttrValue::Str("other".into()))), [0usize; 0]);
        assert!(!select(AttrValue::Str("1".into())).contains("<select value"));
    }

    #[test]
    fn context_policies_enforce_server_only_and_guards() {
        let ctx = ContextStore::new();
        ctx.define("db_secret", Json::from("hidden"), ContextPolicy::ServerOnly);
        ctx.define("theme", Json::from("light"), ContextPolicy::Allow);
        assert!(ctx.set("db_secret", Json::from("x"), "guest").is_err());
        assert!(ctx.set("theme", Json::from("dark"), "guest").is_ok());
        let snap = ctx.browser_snapshot();
        assert!(snap.get("db_secret").is_none());
        assert_eq!(snap.get("theme").and_then(Json::as_str), Some("dark"));
    }

    #[test]
    fn a_page_of_every_kind_of_node() {
        let attrs = vec![
            Attr::boolean("draggable", false), Attr::boolean("aria-hidden", true), Attr::boolean("hidden", true), Attr::boolean("title", false), Attr::null("lang"),
            Attr::str("disabled", "false"), Attr::str("checked", "yes"), Attr::str("bad name", "x"), Attr::str("className", "a"), Attr::str("htmlFor", "b"), Attr::str("key", "1"),
        ];
        let html = Node::fragment(vec![
            Node::empty(),
            Node::text("<b> & \"é\""),
            Node::raw("<hr>"),
            Node::el("p", attrs, vec![]),
            Node::el("div", vec![Attr::str("html", "<i>own</i>")], vec![Node::text("not shown")]),
            Node::el("<>", vec![], vec![Node::text("not shown")]),
            Node::el("br", vec![], vec![Node::text("not shown")]),
        ]);
        assert_eq!(html.render(), r#"&lt;b&gt; &amp; &quot;é&quot;<hr><p draggable="false" aria-hidden="true" hidden checked class="a" for="b"></p><div data-pe-html=""><i>own</i></div><br>"#);
        // Nothing in a comment ends it
        for text in ["a --> <b>", "> <b>", "-> <b>", "--!> <b>"] {
            let html = Node::comment(text).render();
            assert_eq!((html.matches('>').count(), html.ends_with("-->")), (1, true), "{html}");
        }
        assert_eq!(css_escape("a;b{c}\\;d\\"), "a\\;b\\{c\\}\\;d\\");
    }

    #[test]
    fn the_head_and_where_a_page_leads() {
        let mut p = Page::new("/x");
        p.title("A & B").meta("description", "\"x\"").meta("robots", "none").head("<link rel=\"icon\" href=\"/i.png\">").status(404);
        assert_eq!((p.status, p.description.as_deref()), (404, Some("\"x\"")));
        assert_eq!(p.render_head_tags(), "<title>A &amp; B</title>\n<meta name=\"description\" content=\"&quot;x&quot;\">\n<meta name=\"robots\" content=\"none\">\n<link rel=\"icon\" href=\"/i.png\">\n");
        for bad in ["//other.example", "/\\other.example", "https://other.example", " //other.example", "/\t/other.example", "/\0/other.example", "\x01//other.example", "http:/other.example", "/a\r\nX: 1"] {
            assert!(p.redirect(bad, 302).is_err(), "{bad:?}");
        }
        for bad in [" https://a.example", "\x01https://a.example", "https://a.example/\n", "javascript:alert(1)", "data:text/html,x"] {
            assert!(p.redirect_external(bad, 302).is_err(), "{bad:?}");
        }
        assert!(p.redirect.is_none());
        assert_eq!(p.redirect("/next?x=1#y", 303).unwrap().redirect, Some(("/next?x=1#y".into(), 303)));
        assert_eq!(p.redirect_external("https://a.example/", 302).unwrap().redirect, Some(("https://a.example/".into(), 302)));
    }

    #[test]
    fn who_may_change_a_context() {
        let ctx = ContextStore::new();
        ctx.define("cart", Json::Int(1), ContextPolicy::Guard(Arc::new(|who, v| who == "ann" && v.as_i64().is_some())));
        ctx.define("size", Json::from("S"), ContextPolicy::Strict(Arc::new(|v| matches!(v.as_str(), Some("S" | "M")))));
        assert_eq!(ctx.set("cart", Json::Int(2), "bob").unwrap_err(), "Context 'cart' write denied by guard");
        assert_eq!(ctx.set("size", Json::from("XXL"), "ann").unwrap_err(), "Context 'size' value failed strict validation");
        assert_eq!(ctx.set("gone", Json::Null, "ann").unwrap_err(), "Undefined context 'gone'");
        assert_eq!((ctx.get("cart"), ctx.get("size"), ctx.get("gone")), (Some(Json::Int(1)), Some(Json::from("S")), None));
        assert!(ctx.set("cart", Json::Int(2), "ann").is_ok() && ctx.set("size", Json::from("M"), "").is_ok());
        assert_eq!(ctx.browser_snapshot().to_json_string(), r#"{"cart":2,"size":"M"}"#);
        let named = [ContextPolicy::ServerOnly, ContextPolicy::Allow, ContextPolicy::Guard(Arc::new(|_, _| true)), ContextPolicy::Strict(Arc::new(|_| true))].map(|p| format!("{p:?}"));
        assert_eq!(named, ["ServerOnly", "Allow", "Guard(..)", "Strict(..)"]);
    }
}
