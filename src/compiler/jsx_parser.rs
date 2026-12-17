//! Recursive-descent JSX AST parser for `.lynrs` (JSX-in-Rust) templates.
//! Carefully distinguishes JSX opening tags from Rust generics (`Vec<String>`, `Result<T, E>`)
//! and comparison expressions (`a < b`).

use crate::core::VOID_ELEMENTS;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceLoc {
    pub offset: usize,
    pub line: usize,
    pub col: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

impl DiagnosticSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiagnosticSeverity::Error => "error",
            DiagnosticSeverity::Warning => "warning",
            DiagnosticSeverity::Info => "info",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub file: String,
    pub line: usize,
    pub col: usize,
    pub severity: DiagnosticSeverity,
    pub code: String,
    pub message: String,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsxAttrValue {
    StringLit(String),
    Expr(String),
    BoolTrue,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsxAttr {
    pub name: String,
    pub value: JsxAttrValue,
    pub loc: SourceLoc,
}

impl JsxAttr {
    /// CamelCase event handler prop like `onClick`, `onInput`, `onMount`, `onDragStart`.
    pub fn is_event_handler(&self) -> bool {
        let bytes = self.name.as_bytes();
        bytes.len() >= 3 && bytes[0] == b'o' && bytes[1] == b'n' && bytes[2].is_ascii_uppercase()
    }

    /// Lowercase inline DOM event attribute like `onclick={...}` (compile error LYNRS006 / H-25).
    pub fn is_forbidden_lowercase_event(&self) -> bool {
        let bytes = self.name.as_bytes();
        bytes.len() >= 3 && bytes[0..2].eq_ignore_ascii_case(b"on") && !self.is_event_handler()
    }

    pub fn dom_event_name(&self) -> String {
        if self.is_event_handler() {
            self.name[2..].to_ascii_lowercase()
        } else {
            self.name.to_ascii_lowercase()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsxChild {
    Text(String),
    Expr(String),
    Element(JsxElement),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsxElement {
    pub tag: String,
    pub is_fragment: bool,
    pub is_component: bool,
    pub self_closing: bool,
    pub attrs: Vec<JsxAttr>,
    pub children: Vec<JsxChild>,
    pub start_loc: SourceLoc,
    pub end_offset: usize,
}

impl JsxElement {
    pub fn get_attr(&self, name: &str) -> Option<&JsxAttr> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub message: String,
    pub loc: SourceLoc,
}

pub fn loc_at(source: &str, offset: usize) -> SourceLoc {
    let limit = offset.min(source.len());
    let mut line = 1usize;
    let mut col = 1usize;
    for b in &source.as_bytes()[..limit] {
        if *b == b'\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    SourceLoc {
        offset: limit,
        line,
        col,
    }
}

/// Heuristic that distinguishes JSX `<tag ...>` / `<>` from Rust generics (`Vec<String>`, `::<i64>`)
/// and comparison operators (`x < y`).
pub fn looks_like_jsx_start(source: &str, lt_pos: usize) -> bool {
    let bytes = source.as_bytes();
    if lt_pos >= bytes.len() || bytes[lt_pos] != b'<' {
        return false;
    }

    // Check what precedes `<` (skipping whitespace)
    let mut prev = lt_pos;
    while prev > 0 && bytes[prev - 1].is_ascii_whitespace() {
        prev -= 1;
    }
    if prev > 0 {
        let ch = bytes[prev - 1];
        if ch.is_ascii_alphanumeric() || ch == b'_' {
            // Only allowed if the preceding identifier is a keyword like `return` or `else`
            let mut wstart = prev - 1;
            while wstart > 0 && (bytes[wstart - 1].is_ascii_alphanumeric() || bytes[wstart - 1] == b'_') {
                wstart -= 1;
            }
            let word = &source[wstart..prev];
            if !matches!(word, "return" | "else" | "in" | "match") {
                return false;
            }
        } else if ch == b')' || ch == b']' || ch == b'"' || ch == b'\'' {
            return false;
        } else if ch == b':' && prev >= 2 && bytes[prev - 2] == b':' {
            // Turbofish `::<T>`
            return false;
        } else if !matches!(ch, b'(' | b'{' | b'=' | b',' | b';' | b'?' | b':' | b'>' | b'|' | b'[') {
            return false;
        }
    }

    // Check what follows `<`
    if lt_pos + 1 >= bytes.len() {
        return false;
    }
    // Fragment `<>`
    if bytes[lt_pos + 1] == b'>' {
        return true;
    }
    if !bytes[lt_pos + 1].is_ascii_alphabetic() {
        return false;
    }
    // Scan tag name
    let mut p = lt_pos + 1;
    while p < bytes.len() && is_tag_name_byte(bytes[p]) {
        p += 1;
    }
    if p >= bytes.len() {
        return false;
    }
    // Must be followed by whitespace, `>`, or `/>`
    if bytes[p] == b'>' || (bytes[p] == b'/' && p + 1 < bytes.len() && bytes[p + 1] == b'>') {
        return true;
    }
    if bytes[p].is_ascii_whitespace() {
        // Peek past whitespace: should see `>`, `/>`, or an attribute name (letter/underscore)
        let mut q = p;
        while q < bytes.len() && bytes[q].is_ascii_whitespace() {
            q += 1;
        }
        if q < bytes.len() {
            return bytes[q] == b'>'
                || (bytes[q] == b'/' && q + 1 < bytes.len() && bytes[q + 1] == b'>')
                || bytes[q].is_ascii_alphabetic()
                || bytes[q] == b'_';
        }
    }
    false
}

fn is_tag_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':')
}

fn is_attr_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':')
}

pub struct JsxParser<'a> {
    source: &'a str,
    bytes: &'a [u8],
    pub pos: usize,
}

impl<'a> JsxParser<'a> {
    pub fn new(source: &'a str, start_pos: usize) -> Self {
        Self {
            source,
            bytes: source.as_bytes(),
            pos: start_pos,
        }
    }

    fn err(&self, msg: impl Into<String>) -> ParseError {
        ParseError {
            message: msg.into(),
            loc: loc_at(self.source, self.pos),
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    pub fn parse_element(&mut self) -> Result<JsxElement, ParseError> {
        self.skip_ws();
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'<' {
            return Err(self.err("Expected '<' to start JSX element"));
        }
        let start_loc = loc_at(self.source, self.pos);
        self.pos += 1; // consume '<'

        // Fragment `<>...</>`
        if self.pos < self.bytes.len() && self.bytes[self.pos] == b'>' {
            self.pos += 1;
            let mut elem = JsxElement {
                tag: String::new(),
                is_fragment: true,
                is_component: false,
                self_closing: false,
                attrs: Vec::new(),
                children: Vec::new(),
                start_loc,
                end_offset: 0,
            };
            self.parse_children(&mut elem)?;
            elem.end_offset = self.pos;
            return Ok(elem);
        }

        let tag_start = self.pos;
        while self.pos < self.bytes.len() && is_tag_name_byte(self.bytes[self.pos]) {
            self.pos += 1;
        }
        if self.pos == tag_start {
            return Err(self.err("Expected valid JSX tag name after '<'"));
        }
        let tag = self.source[tag_start..self.pos].to_string();
        let short_tag = tag
            .rsplit(|c| c == '.' || c == ':')
            .next()
            .unwrap_or(tag.as_str());
        let is_component = short_tag
            .as_bytes()
            .first()
            .map(|b| b.is_ascii_uppercase())
            .unwrap_or(false);

        let mut attrs = Vec::new();
        let mut self_closing = false;

        loop {
            self.skip_ws();
            if self.pos >= self.bytes.len() {
                return Err(self.err("Unexpected end of file inside opening JSX tag"));
            }
            if self.bytes[self.pos] == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'>' {
                self.pos += 2;
                self_closing = true;
                break;
            }
            if self.bytes[self.pos] == b'>' {
                self.pos += 1;
                break;
            }

            let attr_loc = loc_at(self.source, self.pos);
            let aname_start = self.pos;
            while self.pos < self.bytes.len() && is_attr_name_byte(self.bytes[self.pos]) {
                self.pos += 1;
            }
            if self.pos == aname_start {
                return Err(self.err("Invalid attribute name in JSX opening tag"));
            }
            let attr_name = self.source[aname_start..self.pos].to_string();
            self.skip_ws();

            if self.pos < self.bytes.len() && self.bytes[self.pos] == b'=' {
                self.pos += 1;
                self.skip_ws();
                if self.pos >= self.bytes.len() {
                    return Err(self.err("Expected attribute value after '='"));
                }
                match self.bytes[self.pos] {
                    b'"' | b'\'' => {
                        let q = self.bytes[self.pos];
                        self.pos += 1;
                        let vstart = self.pos;
                        while self.pos < self.bytes.len() && self.bytes[self.pos] != q {
                            if self.bytes[self.pos] == b'\\' && self.pos + 1 < self.bytes.len() {
                                self.pos += 2;
                                continue;
                            }
                            self.pos += 1;
                        }
                        if self.pos >= self.bytes.len() {
                            return Err(self.err("Unterminated string literal in JSX attribute"));
                        }
                        let val = unescape_attr_lit(&self.source[vstart..self.pos]);
                        self.pos += 1;
                        attrs.push(JsxAttr {
                            name: attr_name,
                            value: JsxAttrValue::StringLit(val),
                            loc: attr_loc,
                        });
                    }
                    b'{' => {
                        let expr = self.read_balanced_braces()?;
                        attrs.push(JsxAttr {
                            name: attr_name,
                            value: JsxAttrValue::Expr(expr),
                            loc: attr_loc,
                        });
                    }
                    _ => {
                        return Err(self.err("JSX attribute value must be a quoted string or {expression}"));
                    }
                }
            } else {
                attrs.push(JsxAttr {
                    name: attr_name,
                    value: JsxAttrValue::BoolTrue,
                    loc: attr_loc,
                });
            }
        }

        if self_closing || (!is_component && VOID_ELEMENTS.contains(&tag.to_ascii_lowercase().as_str())) {
            return Ok(JsxElement {
                tag,
                is_fragment: false,
                is_component,
                self_closing: true,
                attrs,
                children: Vec::new(),
                start_loc,
                end_offset: self.pos,
            });
        }

        let mut elem = JsxElement {
            tag,
            is_fragment: false,
            is_component,
            self_closing: false,
            attrs,
            children: Vec::new(),
            start_loc,
            end_offset: 0,
        };
        self.parse_children(&mut elem)?;
        elem.end_offset = self.pos;
        Ok(elem)
    }

    fn parse_children(&mut self, parent: &mut JsxElement) -> Result<(), ParseError> {
        loop {
            if self.pos >= self.bytes.len() {
                return Err(self.err(format!(
                    "Unclosed JSX tag <{}>",
                    if parent.is_fragment { "" } else { &parent.tag }
                )));
            }

            // Closing tag `</tag>` or `</>`
            if self.bytes[self.pos] == b'<'
                && self.pos + 1 < self.bytes.len()
                && self.bytes[self.pos + 1] == b'/'
            {
                self.pos += 2;
                let cname_start = self.pos;
                while self.pos < self.bytes.len() && is_tag_name_byte(self.bytes[self.pos]) {
                    self.pos += 1;
                }
                let close_tag = &self.source[cname_start..self.pos];
                self.skip_ws();
                if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'>' {
                    return Err(self.err("Expected '>' after closing JSX tag name"));
                }
                self.pos += 1;
                if parent.is_fragment {
                    if !close_tag.is_empty() {
                        return Err(self.err(format!("Expected </> to close fragment, found </{}>", close_tag)));
                    }
                } else if close_tag != parent.tag {
                    return Err(self.err(format!(
                        "Mismatched closing tag: expected </{}>, found </{}>",
                        parent.tag, close_tag
                    )));
                }
                return Ok(());
            }

            // HTML comment `<!-- ... -->`
            if self.bytes[self.pos..].starts_with(b"<!--") {
                if let Some(end) = self.source[self.pos + 4..].find("-->") {
                    self.pos = self.pos + 4 + end + 3;
                    continue;
                } else {
                    return Err(self.err("Unterminated HTML comment in JSX"));
                }
            }

            // Nested JSX element
            if self.bytes[self.pos] == b'<' {
                let child_el = self.parse_element()?;
                parent.children.push(JsxChild::Element(child_el));
                continue;
            }

            // Dynamic expression `{...}`
            if self.bytes[self.pos] == b'{' {
                let expr = self.read_balanced_braces()?;
                let trimmed = expr.trim();
                // Ignore JSX comments `{/* ... */}`
                if !(trimmed.starts_with("/*") && trimmed.ends_with("*/")) && !trimmed.is_empty() {
                    parent.children.push(JsxChild::Expr(trimmed.to_string()));
                }
                continue;
            }

            // Plain text up to next `<` or `{`
            let tstart = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'<' && self.bytes[self.pos] != b'{' {
                self.pos += 1;
            }
            let raw_text = &self.source[tstart..self.pos];
            let cleaned = normalize_jsx_text(raw_text);
            if !cleaned.is_empty() {
                parent.children.push(JsxChild::Text(cleaned));
            }
        }
    }

    fn read_balanced_braces(&mut self) -> Result<String, ParseError> {
        if self.pos >= self.bytes.len() || self.bytes[self.pos] != b'{' {
            return Err(self.err("Expected '{'"));
        }
        self.pos += 1;
        let start = self.pos;
        let mut depth = 1usize;
        while self.pos < self.bytes.len() && depth > 0 {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'"' {
                    if self.bytes[self.pos] == b'\\' && self.pos + 1 < self.bytes.len() {
                        self.pos += 2;
                        continue;
                    }
                    self.pos += 1;
                }
                if self.pos < self.bytes.len() {
                    self.pos += 1;
                }
                continue;
            }
            if b == b'\'' {
                // Distinguish Rust lifetimes (`'a`) from char/single-quoted JS strings (`'foo'`)
                if self.pos + 2 < self.bytes.len() && self.bytes[self.pos + 1] == b'\\' {
                    self.pos += 4.min(self.bytes.len() - self.pos);
                    continue;
                }
                // Check if closing single quote exists on this line before whitespace/punctuation
                let mut q = self.pos + 1;
                while q < self.bytes.len() && self.bytes[q] != b'\'' && self.bytes[q] != b'\n' {
                    if self.bytes[q] == b'\\' && q + 1 < self.bytes.len() {
                        q += 2;
                        continue;
                    }
                    q += 1;
                }
                if q < self.bytes.len() && self.bytes[q] == b'\'' {
                    self.pos = q + 1;
                    continue;
                }
                self.pos += 1;
                continue;
            }
            if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'/' {
                while self.pos < self.bytes.len() && self.bytes[self.pos] != b'\n' {
                    self.pos += 1;
                }
                continue;
            }
            if b == b'/' && self.pos + 1 < self.bytes.len() && self.bytes[self.pos + 1] == b'*' {
                self.pos += 2;
                while self.pos + 1 < self.bytes.len()
                    && !(self.bytes[self.pos] == b'*' && self.bytes[self.pos + 1] == b'/')
                {
                    self.pos += 1;
                }
                self.pos = (self.pos + 2).min(self.bytes.len());
                continue;
            }
            if b == b'{' {
                depth += 1;
            } else if b == b'}' {
                depth -= 1;
                if depth == 0 {
                    let expr = self.source[start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(expr);
                }
            }
            self.pos += 1;
        }
        Err(self.err("Unterminated '{...}' JSX expression"))
    }
}

fn unescape_attr_lit(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
}

fn normalize_jsx_text(raw: &str) -> String {
    if !raw.contains('\n') && !raw.contains('\r') {
        return unescape_attr_lit(raw);
    }
    let lines: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if lines.is_empty() {
        String::new()
    } else {
        unescape_attr_lit(&lines.join(" "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_rust_generics_from_jsx() {
        let code = "fn foo(items: Vec<String>) -> Result<Node, String> { let ok = a < b; return (<div class=\"x\"><span>{items.len()}</span></div>); }";
        let lt_positions: Vec<usize> = code.match_indices('<').map(|(i, _)| i).collect();
        let jsx_starts: Vec<usize> = lt_positions
            .into_iter()
            .filter(|&i| looks_like_jsx_start(code, i))
            .collect();
        assert_eq!(jsx_starts.len(), 2); // <div> and <span>
        assert!(code[jsx_starts[0]..].starts_with("<div"));
    }

    #[test]
    fn parses_fragment_attrs_events_and_void_tags() {
        let src = r#"<section class="hero" permission="shop.view"><input value={q} onInput={|e| q = e.target.value} /><p>Hello {name}</p></section>"#;
        let mut p = JsxParser::new(src, 0);
        let el = p.parse_element().unwrap();
        assert_eq!(el.tag, "section");
        assert_eq!(el.attrs.len(), 2);
        assert_eq!(el.children.len(), 2);
    }
}
