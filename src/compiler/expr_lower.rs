//! Lowers Rust expressions, inline JSX blocks, nested closures, and event handlers inside `.lynrs`
//! templates to fine-grained browser JS compatible with `runtime/lyn.js` and `runtime/blocks.js`.
//!
//! - Supports Rust closures (`|| ...`, `|e| ...`, `|item, idx| ...`) and JS arrow functions (`(e) => ...`).
//! - Binds state vars to `s.<var>`, props to `p.<prop>`, derived locals to `d.<var>`.
//! - Lowers inline JSX (`cond ? <A/> : <B/>`, `map(items, |t| <Card .../>)`) to `__pe.h(...)` / `__pe.frag(...)`.
//! - Turns server RPC calls into `(await __lyn.callServer("fn_name", [...]))`.
//! - Lowers `call()` runners to `s.__call(idx, ...)` and local handlers to `__h.<name>(s, p, ...)`.
//! - Translates Rust stdlib helpers/methods into tree-shaken `__pe.rust.*` calls.
//! - Compiles `Page::redirect(url)` with `sameOrigin: true` (H-09) and enforces `permission=` via `is_allowed()`.

use std::collections::{BTreeMap, BTreeSet};

use crate::compiler::jsx_parser::{looks_like_jsx_start, JsxAttrValue, JsxChild, JsxElement, JsxParser};

pub struct LowerCtx<'a> {
    pub state_vars: &'a BTreeSet<String>,
    pub prop_vars: &'a BTreeSet<String>,
    pub derived_vars: &'a BTreeSet<String>,
    pub server_fns: &'a BTreeSet<String>,
    pub local_handlers: &'a BTreeMap<String, bool>, // name -> is_async
    pub call_runners: &'a BTreeMap<String, usize>,  // runner_var -> call spec index
    pub used_helpers: &'a mut BTreeSet<String>,
    pub called_rpcs: &'a mut BTreeSet<String>,
    pub uses_page_path: &'a mut bool,
    pub uses_derived: &'a mut bool,
    pub has_blocks: &'a mut bool,
}

/// Lowers an event handler expression (e.g. `|| qty += 1`, `|e| { ... }`, or bare `submit_fn`)
/// into a JS function `(async) (s, p, e) => { ... }` or `__h.submit_fn`.
pub fn lower_handler(expr: &str, ctx: &mut LowerCtx<'_>) -> String {
    let empty = BTreeSet::new();
    lower_handler_with_locals(expr, &empty, ctx)
}

/// Lowers an event handler expression while keeping outer closure `outer_locals` in scope.
pub fn lower_handler_with_locals(
    expr: &str,
    outer_locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> String {
    let trimmed = expr.trim();

    // Direct reference to a local handler variable (e.g., `onClick={close_drawer}`)
    if is_plain_ident(trimmed) {
        if ctx.local_handlers.contains_key(trimmed) {
            return format!("__h.{}", trimmed);
        }
        if let Some(&idx) = ctx.call_runners.get(trimmed) {
            return format!("(__s, __p, __e) => __s.__call({})", idx);
        }
    }

    let (params, body_raw) = strip_closure_header(trimmed);
    let inner = strip_outer_braces(body_raw.trim());

    let mut locals = outer_locals.clone();
    for p in &params {
        locals.insert(p.clone());
    }

    let prev_derived = *ctx.uses_derived;
    *ctx.uses_derived = false;
    let lowered_body = lower_stmt_block(inner, &mut locals, ctx);
    let body_uses_derived = *ctx.uses_derived;
    *ctx.uses_derived = prev_derived || body_uses_derived;

    let is_async = contains_top_level_await(&lowered_body);
    let ev_param = params.first().map(String::as_str).unwrap_or("__e");
    let preamble = if body_uses_derived {
        "const __d = __derived(__s, __p); "
    } else {
        ""
    };

    if is_async {
        format!("async (__s, __p, {}) => {{ {}{} }}", ev_param, preamble, lowered_body)
    } else {
        format!("(__s, __p, {}) => {{ {}{} }}", ev_param, preamble, lowered_body)
    }
}

/// Lowers a local helper closure declared inside a component (`let open_drawer = |id| { ... };`)
/// into `(async) (__s, __p, id) => { ... }`. Returns `(js_code, is_async)`.
pub fn lower_local_helper_fn(expr: &str, ctx: &mut LowerCtx<'_>) -> (String, bool) {
    let trimmed = expr.trim();
    let (params, body_raw) = strip_closure_header(trimmed);
    let inner = strip_outer_braces(body_raw.trim());

    let mut locals = BTreeSet::new();
    for p in &params {
        locals.insert(p.clone());
    }

    let prev_derived = *ctx.uses_derived;
    *ctx.uses_derived = false;
    let lowered_body = lower_stmt_block(inner, &mut locals, ctx);
    let body_uses_derived = *ctx.uses_derived;
    *ctx.uses_derived = prev_derived || body_uses_derived;

    let is_async = contains_top_level_await(&lowered_body);
    let preamble = if body_uses_derived {
        "const __d = __derived(__s, __p); "
    } else {
        ""
    };
    let sig_params = if params.is_empty() {
        "__s, __p".to_string()
    } else {
        format!("__s, __p, {}", params.join(", "))
    };
    let js = if is_async {
        format!("async ({}) => {{ {}{} }}", sig_params, preamble, lowered_body)
    } else {
        format!("({}) => {{ {}{} }}", sig_params, preamble, lowered_body)
    };
    (js, is_async)
}

/// Lowers a reactive value expression (for `texts`, `attrs`, `blocks`, `Page::*`, derived locals)
/// into a JS expression reading `s.<state>`, `p.<prop>`, and `d.<derived>`.
pub fn lower_value_expr(expr: &str, ctx: &mut LowerCtx<'_>) -> String {
    let empty = BTreeSet::new();
    lower_expr_body(expr.trim(), &empty, ctx)
}

/// Lowers a reactive value expression with a specific set of local variables already in scope
/// (used for derived `let` definitions referencing earlier derived locals directly).
pub fn lower_value_expr_with_locals(
    expr: &str,
    locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> String {
    lower_expr_body(expr.trim(), locals, ctx)
}

pub fn is_closure_expr(s: &str) -> bool {
    let t = s.trim();
    if find_top_level_arrow(t).is_some() {
        return true;
    }
    let after = t.strip_prefix("move").map(str::trim_start).unwrap_or(t);
    if after.starts_with("||") {
        return true;
    }
    if let Some(rest) = after.strip_prefix('|') {
        if let Some(end) = find_closure_param_end(rest) {
            let _ = end;
            return true;
        }
    }
    false
}

fn strip_closure_header(s: &str) -> (Vec<String>, &str) {
    // JS arrow: `() => ...`, `(a, b) => ...`, `e => ...`
    if let Some(arrow) = find_top_level_arrow(s) {
        let head = s[..arrow].trim();
        let body = s[arrow + 2..].trim();
        let inner = head
            .trim_start_matches('(')
            .trim_end_matches(')')
            .trim();
        return (parse_param_names(inner), body);
    }
    // Rust closure: `|| ...`, `|e| ...`, `|a, b| ...`, `move |e| ...`
    let after_move = s.strip_prefix("move").map(str::trim_start).unwrap_or(s);
    if after_move.starts_with("||") {
        return (Vec::new(), after_move[2..].trim());
    }
    if let Some(rest) = after_move.strip_prefix('|') {
        if let Some(end) = find_closure_param_end(rest) {
            let p = rest[..end].trim();
            return (parse_param_names(p), rest[end + 1..].trim());
        }
    }
    (Vec::new(), s)
}

fn parse_param_names(raw: &str) -> Vec<String> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    raw.split(',')
        .map(|part| {
            let clean = part.trim().trim_start_matches("mut ").trim();
            clean.split(':').next().unwrap_or("").trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .collect()
}

fn find_closure_param_end(rest: &str) -> Option<usize> {
    let bytes = rest.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'|' {
            return Some(idx);
        }
        if !(b.is_ascii_alphanumeric()
            || matches!(b, b'_' | b',' | b' ' | b'\t' | b':' | b'&' | b'<' | b'>'))
        {
            return None;
        }
    }
    None
}

fn find_top_level_arrow(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut i = 0;
    while i + 1 < bytes.len() {
        match bytes[i] {
            b'"' | b'\'' | b'{' | b';' => break,
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'=' if bytes[i + 1] == b'>' && paren == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn strip_outer_braces(s: &str) -> &str {
    if s.starts_with('{') && s.ends_with('}') && s.len() >= 2 {
        // Verify the opening brace actually matches the final closing brace
        if find_matching_brace(s, 0) == s.len() {
            return s[1..s.len() - 1].trim();
        }
    }
    s
}

/// Lowers a statement block (inside an event handler or local helper closure),
/// tracking `let [mut] x = ...;` locals and lowering Rust `if cond { ... }` statements to JS `if (cond) { ... }`.
fn lower_stmt_block(src: &str, locals: &mut BTreeSet<String>, ctx: &mut LowerCtx<'_>) -> String {
    let mut out = String::with_capacity(src.len() + 32);
    let bytes = src.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Preserve leading whitespace so keyword checks (`let`, `if`, `try`, `catch`) match at stmt start
        if bytes[i].is_ascii_whitespace() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                out.push(bytes[i] as char);
                i += 1;
            }
            continue;
        }

        // Preserve comments
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                let ch = src[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            continue;
        }

        // Handle `try { ... }` so inner statements lower via `lower_stmt_block`
        if is_word_at(bytes, i, b"try") && at_stmt_start(&out) {
            let mut p = i + 3;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && bytes[p] == b'{' {
                let bend = find_matching_brace(src, p);
                let mut try_locals = locals.clone();
                let tbody = lower_stmt_block(&src[p + 1..bend.saturating_sub(1)], &mut try_locals, ctx);
                out.push_str("try { ");
                out.push_str(&tbody);
                out.push_str(" }");
                i = bend;
                continue;
            }
        }

        // Handle `let [mut] ident [= ...]`
        if is_word_at(bytes, i, b"let") && at_stmt_start(&out) {
            let mut p = i + 3;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if is_word_at(bytes, p, b"mut") {
                p += 3;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
            }
            let nstart = p;
            while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
                p += 1;
            }
            if p > nstart {
                let vname = src[nstart..p].to_string();
                // Skip optional `: Type`
                let mut q = p;
                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                if q < bytes.len() && bytes[q] == b':' {
                    q += 1;
                    while q < bytes.len() && bytes[q] != b'=' && bytes[q] != b';' {
                        q += 1;
                    }
                }
                out.push_str("let ");
                out.push_str(&vname);
                locals.insert(vname);
                i = q;
                continue;
            }
        }

        // Handle `if <cond> { <then> } [else if ... | else { ... }]` inside statement block
        if is_word_at(bytes, i, b"if") && at_stmt_start(&out) {
            if let Some((lowered_if, next_i)) = try_lower_stmt_if(src, i, locals, ctx) {
                out.push_str(&lowered_if);
                i = next_i;
                continue;
            }
        }

        // Handle `catch (err) { ... }` or `catch err { ... }`
        if is_word_at(bytes, i, b"catch") {
            let mut p = i + 5;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && bytes[p] == b'(' {
                let close = find_matching_paren(src, p + 1);
                let cname = src[p + 1..close].trim().to_string();
                let mut q = (close + 1).min(bytes.len());
                while q < bytes.len() && bytes[q].is_ascii_whitespace() {
                    q += 1;
                }
                if q < bytes.len() && bytes[q] == b'{' {
                    let bend = find_matching_brace(src, q);
                    let mut catch_locals = locals.clone();
                    if !cname.is_empty() {
                        catch_locals.insert(cname.clone());
                    }
                    let cbody = lower_stmt_block(&src[q + 1..bend.saturating_sub(1)], &mut catch_locals, ctx);
                    out.push_str("catch (");
                    out.push_str(&cname);
                    out.push_str(") { ");
                    out.push_str(&cbody);
                    out.push_str(" }");
                    i = bend;
                    continue;
                }
            }
        }

        // Scan up to the end of the current simple statement or brace block
        let stmt_end = find_statement_end(src, i);
        let seg = &src[i..stmt_end];
        let lowered_seg = lower_expr_body(seg, locals, ctx);
        out.push_str(&lowered_seg);
        if stmt_end < bytes.len() {
            let delim = src[stmt_end..].chars().next().unwrap();
            out.push(delim);
            i = stmt_end + delim.len_utf8();
        } else {
            i = stmt_end;
        }
    }

    out
}

fn try_lower_stmt_if(
    src: &str,
    start: usize,
    locals: &mut BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut p = start + 2; // after `if`
    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    let brace = find_cond_brace(src, p)?;
    let raw_cond = src[p..brace].trim();
    let cond_clean = raw_cond
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .filter(|_inner| find_matching_paren(raw_cond, 1) + 1 == raw_cond.len())
        .unwrap_or(raw_cond);
    let lcond = lower_expr_body(cond_clean, locals, ctx);

    let then_end = find_matching_brace(src, brace);
    let mut then_locals = locals.clone();
    let lthen = lower_stmt_block(&src[brace + 1..then_end.saturating_sub(1)], &mut then_locals, ctx);

    let mut out = format!("if ({}) {{ {} }}", lcond, lthen);
    let mut next_i = then_end;

    // Optional `else if ...` or `else { ... }`
    let mut q = next_i;
    while q < bytes.len() && bytes[q].is_ascii_whitespace() {
        q += 1;
    }
    if is_word_at(bytes, q, b"else") {
        let mut r = q + 4;
        while r < bytes.len() && bytes[r].is_ascii_whitespace() {
            r += 1;
        }
        if is_word_at(bytes, r, b"if") {
            if let Some((elif_js, after_elif)) = try_lower_stmt_if(src, r, locals, ctx) {
                out.push_str(" else ");
                out.push_str(&elif_js);
                next_i = after_elif;
            }
        } else if r < bytes.len() && bytes[r] == b'{' {
            let else_end = find_matching_brace(src, r);
            let mut else_locals = locals.clone();
            let lelse = lower_stmt_block(&src[r + 1..else_end.saturating_sub(1)], &mut else_locals, ctx);
            out.push_str(" else { ");
            out.push_str(&lelse);
            out.push_str(" }");
            next_i = else_end;
        }
    }

    Some((out, next_i))
}

fn find_statement_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(src, i) {
            let mut parser = JsxParser::new(src, i);
            if parser.parse_element().is_ok() {
                i = parser.pos;
                continue;
            }
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b';' if paren == 0 && bracket == 0 && brace == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn at_stmt_start(out: &str) -> bool {
    let t = out.trim_end();
    t.is_empty() || t.ends_with(';') || t.ends_with('{') || t.ends_with('}')
}

fn is_word_at(bytes: &[u8], pos: usize, word: &[u8]) -> bool {
    if !bytes[pos..].starts_with(word) {
        return false;
    }
    if pos > 0 && (bytes[pos - 1].is_ascii_alphanumeric() || bytes[pos - 1] == b'_' || bytes[pos - 1] == b'.') {
        return false;
    }
    let after = pos + word.len();
    if after < bytes.len() && (bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_') {
        return false;
    }
    true
}

fn lower_expr_body(src: &str, locals: &BTreeSet<String>, ctx: &mut LowerCtx<'_>) -> String {
    // Handle Rust `if cond { a } [else if ...] [else { b }]` expression -> ternary chain
    if let Some(ternary) = try_lower_rust_if_else(src, locals, ctx) {
        return ternary;
    }

    let mut out = String::with_capacity(src.len() + 32);
    let bytes = src.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        let b = bytes[i];

        // Copy string/template literals untouched
        if b == b'"' || b == b'\'' {
            let end = skip_quoted(bytes, i);
            out.push_str(&src[i..end]);
            i = end;
            continue;
        }

        // Inline JSX element or fragment `<Tag ...>` / `<>...</>` -> `__pe.h(...)` / `__pe.frag(...)`
        if b == b'<' && looks_like_jsx_start(src, i) {
            let mut parser = JsxParser::new(src, i);
            if let Ok(elem) = parser.parse_element() {
                *ctx.has_blocks = true;
                out.push_str(&lower_jsx_to_h(&elem, locals, ctx));
                i = parser.pos;
                continue;
            }
        }

        // Nested Rust closure: `|| body` or `|a, b| body` (only at expression-start position, NOT logical OR `a || b`)
        if b == b'|' && at_expr_start(&out) {
            if let Some((closure_js, next_i)) = try_lower_nested_closure(src, i, locals, ctx) {
                out.push_str(&closure_js);
                i = next_i;
                continue;
            }
        }

        // Nested JS arrow: `(a, b) => body`
        if b == b'(' && at_expr_start(&out) {
            if let Some((arrow_js, next_i)) = try_lower_nested_js_arrow(src, i, locals, ctx) {
                out.push_str(&arrow_js);
                i = next_i;
                continue;
            }
        }

        // Special Rust macro: `format!(...)` -> `__pe.rust.fmt(...)`
        if bytes[i..].starts_with(b"format!(") {
            ctx.used_helpers.insert("fmt".to_string());
            let close = find_matching_paren(src, i + 8);
            let inner = lower_expr_body(&src[i + 8..close], locals, ctx);
            out.push_str("__pe.rust.fmt(");
            out.push_str(&inner);
            out.push(')');
            i = (close + 1).min(bytes.len());
            continue;
        }

        // Special Rust macro: `vec![...]` -> `[...]`
        if bytes[i..].starts_with(b"vec![") {
            let close = find_matching_bracket(src, i + 5);
            let inner = lower_expr_body(&src[i + 5..close], locals, ctx);
            out.push('[');
            out.push_str(&inner);
            out.push(']');
            i = (close + 1).min(bytes.len());
            continue;
        }

        // Page::redirect / Page::redirect_external / Page::path / Page::query (H-09)
        if bytes[i..].starts_with(b"Page::redirect_external(") {
            let close = find_matching_paren(src, i + 24);
            let inner = lower_expr_body(&src[i + 24..close], locals, ctx);
            out.push_str("__lyn.navigate(");
            out.push_str(&inner);
            out.push_str(",{replace:true,sameOrigin:false})");
            i = (close + 1).min(bytes.len());
            continue;
        }
        if bytes[i..].starts_with(b"Page::redirect(") {
            let close = find_matching_paren(src, i + 15);
            let inner = lower_expr_body(&src[i + 15..close], locals, ctx);
            out.push_str("__lyn.navigate(");
            out.push_str(&inner);
            out.push_str(",{replace:true,sameOrigin:true})");
            i = (close + 1).min(bytes.len());
            continue;
        }
        if bytes[i..].starts_with(b"Page::path()") {
            ctx.used_helpers.insert("page_path".to_string());
            *ctx.uses_page_path = true;
            out.push_str("__pe.rust.page_path()");
            i += 12;
            continue;
        }
        if bytes[i..].starts_with(b"Page::query(") {
            ctx.used_helpers.insert("page_query".to_string());
            let close = find_matching_paren(src, i + 12);
            let inner = lower_expr_body(&src[i + 12..close], locals, ctx);
            out.push_str("__pe.rust.page_query(");
            out.push_str(&inner);
            out.push(')');
            i = (close + 1).min(bytes.len());
            continue;
        }

        // `std::cmp::` / `lyn::` prefixes
        if bytes[i..].starts_with(b"std::cmp::") {
            i += 10;
            continue;
        }
        if bytes[i..].starts_with(b"lyn::") {
            i += 5;
            continue;
        }

        // Identifiers (variables, function calls, property accesses)
        if b.is_ascii_alphabetic() || b == b'_' {
            let prev_is_dot = i > 0 && bytes[i - 1] == b'.';
            let id_start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &src[id_start..i];

            // Inline `if cond { a } else { b }` nested inside a larger expression
            if !prev_is_dot && ident == "if" && at_expr_start(&out) {
                if let Some((tern, next_pos)) = try_lower_inline_if(src, id_start, locals, ctx) {
                    out.push_str(&tern);
                    i = next_pos;
                    continue;
                }
            }

            // Method calls on expressions: `.len()`, `.trim()`, `.to_lowercase()`, `.max(x)`, etc.
            if prev_is_dot && i < bytes.len() && bytes[i] == b'(' {
                if let Some(helper) = map_rust_method_helper(ident) {
                    let close = find_matching_paren(src, i + 1);
                    let args = lower_expr_body(&src[i + 1..close], locals, ctx);
                    if out.ends_with('.') {
                        out.pop();
                        let recv = pop_receiver(&mut out);
                        ctx.used_helpers.insert(helper.to_string());
                        out.push_str("__pe.rust.");
                        out.push_str(helper);
                        out.push('(');
                        out.push_str(&recv);
                        if !args.trim().is_empty() {
                            out.push(',');
                            out.push_str(&args);
                        }
                        out.push(')');
                        i = (close + 1).min(bytes.len());
                        continue;
                    }
                }
            }

            // Free function calls: `fn_name(args...)`
            if !prev_is_dot && i < bytes.len() && bytes[i] == b'(' {
                let close = find_matching_paren(src, i + 1);
                let raw_args = &src[i + 1..close];

                if ident == "navigate" {
                    let nav_js = lower_navigate_call(raw_args, locals, ctx);
                    out.push_str(&nav_js);
                    i = (close + 1).min(bytes.len());
                    continue;
                }

                let lowered_args = lower_expr_body(raw_args, locals, ctx);

                // `call()` runner invocation: `run_export(url, body)` -> `__s.__call(idx, url, body)`
                if let Some(&call_idx) = ctx.call_runners.get(ident) {
                    out.push_str("(await __s.__call(");
                    out.push_str(&call_idx.to_string());
                    if !lowered_args.trim().is_empty() {
                        out.push(',');
                        out.push_str(&lowered_args);
                    }
                    out.push_str("))");
                    i = (close + 1).min(bytes.len());
                    continue;
                }

                // Local component helper closure call: `open_drawer(task.id)` -> `(await __h.open_drawer(__s, __p, task.id))`
                if let Some(&is_async) = ctx.local_handlers.get(ident) {
                    if is_async {
                        out.push_str("(await __h.");
                    } else {
                        out.push_str("__h.");
                    }
                    out.push_str(ident);
                    out.push_str("(__s, __p");
                    if !lowered_args.trim().is_empty() {
                        out.push(',');
                        out.push_str(&lowered_args);
                    }
                    if is_async {
                        out.push_str("))");
                    } else {
                        out.push(')');
                    }
                    i = (close + 1).min(bytes.len());
                    continue;
                }

                if let Some(helper) = map_free_helper(ident) {
                    ctx.used_helpers.insert(helper.to_string());
                    out.push_str("__pe.rust.");
                    out.push_str(helper);
                    out.push('(');
                    out.push_str(&lowered_args);
                    out.push(')');
                    i = (close + 1).min(bytes.len());
                    continue;
                }

                if ctx.server_fns.contains(ident) {
                    ctx.called_rpcs.insert(ident.to_string());
                    out.push_str("(await __lyn.callServer(\"");
                    out.push_str(ident);
                    out.push_str("\",[");
                    out.push_str(&lowered_args);
                    out.push_str("]))");
                    i = (close + 1).min(bytes.len());
                    continue;
                }

                out.push_str(ident);
                out.push('(');
                out.push_str(&lowered_args);
                out.push(')');
                i = (close + 1).min(bytes.len());
                continue;
            }

            // Variable binding rewrite: state -> `s.<name>`, derived -> `d.<name>`, prop -> `p.<name>`
            if !prev_is_dot && !locals.contains(ident) {
                let mut peek = i;
                while peek < bytes.len() && bytes[peek].is_ascii_whitespace() {
                    peek += 1;
                }
                let is_obj_key = peek < bytes.len()
                    && bytes[peek] == b':'
                    && !(peek + 1 < bytes.len() && bytes[peek + 1] == b':')
                    && is_in_object_key_pos(&out);
                if !is_obj_key {
                    if ctx.state_vars.contains(ident) {
                        out.push_str("__s.");
                        out.push_str(ident);
                        continue;
                    }
                    if ctx.derived_vars.contains(ident) {
                        *ctx.uses_derived = true;
                        out.push_str("__d.");
                        out.push_str(ident);
                        continue;
                    }
                    if ctx.prop_vars.contains(ident) {
                        out.push_str("__p.");
                        out.push_str(ident);
                        continue;
                    }
                }
            }

            // Rust `None` -> JS `null`
            if !prev_is_dot && ident == "None" {
                out.push_str("null");
                continue;
            }

            out.push_str(ident);
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

/// Lowers a parsed `JsxElement` inside a reactive block expression to `__pe.h(...)` or `__pe.frag(...)`.
pub fn lower_jsx_to_h(
    elem: &JsxElement,
    locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> String {
    if elem.is_fragment {
        let mut children_js = Vec::new();
        for ch in &elem.children {
            if let Some(cjs) = lower_jsx_child_to_h(ch, locals, ctx) {
                children_js.push(cjs);
            }
        }
        return format!("__pe.frag({})", children_js.join(", "));
    }

    let mut perm_guard: Option<String> = None;
    let mut attr_entries: Vec<String> = Vec::new();

    for attr in &elem.attrs {
        if attr.name == "permission" {
            if let JsxAttrValue::StringLit(key) = &attr.value {
                if !key.trim().is_empty() {
                    ctx.used_helpers.insert("is_allowed".to_string());
                    perm_guard = Some(key.clone());
                }
            }
            continue;
        }
        if attr.is_forbidden_lowercase_event() || attr.name.eq_ignore_ascii_case("srcdoc") {
            continue;
        }

        let key_lit = format!("{:?}", attr.name);
        if attr.is_event_handler() {
            if let JsxAttrValue::Expr(expr) = &attr.value {
                let h_js = lower_handler_with_locals(expr, locals, ctx);
                attr_entries.push(format!("{}: {}", key_lit, h_js));
            }
        } else {
            match &attr.value {
                JsxAttrValue::StringLit(s) => {
                    attr_entries.push(format!("{}: {:?}", key_lit, s));
                }
                JsxAttrValue::BoolTrue => {
                    attr_entries.push(format!("{}: true", key_lit));
                }
                JsxAttrValue::Expr(expr) => {
                    let v_js = lower_expr_body(expr.trim(), locals, ctx);
                    attr_entries.push(format!("{}: ({})", key_lit, v_js));
                }
            }
        }
    }

    let attrs_js = if attr_entries.is_empty() {
        "null".to_string()
    } else {
        format!("{{ {} }}", attr_entries.join(", "))
    };

    let mut args = vec![format!("{:?}", elem.tag), attrs_js];
    for ch in &elem.children {
        if let Some(cjs) = lower_jsx_child_to_h(ch, locals, ctx) {
            args.push(cjs);
        }
    }

    let node_js = format!("__pe.h({})", args.join(", "));
    if let Some(pkey) = perm_guard {
        format!("(__pe.rust.is_allowed({:?}) ? {} : null)", pkey, node_js)
    } else {
        node_js
    }
}

fn lower_jsx_child_to_h(
    child: &JsxChild,
    locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<String> {
    match child {
        JsxChild::Text(t) => {
            if t.contains('\n') && t.trim().is_empty() {
                None
            } else {
                Some(format!("{:?}", t))
            }
        }
        JsxChild::Expr(e) => {
            let tr = e.trim();
            if tr.is_empty() {
                None
            } else {
                Some(format!("({})", lower_expr_body(tr, locals, ctx)))
            }
        }
        JsxChild::Element(el) => Some(lower_jsx_to_h(el, locals, ctx)),
    }
}

fn lower_navigate_call(raw_args: &str, locals: &BTreeSet<String>, ctx: &mut LowerCtx<'_>) -> String {
    let parts = split_top_level_args(raw_args);
    if parts.is_empty() {
        return "__lyn.navigate(\"/\")".to_string();
    }
    let url_js = lower_expr_body(parts[0].trim(), locals, ctx);
    if parts.len() == 1 {
        return format!("__lyn.navigate({})", url_js);
    }
    // Check if second arg is already an object literal `{ ... }`
    let p1 = parts[1].trim();
    if p1.starts_with('{') && p1.ends_with('}') {
        let opts_js = lower_expr_body(p1, locals, ctx);
        return format!("__lyn.navigate({}, {})", url_js, opts_js);
    }
    // Named kwargs: `shallow: true, replace: false, reload: true`
    let mut kv = Vec::new();
    for arg in parts.iter().skip(1) {
        let a = arg.trim();
        if let Some(colon) = a.find(':') {
            let k = a[..colon].trim();
            let v = lower_expr_body(a[colon + 1..].trim(), locals, ctx);
            kv.push(format!("{}: {}", k, v));
        }
    }
    if kv.is_empty() {
        format!("__lyn.navigate({})", url_js)
    } else {
        format!("__lyn.navigate({}, {{ {} }})", url_js, kv.join(", "))
    }
}

fn try_lower_nested_closure(
    src: &str,
    pipe_pos: usize,
    outer_locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let (params, after_pipe) = if bytes[pipe_pos..].starts_with(b"||") {
        (Vec::new(), pipe_pos + 2)
    } else {
        let rest = &src[pipe_pos + 1..];
        let end = find_closure_param_end(rest)?;
        let p = parse_param_names(&rest[..end]);
        (p, pipe_pos + 1 + end + 1)
    };

    let mut body_start = after_pipe;
    while body_start < bytes.len() && bytes[body_start].is_ascii_whitespace() {
        body_start += 1;
    }
    if body_start >= bytes.len() {
        return None;
    }

    let mut inner_locals = outer_locals.clone();
    for p in &params {
        inner_locals.insert(p.clone());
    }

    if bytes[body_start] == b'{' {
        let bend = find_matching_brace(src, body_start);
        let lbody = lower_stmt_block(&src[body_start + 1..bend.saturating_sub(1)], &mut inner_locals, ctx);
        let is_async = contains_top_level_await(&lbody);
        let prefix = if is_async { "async " } else { "" };
        return Some((
            format!("{}({}) => {{ {} }}", prefix, params.join(", "), lbody),
            bend,
        ));
    }

    let expr_end = find_closure_expr_end(src, body_start);
    let raw_body = src[body_start..expr_end].trim();
    let lbody = lower_expr_body(raw_body, &inner_locals, ctx);
    let is_async = contains_top_level_await(&lbody);
    let prefix = if is_async { "async " } else { "" };
    Some((
        format!("{}({}) => ({})", prefix, params.join(", "), lbody),
        expr_end,
    ))
}

fn try_lower_nested_js_arrow(
    src: &str,
    paren_pos: usize,
    outer_locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let close = find_matching_paren(src, paren_pos + 1);
    if close >= bytes.len() {
        return None;
    }
    let mut after = close + 1;
    while after < bytes.len() && bytes[after].is_ascii_whitespace() {
        after += 1;
    }
    if !bytes[after..].starts_with(b"=>") {
        return None;
    }
    let params = parse_param_names(&src[paren_pos + 1..close]);
    let mut body_start = after + 2;
    while body_start < bytes.len() && bytes[body_start].is_ascii_whitespace() {
        body_start += 1;
    }
    let mut inner_locals = outer_locals.clone();
    for p in &params {
        inner_locals.insert(p.clone());
    }

    if body_start < bytes.len() && bytes[body_start] == b'{' {
        let bend = find_matching_brace(src, body_start);
        let lbody = lower_stmt_block(&src[body_start + 1..bend.saturating_sub(1)], &mut inner_locals, ctx);
        let is_async = contains_top_level_await(&lbody);
        let prefix = if is_async { "async " } else { "" };
        return Some((
            format!("{}({}) => {{ {} }}", prefix, params.join(", "), lbody),
            bend,
        ));
    }

    let expr_end = find_closure_expr_end(src, body_start);
    let raw_body = src[body_start..expr_end].trim();
    let lbody = lower_expr_body(raw_body, &inner_locals, ctx);
    let is_async = contains_top_level_await(&lbody);
    let prefix = if is_async { "async " } else { "" };
    Some((
        format!("{}({}) => ({})", prefix, params.join(", "), lbody),
        expr_end,
    ))
}

fn find_closure_expr_end(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(src, i) {
            let mut parser = JsxParser::new(src, i);
            if parser.parse_element().is_ok() {
                i = parser.pos;
                continue;
            }
        }
        match b {
            b'(' => paren += 1,
            b')' => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    return i;
                }
                paren -= 1;
            }
            b'[' => bracket += 1,
            b']' => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    return i;
                }
                bracket -= 1;
            }
            b'{' => brace += 1,
            b'}' => {
                if paren == 0 && bracket == 0 && brace == 0 {
                    return i;
                }
                brace -= 1;
            }
            b',' | b';' if paren == 0 && bracket == 0 && brace == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn at_expr_start(out: &str) -> bool {
    let t = out.trim_end();
    if t.is_empty() {
        return true;
    }
    if t.ends_with("=>") || t.ends_with("return") {
        return true;
    }
    matches!(
        t.as_bytes().last(),
        Some(b'(' | b',' | b'=' | b':' | b'{' | b'[' | b'?' | b';' | b'!' | b'&' | b'|')
    )
}

fn is_in_object_key_pos(out: &str) -> bool {
    let t = out.trim_end();
    matches!(t.as_bytes().last(), Some(b'{' | b','))
}

fn is_plain_ident(s: &str) -> bool {
    let bytes = s.as_bytes();
    !bytes.is_empty()
        && (bytes[0].is_ascii_alphabetic() || bytes[0] == b'_')
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

/// Checks whether `await ` appears outside nested arrow/function bodies.
fn contains_top_level_await(js: &str) -> bool {
    let bytes = js.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        // Skip nested arrow function bodies `=> { ... }` or `=> expr` so an `await` inside
        // an inner `onClick` handler never marks an outer `map((u) => __pe.h(...))` async!
        if i + 1 < bytes.len() && bytes[i] == b'=' && bytes[i + 1] == b'>' {
            i += 2;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'{' {
                i = find_matching_brace(js, i);
                continue;
            }
            let mut paren = 0usize;
            let mut bracket = 0usize;
            let mut brace = 0usize;
            while i < bytes.len() {
                let b = bytes[i];
                if b == b'"' || b == b'\'' {
                    i = skip_quoted(bytes, i);
                    continue;
                }
                match b {
                    b'(' => paren += 1,
                    b')' => {
                        if paren == 0 && bracket == 0 && brace == 0 {
                            break;
                        }
                        paren = paren.saturating_sub(1);
                    }
                    b'[' => bracket += 1,
                    b']' => {
                        if paren == 0 && bracket == 0 && brace == 0 {
                            break;
                        }
                        bracket = bracket.saturating_sub(1);
                    }
                    b'{' => brace += 1,
                    b'}' => {
                        if paren == 0 && bracket == 0 && brace == 0 {
                            break;
                        }
                        brace = brace.saturating_sub(1);
                    }
                    b',' | b';' if paren == 0 && bracket == 0 && brace == 0 => break,
                    _ => {}
                }
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"await ") {
            return true;
        }
        i += 1;
    }
    false
}

fn try_lower_rust_if_else(
    src: &str,
    locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<String> {
    let trimmed = src.trim();
    if !is_word_at(trimmed.as_bytes(), 0, b"if") {
        return None;
    }
    let (js, end) = try_lower_inline_if(trimmed, 0, locals, ctx)?;
    if trimmed[end..].trim().is_empty() {
        Some(js)
    } else {
        None
    }
}

fn try_lower_inline_if(
    src: &str,
    start: usize,
    locals: &BTreeSet<String>,
    ctx: &mut LowerCtx<'_>,
) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    let mut p = start + 2;
    while p < bytes.len() && bytes[p].is_ascii_whitespace() {
        p += 1;
    }
    let brace = find_cond_brace(src, p)?;
    let cond = src[p..brace].trim();
    let then_end = find_matching_brace(src, brace);
    if then_end <= brace + 1 {
        return None;
    }
    let then_body = src[brace + 1..then_end - 1].trim();
    let lc = lower_expr_body(cond, locals, ctx);
    let lt = lower_expr_body(then_body, locals, ctx);

    let mut q = then_end;
    while q < bytes.len() && bytes[q].is_ascii_whitespace() {
        q += 1;
    }
    if is_word_at(bytes, q, b"else") {
        let mut r = q + 4;
        while r < bytes.len() && bytes[r].is_ascii_whitespace() {
            r += 1;
        }
        if is_word_at(bytes, r, b"if") {
            let (le, after) = try_lower_inline_if(src, r, locals, ctx)?;
            return Some((format!("(({}) ? ({}) : ({}))", lc, lt, le), after));
        } else if r < bytes.len() && bytes[r] == b'{' {
            let else_end = find_matching_brace(src, r);
            let else_body = src[r + 1..else_end - 1].trim();
            let le = lower_expr_body(else_body, locals, ctx);
            return Some((format!("(({}) ? ({}) : ({}))", lc, lt, le), else_end));
        }
    }

    // Single `if cond { <JSX/> }` without else -> `(cond ? <JSX/> : null)`
    Some((format!("(({}) ? ({}) : null)", lc, lt), then_end))
}

fn find_cond_brace(src: &str, start: usize) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' if paren == 0 && bracket == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

pub fn split_top_level_args(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut start = 0usize;
    let mut i = 0usize;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(s, i) {
            let mut parser = JsxParser::new(s, i);
            if parser.parse_element().is_ok() {
                i = parser.pos;
                continue;
            }
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b',' if paren == 0 && bracket == 0 && brace == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

fn skip_quoted(bytes: &[u8], start: usize) -> usize {
    let q = bytes[start];
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != q {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        i += 1;
    }
    (i + 1).min(bytes.len())
}

fn map_free_helper(name: &str) -> Option<&'static str> {
    match name {
        "is_allowed" | "isAllowed" => Some("is_allowed"),
        "z_index" | "zIndex" => Some("z_index"),
        "z_index_next" | "zIndexNext" => Some("z_index_next"),
        "z_index_release" | "zIndexRelease" => Some("z_index_release"),
        "z_index_current" | "zIndexCurrent" => Some("z_index_current"),
        "number_format" | "format_number" | "formatNumber" => Some("number_format"),
        "fmt_php" | "fmt" => Some("fmt_php"),
        "fmt_usd" | "money" => Some("fmt_usd"),
        "cx" => Some("cx"),
        "ucfirst" | "capitalize" => Some("ucfirst"),
        "upper" | "strtoupper" => Some("upper"),
        "lower" | "strtolower" => Some("lower"),
        "substr" => Some("substr"),
        "trim" => Some("trim"),
        "contains" => Some("contains"),
        "in_array" => Some("in_array"),
        "get" => Some("get"),
        "set_key" => Some("set_key"),
        "merge" => Some("merge"),
        "column" => Some("column"),
        "join" | "implode" => Some("join"),
        "split" => Some("split"),
        "slice" => Some("slice"),
        "slugify" => Some("slugify"),
        "min" => Some("min"),
        "max" => Some("max"),
        "clamp" => Some("clamp"),
        "abs" => Some("abs"),
        "round" => Some("round"),
        "floor" => Some("floor"),
        "ceil" => Some("ceil"),
        "len" => Some("len"),
        "count" => Some("count"),
        "sum" => Some("sum"),
        "sum_by" => Some("sum_by"),
        "filter" => Some("filter"),
        "map" => Some("map"),
        "map_idx" => Some("map_idx"),
        "find" => Some("find"),
        "any" => Some("any"),
        "all" => Some("all"),
        "sort" => Some("sort"),
        "reverse" => Some("reverse"),
        "unique" => Some("unique"),
        "range" => Some("range"),
        "keys" => Some("keys"),
        "values" => Some("values"),
        "push" => Some("push"),
        "remove_at" => Some("remove_at"),
        "to_int" | "intval" | "parse_int" => Some("parse_int"),
        "to_float" | "floatval" | "parse_float" => Some("parse_float"),
        "to_string" | "strval" => Some("to_string"),
        "coalesce" => Some("coalesce"),
        "json_encode" => Some("json_encode"),
        "json_decode" => Some("json_decode"),
        "url_encode" | "urlencode" => Some("url_encode"),
        "url_decode" => Some("url_decode"),
        "tasks_for_column" => Some("tasks_for_column"),
        "holiday_for_date" => Some("holiday_for_date"),
        _ => None,
    }
}

fn map_rust_method_helper(method: &str) -> Option<&'static str> {
    match method {
        "len" => Some("len"),
        "is_empty" => Some("is_empty"),
        "trim" => Some("trim"),
        "trim_start" => Some("trim_start"),
        "trim_end" => Some("trim_end"),
        "to_lowercase" => Some("to_lowercase"),
        "to_uppercase" => Some("to_uppercase"),
        "contains" => Some("contains"),
        "starts_with" => Some("starts_with"),
        "ends_with" => Some("ends_with"),
        "replace" => Some("replace"),
        "split" => Some("split"),
        "join" => Some("join"),
        "max" => Some("max"),
        "min" => Some("min"),
        "clamp" => Some("clamp"),
        "abs" => Some("abs"),
        "round" => Some("round"),
        "floor" => Some("floor"),
        "ceil" => Some("ceil"),
        "to_string" => Some("to_string"),
        _ => None,
    }
}

fn pop_receiver(out: &mut String) -> String {
    let bytes = out.as_bytes();
    if bytes.is_empty() {
        return String::new();
    }
    let mut start = bytes.len();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while start > 0 {
        let b = bytes[start - 1];
        if b == b')' {
            paren += 1;
            start -= 1;
            continue;
        }
        if b == b'(' {
            if paren == 0 {
                break;
            }
            paren -= 1;
            start -= 1;
            continue;
        }
        if b == b']' {
            bracket += 1;
            start -= 1;
            continue;
        }
        if b == b'[' {
            if bracket == 0 {
                break;
            }
            bracket -= 1;
            start -= 1;
            continue;
        }
        if paren > 0 || bracket > 0 {
            start -= 1;
            continue;
        }
        if b.is_ascii_alphanumeric() || b == b'_' || b == b'.' {
            start -= 1;
        } else {
            break;
        }
    }
    out.split_off(start)
}

pub fn find_matching_paren(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_quoted(bytes, i);
                continue;
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

pub fn find_matching_bracket(s: &str, start: usize) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() && depth > 0 {
        match bytes[i] {
            b'"' | b'\'' => {
                i = skip_quoted(bytes, i);
                continue;
            }
            b'[' => depth += 1,
            b']' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

pub fn find_matching_brace(s: &str, open: usize) -> usize {
    let bytes = s.as_bytes();
    let mut depth = 0usize;
    let mut i = open;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_rust_closure_state_rpc_and_methods() {
        let states = BTreeSet::from(["qty".to_string(), "in_cart".to_string(), "items".to_string()]);
        let props = BTreeSet::from(["sku".to_string()]);
        let derived = BTreeSet::from(["total".to_string()]);
        let rpcs = BTreeSet::from(["add_to_cart".to_string()]);
        let handlers = BTreeMap::from([("open_modal".to_string(), false)]);
        let runners = BTreeMap::from([("run_upload".to_string(), 0usize)]);
        let mut helpers = BTreeSet::new();
        let mut called = BTreeSet::new();
        let mut uses_path = false;
        let mut uses_derived = false;
        let mut has_blocks = false;
        let mut ctx = LowerCtx {
            state_vars: &states,
            prop_vars: &props,
            derived_vars: &derived,
            server_fns: &rpcs,
            local_handlers: &handlers,
            call_runners: &runners,
            used_helpers: &mut helpers,
            called_rpcs: &mut called,
            uses_page_path: &mut uses_path,
            uses_derived: &mut uses_derived,
            has_blocks: &mut has_blocks,
        };

        let js1 = lower_handler("|| qty = qty.max(1) - 1", &mut ctx);
        assert!(js1.contains("__s.qty = __pe.rust.max(__s.qty,1) - 1"), "got {}", js1);
        assert!(ctx.used_helpers.contains("max"));

        let js2 = lower_handler("|| in_cart = add_to_cart(sku, qty)", &mut ctx);
        assert!(js2.starts_with("async (__s, __p, __e) =>"), "got {}", js2);
        assert!(js2.contains("await __lyn.callServer(\"add_to_cart\",[__p.sku, __s.qty])"), "got {}", js2);
        assert!(ctx.called_rpcs.contains("add_to_cart"));

        let js3 = lower_handler("|| Page::redirect(\"/dashboard\")", &mut ctx);
        assert!(js3.contains("__lyn.navigate(\"/dashboard\",{replace:true,sameOrigin:true})"));

        // Inline JSX block lowering with nested closure + permission guard
        let blk = lower_value_expr(
            r#"map(items, |t| <article key={t.id} permission="tasks.view" onClick={|| open_modal(t.id)}>{t.title}</article>)"#,
            &mut ctx,
        );
        assert!(*ctx.has_blocks);
        assert!(blk.contains("__pe.rust.map(__s.items, (t) =>"), "got {}", blk);
        assert!(blk.contains("__pe.rust.is_allowed(\"tasks.view\") ? __pe.h(\"article\""), "got {}", blk);
        assert!(blk.contains("__h.open_modal(__s, __p,t.id)"), "got {}", blk);
        assert!(!blk.contains("permission"), "must strip permission attr: {}", blk);

        // Call runner & shallow navigate
        let js4 = lower_handler("|| { run_upload(\"/api/up\", qty); navigate(\"/?q=a\", shallow: true); }", &mut ctx);
        assert!(js4.contains("__s.__call(0,\"/api/up\", __s.qty)"), "got {}", js4);
        assert!(js4.contains("__lyn.navigate(\"/?q=a\", { shallow: true })"), "got {}", js4);

        // Nested async onClick inside map() must NOT make the outer map callback async!
        let map_blk = lower_value_expr(
            r#"map(items, |t| <button onClick={|| add_to_cart(t.sku, 1)}>{t.name}</button>)"#,
            &mut ctx,
        );
        assert!(map_blk.contains("__pe.rust.map(__s.items, (t) =>"), "outer map must stay sync: {}", map_blk);
        assert!(!map_blk.contains("async (t)"), "outer map must NOT be async: {}", map_blk);
        assert!(map_blk.contains("async (__s, __p, __e) =>"), "inner onClick must be async: {}", map_blk);
    }
}
