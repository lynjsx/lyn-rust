//! Server-side expression & JSX block evaluator for live `.lynrs` SSR in `lynrs serve`.
//! Evaluates derived locals, field lookups, comparisons, conditionals, `map`/`filter` loops,
//! `cx(...)` class maps, style maps, formatters, and inline JSX directly into escaped HTML
//! so static pages ship 0 bytes of JS and interactive islands render full initial SSR markup.

use std::collections::BTreeMap;

use crate::compiler::expr_lower::{
    find_matching_brace, find_matching_bracket, find_matching_paren, split_top_level_args,
};
use crate::compiler::jsx_parser::{looks_like_jsx_start, JsxAttrValue, JsxChild, JsxElement, JsxParser};
use crate::core::{escape_attr_into, escape_html_into, safe_url, BOOL_ATTRS, URL_ATTRS, VOID_ELEMENTS};
use crate::json::Json;

#[derive(Debug, Clone)]
pub enum SsrVal {
    Json(Json),
    Html(String),
}

impl SsrVal {
    pub fn as_json(&self) -> Json {
        match self {
            SsrVal::Json(j) => j.clone(),
            SsrVal::Html(h) => Json::Str(h.clone()),
        }
    }

    pub fn is_truthy(&self) -> bool {
        match self {
            SsrVal::Html(h) => !h.is_empty(),
            SsrVal::Json(j) => json_is_truthy(j),
        }
    }

    pub fn to_html_string(&self) -> String {
        match self {
            SsrVal::Html(h) => h.clone(),
            SsrVal::Json(j) => {
                let mut out = String::new();
                escape_html_into(&mut out, &json_to_display(j));
                out
            }
        }
    }

    pub fn to_plain_string(&self) -> String {
        match self {
            SsrVal::Html(h) => h.clone(),
            SsrVal::Json(j) => json_to_display(j),
        }
    }
}

pub fn json_is_truthy(j: &Json) -> bool {
    match j {
        Json::Null => false,
        Json::Bool(b) => *b,
        Json::Int(n) => *n != 0,
        Json::Float(f) => *f != 0.0 && !f.is_nan(),
        Json::Str(s) => !s.is_empty() && s != "0",
        Json::Array(a) => !a.is_empty(),
        Json::Object(m) => !m.is_empty(),
    }
}

pub fn json_to_display(j: &Json) -> String {
    match j {
        Json::Null | Json::Bool(false) => String::new(),
        Json::Bool(true) => "1".to_string(),
        Json::Int(n) => n.to_string(),
        Json::Float(f) => {
            if f.fract() == 0.0 && f.abs() < 1e15 {
                format!("{}", *f as i64)
            } else {
                format!("{}", f)
            }
        }
        Json::Str(s) => s.clone(),
        Json::Array(arr) => arr.iter().map(json_to_display).collect::<Vec<_>>().join(""),
        Json::Object(_) => String::new(),
    }
}

pub fn format_number_commas(val: f64, decimals: usize) -> String {
    let neg = val < 0.0;
    let abs = val.abs();
    let fixed = format!("{:.*}", decimals, abs);
    let mut parts = fixed.splitn(2, '.');
    let int_part = parts.next().unwrap_or("0");
    let frac_part = parts.next();

    let mut rev = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (idx, ch) in int_part.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            rev.push(',');
        }
        rev.push(ch);
    }
    let formatted_int: String = rev.chars().rev().collect();
    let sign = if neg { "-" } else { "" };
    match frac_part {
        Some(f) if decimals > 0 => format!("{}{}.{}", sign, formatted_int, f),
        _ => format!("{}{}", sign, formatted_int),
    }
}

pub struct SsrEvalCtx<'a> {
    pub vars: BTreeMap<String, Json>,
    pub current_path: &'a str,
    pub query: &'a BTreeMap<String, String>,
    pub perm_checker: Option<&'a dyn Fn(&str) -> bool>,
}

impl<'a> SsrEvalCtx<'a> {
    pub fn eval(&self, expr: &str) -> SsrVal {
        let t = strip_outer_parens(expr.trim());
        if t.is_empty() || t == "null" || t == "None" {
            return SsrVal::Json(Json::Null);
        }
        if t == "true" {
            return SsrVal::Json(Json::Bool(true));
        }
        if t == "false" {
            return SsrVal::Json(Json::Bool(false));
        }

        // Inline JSX element or fragment
        if t.starts_with('<') && looks_like_jsx_start(t, 0) {
            let mut parser = JsxParser::new(t, 0);
            if let Ok(elem) = parser.parse_element() {
                if t[parser.pos..].trim().is_empty() {
                    return SsrVal::Html(self.render_jsx_static(&elem));
                }
            }
        }

        // Rust `if cond { then } [else if ... | else { ... }]`
        if let Some(val) = self.try_eval_if_expr(t) {
            return val;
        }

        // Ternary `cond ? a : b`
        if let Some((cond, yes, no)) = split_top_level_ternary(t) {
            return if self.eval(cond).is_truthy() {
                self.eval(yes)
            } else {
                self.eval(no)
            };
        }

        // Logical OR `||` (not starting with `||`)
        if let Some((lhs, rhs)) = split_top_level_binop(t, "||") {
            let lv = self.eval(lhs);
            return if lv.is_truthy() {
                SsrVal::Json(Json::Bool(true))
            } else {
                SsrVal::Json(Json::Bool(self.eval(rhs).is_truthy()))
            };
        }

        // Logical AND `&&`
        if let Some((lhs, rhs)) = split_top_level_binop(t, "&&") {
            let lv = self.eval(lhs);
            return if !lv.is_truthy() {
                SsrVal::Json(Json::Bool(false))
            } else {
                SsrVal::Json(Json::Bool(self.eval(rhs).is_truthy()))
            };
        }

        // Null coalescing `??`
        if let Some((lhs, rhs)) = split_top_level_binop(t, "??") {
            let lv = self.eval(lhs).as_json();
            return if lv.is_null() {
                self.eval(rhs)
            } else {
                SsrVal::Json(lv)
            };
        }

        // Equality & comparison
        for op in ["===", "!==", "==", "!=", "<=", ">=", "<", ">"] {
            if let Some((lhs, rhs)) = split_top_level_binop(t, op) {
                let lv = self.eval(lhs).as_json();
                let rv = self.eval(rhs).as_json();
                let res = match op {
                    "===" | "==" => json_eq(&lv, &rv),
                    "!==" | "!=" => !json_eq(&lv, &rv),
                    "<=" => json_cmp(&lv, &rv) <= 0,
                    ">=" => json_cmp(&lv, &rv) >= 0,
                    "<" => json_cmp(&lv, &rv) < 0,
                    ">" => json_cmp(&lv, &rv) > 0,
                    _ => false,
                };
                return SsrVal::Json(Json::Bool(res));
            }
        }

        // Addition / Subtraction / String concatenation (left-associative: split from right!)
        if let Some((lhs, op, rhs)) = split_top_level_addsub(t) {
            let lv = self.eval(lhs).as_json();
            let rv = self.eval(rhs).as_json();
            if op == '+' {
                if matches!(lv, Json::Str(_)) || matches!(rv, Json::Str(_)) {
                    return SsrVal::Json(Json::Str(format!(
                        "{}{}",
                        json_to_display(&lv),
                        json_to_display(&rv)
                    )));
                }
                let a = lv.as_f64().unwrap_or(0.0);
                let b = rv.as_f64().unwrap_or(0.0);
                return SsrVal::Json(num_to_json(a + b));
            } else {
                let a = lv.as_f64().unwrap_or(0.0);
                let b = rv.as_f64().unwrap_or(0.0);
                return SsrVal::Json(num_to_json(a - b));
            }
        }

        // Multiplication / Division / Modulo
        if let Some((lhs, op, rhs)) = split_top_level_muldiv(t) {
            let a = self.eval(lhs).as_json().as_f64().unwrap_or(0.0);
            let b = self.eval(rhs).as_json().as_f64().unwrap_or(0.0);
            let r = match op {
                '*' => a * b,
                '/' => if b != 0.0 { a / b } else { 0.0 },
                '%' => if b != 0.0 { a % b } else { 0.0 },
                _ => 0.0,
            };
            return SsrVal::Json(num_to_json(r));
        }

        // Unary `!` or `-`
        if let Some(rest) = t.strip_prefix('!') {
            return SsrVal::Json(Json::Bool(!self.eval(rest).is_truthy()));
        }
        if let Some(rest) = t.strip_prefix('-') {
            if let Ok(n) = t.parse::<i64>() {
                return SsrVal::Json(Json::Int(n));
            }
            if let Ok(f) = t.parse::<f64>() {
                return SsrVal::Json(Json::Float(f));
            }
            let v = self.eval(rest).as_json().as_f64().unwrap_or(0.0);
            return SsrVal::Json(num_to_json(-v));
        }

        // Numeric literal
        if let Ok(n) = t.parse::<i64>() {
            return SsrVal::Json(Json::Int(n));
        }
        if let Ok(f) = t.parse::<f64>() {
            return SsrVal::Json(Json::Float(f));
        }

        // String literal
        if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
            if is_single_quoted_literal(t) {
                return SsrVal::Json(Json::Str(unescape_str(&t[1..t.len() - 1])));
            }
        }

        // Array literal `[...]` or `vec![...]`
        if let Some(inner) = t
            .strip_prefix("vec![")
            .and_then(|s| s.strip_suffix(']'))
            .or_else(|| t.strip_prefix('[').and_then(|s| s.strip_suffix(']')))
        {
            if is_single_bracket_expr(t) {
                let items = split_top_level_args(inner)
                    .into_iter()
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| self.eval(s).as_json())
                    .collect();
                return SsrVal::Json(Json::Array(items));
            }
        }

        // Object literal `{ "a": 1, "b": cond }`
        if t.starts_with('{') && t.ends_with('}') && find_matching_brace(t, 0) == t.len() {
            let inner = &t[1..t.len() - 1];
            let mut obj = Json::object();
            for pair in split_top_level_args(inner) {
                let p = pair.trim();
                if p.is_empty() {
                    continue;
                }
                if let Some(colon) = find_top_level_colon(p) {
                    let raw_k = p[..colon].trim();
                    let k = if (raw_k.starts_with('"') && raw_k.ends_with('"'))
                        || (raw_k.starts_with('\'') && raw_k.ends_with('\''))
                    {
                        raw_k[1..raw_k.len() - 1].to_string()
                    } else {
                        raw_k.to_string()
                    };
                    let v = self.eval(&p[colon + 1..]).as_json();
                    obj.insert(k, v);
                }
            }
            return SsrVal::Json(obj);
        }

        // `format!(...)` macro
        if let Some(inner) = t.strip_prefix("format!(").and_then(|s| s.strip_suffix(')')) {
            if find_matching_paren(t, 8) + 1 == t.len() {
                return SsrVal::Json(Json::Str(self.eval_format_macro(inner)));
            }
        }

        // `Page::path()` and `Page::query(key, def)`
        if t == "Page::path()" {
            return SsrVal::Json(Json::Str(self.current_path.to_string()));
        }
        if let Some(inner) = t.strip_prefix("Page::query(").and_then(|s| s.strip_suffix(')')) {
            let args = split_top_level_args(inner);
            let key = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
            let def = args.get(1).map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
            let val = self.query.get(&key).cloned().unwrap_or(def);
            return SsrVal::Json(Json::Str(val));
        }

        // Free function call: `fn_name(args...)`
        if let Some((fname, raw_args)) = split_free_call(t) {
            return self.eval_call(fname, raw_args);
        }

        // Dotted / indexed variable access & method calls: `a.b[c].len()`
        self.eval_path_or_method(t)
    }

    fn try_eval_if_expr(&self, t: &str) -> Option<SsrVal> {
        let rest = t.strip_prefix("if ")?;
        let brace = find_top_level_open_brace(rest)?;
        let cond = rest[..brace].trim();
        let then_end = find_matching_brace(rest, brace);
        if then_end <= brace + 1 {
            return None;
        }
        let then_body = rest[brace + 1..then_end - 1].trim();
        let after = rest[then_end..].trim();
        if self.eval(cond).is_truthy() {
            return Some(self.eval(then_body));
        }
        if let Some(else_rest) = after.strip_prefix("else") {
            let er = else_rest.trim();
            if er.starts_with("if ") {
                return self.try_eval_if_expr(er);
            }
            if er.starts_with('{') && er.ends_with('}') && find_matching_brace(er, 0) == er.len() {
                return Some(self.eval(er[1..er.len() - 1].trim()));
            }
        }
        Some(SsrVal::Json(Json::Null))
    }

    fn eval_format_macro(&self, inner: &str) -> String {
        let args = split_top_level_args(inner);
        if args.is_empty() {
            return String::new();
        }
        let template = self.eval(args[0]).to_plain_string();
        let vals: Vec<Json> = args.iter().skip(1).map(|a| self.eval(a).as_json()).collect();
        let mut out = String::with_capacity(template.len() + 16);
        let mut chars = template.chars().peekable();
        let mut idx = 0usize;
        while let Some(c) = chars.next() {
            if c == '{' {
                let mut spec = String::new();
                while let Some(&nc) = chars.peek() {
                    chars.next();
                    if nc == '}' {
                        break;
                    }
                    spec.push(nc);
                }
                if idx < vals.len() {
                    let v = &vals[idx];
                    idx += 1;
                    if let Some(d_str) = spec.strip_prefix(":.").or_else(|| spec.strip_prefix('.')) {
                        if let Ok(d) = d_str.parse::<usize>() {
                            out.push_str(&format!("{:.*}", d, v.as_f64().unwrap_or(0.0)));
                            continue;
                        }
                    }
                    out.push_str(&json_to_display(v));
                }
            } else {
                out.push(c);
            }
        }
        out
    }

    fn eval_call(&self, fname: &str, raw_args: &str) -> SsrVal {
        let args = split_top_level_args(raw_args);
        match fname {
            "map" | "map_idx" => {
                if args.len() < 2 {
                    return SsrVal::Html(String::new());
                }
                let list = self.eval(args[0]).as_json();
                let (params, body) = parse_closure_args_and_body(args[1].trim());
                let items: Vec<Json> = match list {
                    Json::Array(a) => a,
                    Json::Object(m) => m.into_iter().map(|(_, v)| v).collect(),
                    _ => Vec::new(),
                };
                let mut html_out = String::new();
                let mut json_out = Vec::new();
                let mut any_html = false;
                for (idx, item) in items.into_iter().enumerate() {
                    let mut child_ctx = SsrEvalCtx {
                        vars: self.vars.clone(),
                        current_path: self.current_path,
                        query: self.query,
                        perm_checker: self.perm_checker,
                    };
                    if let Some(p0) = params.first() {
                        child_ctx.vars.insert(p0.clone(), item);
                    }
                    if let Some(p1) = params.get(1) {
                        child_ctx.vars.insert(p1.clone(), Json::Int(idx as i64));
                    }
                    match child_ctx.eval(body) {
                        SsrVal::Html(h) => {
                            any_html = true;
                            html_out.push_str(&h);
                        }
                        SsrVal::Json(j) => {
                            if !j.is_null() {
                                html_out.push_str(&SsrVal::Json(j.clone()).to_html_string());
                            }
                            json_out.push(j);
                        }
                    }
                }
                if any_html {
                    SsrVal::Html(html_out)
                } else {
                    SsrVal::Json(Json::Array(json_out))
                }
            }
            "filter" => {
                if args.len() < 2 {
                    return SsrVal::Json(Json::Array(Vec::new()));
                }
                let list = self.eval(args[0]).as_json();
                let (params, body) = parse_closure_args_and_body(args[1].trim());
                let items: Vec<Json> = match list {
                    Json::Array(a) => a,
                    Json::Object(m) => m.into_iter().map(|(_, v)| v).collect(),
                    _ => Vec::new(),
                };
                let mut out = Vec::new();
                for (idx, item) in items.into_iter().enumerate() {
                    let mut child_ctx = SsrEvalCtx {
                        vars: self.vars.clone(),
                        current_path: self.current_path,
                        query: self.query,
                        perm_checker: self.perm_checker,
                    };
                    if let Some(p0) = params.first() {
                        child_ctx.vars.insert(p0.clone(), item.clone());
                    }
                    if let Some(p1) = params.get(1) {
                        child_ctx.vars.insert(p1.clone(), Json::Int(idx as i64));
                    }
                    if child_ctx.eval(body).is_truthy() {
                        out.push(item);
                    }
                }
                SsrVal::Json(Json::Array(out))
            }
            "tasks_for_column" => {
                let tasks = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let col_id = args.get(1).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64()).unwrap_or(0);
                let mut out = Vec::new();
                if let Json::Array(arr) = tasks {
                    for t in arr {
                        if t.get("column_id").and_then(Json::as_i64) == Some(col_id) {
                            out.push(t);
                        }
                    }
                }
                SsrVal::Json(Json::Array(out))
            }
            "holiday_for_date" => {
                let list = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let date = args.get(1).map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                if let Json::Array(arr) = list {
                    for h in arr {
                        if h.get("date").and_then(Json::as_str) == Some(date.as_str()) {
                            let name = h
                                .get("localName")
                                .and_then(Json::as_str)
                                .or_else(|| h.get("name").and_then(Json::as_str))
                                .unwrap_or("");
                            return SsrVal::Json(Json::Str(name.to_string()));
                        }
                    }
                }
                SsrVal::Json(Json::Null)
            }
            "cx" => {
                let mut classes = Vec::new();
                for a in args {
                    match self.eval(a).as_json() {
                        Json::Str(s) if !s.trim().is_empty() => classes.push(s.trim().to_string()),
                        Json::Array(arr) => {
                            for item in arr {
                                if let Json::Str(s) = item {
                                    if !s.trim().is_empty() {
                                        classes.push(s.trim().to_string());
                                    }
                                }
                            }
                        }
                        Json::Object(map) => {
                            for (k, v) in map {
                                if json_is_truthy(&v) {
                                    classes.push(k);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                SsrVal::Json(Json::Str(classes.join(" ")))
            }
            "len" | "count" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let n = match v {
                    Json::Array(a) => a.len(),
                    Json::Object(m) => m.len(),
                    Json::Str(s) => s.len(),
                    _ => 0,
                };
                SsrVal::Json(Json::Int(n as i64))
            }
            "sum" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let total: f64 = match v {
                    Json::Array(a) => a.iter().filter_map(Json::as_f64).sum(),
                    Json::Object(m) => m.iter().filter_map(|(_, v)| v.as_f64()).sum(),
                    _ => 0.0,
                };
                SsrVal::Json(num_to_json(total))
            }
            "number_format" | "format_number" | "formatNumber" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                let d = args.get(1).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64()).unwrap_or(0).max(0) as usize;
                SsrVal::Json(Json::Str(format_number_commas(n, d)))
            }
            "fmt_php" | "fmt" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Str(format_number_commas(n, 2)))
            }
            "fmt_usd" | "money" => {
                let cents = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Str(format!("${}", format_number_commas(cents / 100.0, 2))))
            }
            "upper" | "strtoupper" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                SsrVal::Json(Json::Str(s.to_uppercase()))
            }
            "lower" | "strtolower" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                SsrVal::Json(Json::Str(s.to_lowercase()))
            }
            "ucfirst" | "capitalize" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let mut c = s.chars();
                let out = match c.next() {
                    None => String::new(),
                    Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
                };
                SsrVal::Json(Json::Str(out))
            }
            "substr" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let start = args.get(1).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64()).unwrap_or(0);
                let len_opt = args.get(2).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64());
                let chars: Vec<char> = s.chars().collect();
                let st = if start < 0 {
                    (chars.len() as i64 + start).max(0) as usize
                } else {
                    (start as usize).min(chars.len())
                };
                let end = match len_opt {
                    Some(l) => (st + l.max(0) as usize).min(chars.len()),
                    None => chars.len(),
                };
                SsrVal::Json(Json::Str(chars[st..end].iter().collect()))
            }
            "trim" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                SsrVal::Json(Json::Str(s.trim().to_string()))
            }
            "slice" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let st = args.get(1).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64()).unwrap_or(0).max(0) as usize;
                let en = args.get(2).map(|a| self.eval(a).as_json()).and_then(|j| j.as_i64());
                match v {
                    Json::Array(arr) => {
                        let s = st.min(arr.len());
                        let e = en.map(|x| (x.max(0) as usize).min(arr.len())).unwrap_or(arr.len());
                        SsrVal::Json(Json::Array(if s <= e { arr[s..e].to_vec() } else { Vec::new() }))
                    }
                    Json::Str(strv) => {
                        let chs: Vec<char> = strv.chars().collect();
                        let s = st.min(chs.len());
                        let e = en.map(|x| (x.max(0) as usize).min(chs.len())).unwrap_or(chs.len());
                        SsrVal::Json(Json::Str(if s <= e { chs[s..e].iter().collect() } else { String::new() }))
                    }
                    _ => SsrVal::Json(Json::Array(Vec::new())),
                }
            }
            "join" | "implode" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let sep = args.get(1).map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let parts: Vec<String> = match v {
                    Json::Array(arr) => arr.iter().map(json_to_display).collect(),
                    _ => Vec::new(),
                };
                SsrVal::Json(Json::Str(parts.join(&sep)))
            }
            "column" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let k = args.get(1).map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let out: Vec<Json> = match v {
                    Json::Array(arr) => arr.into_iter().map(|x| x.get(&k).cloned().unwrap_or(Json::Null)).collect(),
                    _ => Vec::new(),
                };
                SsrVal::Json(Json::Array(out))
            }
            "contains" => {
                let hay = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let needle = args.get(1).map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let found = match hay {
                    Json::Array(arr) => arr.iter().any(|x| json_eq(x, &needle)),
                    _ => json_to_display(&hay).contains(&json_to_display(&needle)),
                };
                SsrVal::Json(Json::Bool(found))
            }
            "in_array" => {
                let needle = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let hay = args.get(1).map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let found = match hay {
                    Json::Array(arr) => arr.iter().any(|x| json_eq(x, &needle)),
                    _ => false,
                };
                SsrVal::Json(Json::Bool(found))
            }
            "get" => {
                let obj = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let key = args.get(1).map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let fb = args.get(2).map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let found = obj.get(&key).cloned().unwrap_or(Json::Null);
                SsrVal::Json(if found.is_null() { fb } else { found })
            }
            "coalesce" => {
                let v = args.first().map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                let fb = args.get(1).map(|a| self.eval(a).as_json()).unwrap_or(Json::Null);
                SsrVal::Json(if v.is_null() { fb } else { v })
            }
            "min" => {
                let nums: Vec<f64> = args.iter().filter_map(|a| self.eval(a).as_json().as_f64()).collect();
                let m = nums.into_iter().reduce(f64::min).unwrap_or(0.0);
                SsrVal::Json(num_to_json(m))
            }
            "max" => {
                let nums: Vec<f64> = args.iter().filter_map(|a| self.eval(a).as_json().as_f64()).collect();
                let m = nums.into_iter().reduce(f64::max).unwrap_or(0.0);
                SsrVal::Json(num_to_json(m))
            }
            "round" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Int(n.round() as i64))
            }
            "ceil" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Int(n.ceil() as i64))
            }
            "floor" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Int(n.floor() as i64))
            }
            "to_int" | "intval" | "parse_int" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Int(n as i64))
            }
            "to_float" | "floatval" | "parse_float" => {
                let n = args.first().map(|a| self.eval(a).as_json()).and_then(|j| j.as_f64()).unwrap_or(0.0);
                SsrVal::Json(Json::Float(n))
            }
            "to_string" | "strval" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                SsrVal::Json(Json::Str(s))
            }
            "url_encode" | "urlencode" => {
                let s = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                SsrVal::Json(Json::Str(percent_encode(&s)))
            }
            "z_index" | "zIndex" => {
                let layer = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let z = match layer.as_str() {
                    "sticky" => 100,
                    "dropdown" => 200,
                    "overlay" => 300,
                    "drawer" => 400,
                    "modal" => 500,
                    "popover" => 600,
                    "toast" => 700,
                    "tooltip" => 800,
                    _ => 0,
                };
                SsrVal::Json(Json::Int(z))
            }
            "is_allowed" | "isAllowed" => {
                let key = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                let allowed = self.perm_checker.map(|f| f(&key)).unwrap_or(true);
                SsrVal::Json(Json::Bool(allowed))
            }
            _ => SsrVal::Json(Json::Null),
        }
    }

    fn eval_path_or_method(&self, expr: &str) -> SsrVal {
        // Parse base identifier followed by `.field`, `[index_expr]`, or `.method(args)`
        let bytes = expr.as_bytes();
        let mut i = 0usize;
        while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
            i += 1;
        }
        if i == 0 {
            return SsrVal::Json(Json::Null);
        }
        let base_name = &expr[..i];
        let mut cur = self.vars.get(base_name).cloned().unwrap_or(Json::Null);

        while i < bytes.len() {
            if bytes[i] == b'.' {
                i += 1;
                let fstart = i;
                while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                    i += 1;
                }
                let field = &expr[fstart..i];
                if i < bytes.len() && bytes[i] == b'(' {
                    let close = find_matching_paren(expr, i + 1);
                    let raw_args = &expr[i + 1..close];
                    cur = self.apply_method(cur, field, raw_args);
                    i = (close + 1).min(bytes.len());
                } else {
                    cur = cur.get(field).cloned().unwrap_or(Json::Null);
                }
            } else if bytes[i] == b'[' {
                let close = find_matching_bracket(expr, i + 1);
                let key_val = self.eval(&expr[i + 1..close]).as_json();
                cur = match (&cur, &key_val) {
                    (Json::Array(arr), Json::Int(idx)) => arr.get(*idx as usize).cloned().unwrap_or(Json::Null),
                    (Json::Array(arr), Json::Float(f)) => arr.get(*f as usize).cloned().unwrap_or(Json::Null),
                    (Json::Object(map), _) => {
                        let k = json_to_display(&key_val);
                        map.iter().find(|(ek, _)| ek == &k).map(|(_, v)| v.clone()).unwrap_or(Json::Null)
                    }
                    _ => Json::Null,
                };
                i = (close + 1).min(bytes.len());
            } else {
                break;
            }
        }

        SsrVal::Json(cur)
    }

    fn apply_method(&self, recv: Json, method: &str, raw_args: &str) -> Json {
        let args = split_top_level_args(raw_args);
        match method {
            "len" => match recv {
                Json::Array(a) => Json::Int(a.len() as i64),
                Json::Object(m) => Json::Int(m.len() as i64),
                Json::Str(s) => Json::Int(s.len() as i64),
                _ => Json::Int(0),
            },
            "is_empty" => Json::Bool(match recv {
                Json::Array(a) => a.is_empty(),
                Json::Object(m) => m.is_empty(),
                Json::Str(s) => s.is_empty(),
                Json::Null => true,
                _ => false,
            }),
            "trim" => Json::Str(json_to_display(&recv).trim().to_string()),
            "to_lowercase" => Json::Str(json_to_display(&recv).to_lowercase()),
            "to_uppercase" => Json::Str(json_to_display(&recv).to_uppercase()),
            "to_string" => Json::Str(json_to_display(&recv)),
            "contains" => {
                let needle = args.first().map(|a| self.eval(a).to_plain_string()).unwrap_or_default();
                Json::Bool(json_to_display(&recv).contains(&needle))
            }
            _ => Json::Null,
        }
    }

    pub fn render_jsx_static(&self, elem: &JsxElement) -> String {
        if let Some(pattr) = elem.get_attr("permission") {
            if let JsxAttrValue::StringLit(key) = &pattr.value {
                if let Some(checker) = self.perm_checker {
                    if !checker(key) {
                        return String::new();
                    }
                }
            }
        }
        if elem.is_fragment {
            let mut out = String::new();
            for ch in &elem.children {
                self.render_child_static(ch, &mut out);
            }
            return out;
        }
        let mut out = String::new();
        out.push('<');
        out.push_str(&elem.tag);
        let mut raw_inner: Option<String> = None;

        for attr in &elem.attrs {
            if attr.is_event_handler() || attr.name == "permission" || attr.name == "key" {
                continue;
            }
            let mapped = match attr.name.as_str() {
                "className" => "class",
                "htmlFor" => "for",
                other => other,
            };
            let lower = mapped.to_ascii_lowercase();
            if lower.starts_with("on") || lower == "srcdoc" {
                continue;
            }
            if mapped == "html" {
                let v = match &attr.value {
                    JsxAttrValue::StringLit(s) => s.clone(),
                    JsxAttrValue::Expr(e) => self.eval(e).to_plain_string(),
                    JsxAttrValue::BoolTrue => String::new(),
                };
                raw_inner = Some(v);
                out.push_str(" data-pe-html=\"\"");
                continue;
            }
            match &attr.value {
                JsxAttrValue::BoolTrue => {
                    out.push(' ');
                    out.push_str(mapped);
                }
                JsxAttrValue::StringLit(s) => {
                    let effective = if URL_ATTRS.contains(&lower.as_str()) {
                        safe_url(s, &lower)
                    } else {
                        s.clone()
                    };
                    out.push(' ');
                    out.push_str(mapped);
                    out.push_str("=\"");
                    escape_attr_into(&mut out, &effective);
                    out.push('"');
                }
                JsxAttrValue::Expr(e) => {
                    let val = self.eval(e).as_json();
                    render_eval_attr(&mut out, mapped, &lower, &val);
                }
            }
        }
        out.push('>');
        if VOID_ELEMENTS.contains(&elem.tag.to_ascii_lowercase().as_str()) {
            return out;
        }
        if let Some(html) = raw_inner {
            out.push_str(&html);
        } else {
            for ch in &elem.children {
                self.render_child_static(ch, &mut out);
            }
        }
        out.push_str("</");
        out.push_str(&elem.tag);
        out.push('>');
        out
    }

    fn render_child_static(&self, child: &JsxChild, out: &mut String) {
        match child {
            JsxChild::Text(t) => escape_html_into(out, t),
            JsxChild::Expr(e) => {
                let val = self.eval(e);
                out.push_str(&val.to_html_string());
            }
            JsxChild::Element(el) => {
                out.push_str(&self.render_jsx_static(el));
            }
        }
    }
}

pub fn render_eval_attr(out: &mut String, mapped: &str, lower: &str, val: &Json) {
    if BOOL_ATTRS.contains(&lower) {
        if json_is_truthy(val) {
            out.push(' ');
            out.push_str(mapped);
        }
        return;
    }
    if lower == "style" {
        if let Json::Object(map) = val {
            let css: Vec<String> = map
                .iter()
                .filter(|(_, v)| !v.is_null() && !matches!(v, Json::Bool(false)))
                .map(|(k, v)| format!("{}:{}", k, json_to_display(v)))
                .collect();
            if !css.is_empty() {
                out.push_str(" style=\"");
                escape_attr_into(out, &css.join(";"));
                out.push('"');
            }
            return;
        }
    }
    if lower == "class" {
        let cls = match val {
            Json::Object(map) => map
                .iter()
                .filter(|(_, v)| json_is_truthy(v))
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>()
                .join(" "),
            Json::Array(arr) => arr
                .iter()
                .filter(|v| json_is_truthy(v))
                .map(json_to_display)
                .collect::<Vec<_>>()
                .join(" "),
            _ => json_to_display(val),
        };
        if !cls.is_empty() {
            out.push_str(" class=\"");
            escape_attr_into(out, &cls);
            out.push('"');
        }
        return;
    }
    if val.is_null() || matches!(val, Json::Bool(false)) {
        return;
    }
    let s = json_to_display(val);
    let effective = if URL_ATTRS.contains(&lower) {
        safe_url(&s, lower)
    } else {
        s
    };
    out.push(' ');
    out.push_str(mapped);
    out.push_str("=\"");
    escape_attr_into(out, &effective);
    out.push('"');
}

fn num_to_json(n: f64) -> Json {
    if n.fract() == 0.0 && n.abs() < 9e15 {
        Json::Int(n as i64)
    } else {
        Json::Float(n)
    }
}

fn json_eq(a: &Json, b: &Json) -> bool {
    match (a, b) {
        (Json::Null, Json::Null) => true,
        (Json::Bool(x), Json::Bool(y)) => x == y,
        (Json::Int(x), Json::Int(y)) => x == y,
        (Json::Float(x), Json::Float(y)) => (x - y).abs() < 1e-9,
        (Json::Int(x), Json::Float(y)) | (Json::Float(y), Json::Int(x)) => (*x as f64 - y).abs() < 1e-9,
        (Json::Str(x), Json::Str(y)) => x == y,
        (Json::Str(s), Json::Int(n)) | (Json::Int(n), Json::Str(s)) => s.parse::<i64>().ok() == Some(*n),
        _ => false,
    }
}

fn json_cmp(a: &Json, b: &Json) -> i32 {
    if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
        return if x < y { -1 } else if x > y { 1 } else { 0 };
    }
    let sa = json_to_display(a);
    let sb = json_to_display(b);
    sa.cmp(&sb) as i32
}

fn strip_outer_parens(mut s: &str) -> &str {
    loop {
        if s.starts_with('(') && s.ends_with(')') && find_matching_paren(s, 1) + 1 == s.len() {
            s = s[1..s.len() - 1].trim();
        } else {
            return s;
        }
    }
}

fn is_single_quoted_literal(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let q = bytes[0];
    let mut i = 1;
    while i < bytes.len() - 1 {
        if bytes[i] == b'\\' {
            i += 2;
            continue;
        }
        if bytes[i] == q {
            return false;
        }
        i += 1;
    }
    i == bytes.len() - 1 && bytes[i] == q
}

fn is_single_bracket_expr(s: &str) -> bool {
    let start = if s.starts_with("vec![") { 5 } else { 1 };
    find_matching_bracket(s, start) + 1 == s.len()
}

fn unescape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\'') => out.push('\''),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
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

fn split_top_level_ternary(s: &str) -> Option<(&str, &str, &str)> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut q_pos = None;
    let mut nested_q = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(s, i) {
            let mut p = JsxParser::new(s, i);
            if p.parse_element().is_ok() {
                i = p.pos;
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
            b'?' if paren == 0 && bracket == 0 && brace == 0 => {
                if i + 1 < bytes.len() && bytes[i + 1] == b'?' {
                    i += 2;
                    continue;
                }
                if q_pos.is_none() {
                    q_pos = Some(i);
                } else {
                    nested_q += 1;
                }
            }
            b':' if paren == 0 && bracket == 0 && brace == 0 && q_pos.is_some() => {
                if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                    i += 2;
                    continue;
                }
                if nested_q == 0 {
                    let qp = q_pos.unwrap();
                    return Some((&s[..qp], &s[qp + 1..i], &s[i + 1..]));
                }
                nested_q -= 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_binop<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let ob = op.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut i = 0;
    while i + ob.len() <= bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(s, i) {
            let mut p = JsxParser::new(s, i);
            if p.parse_element().is_ok() {
                i = p.pos;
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
            _ => {}
        }
        if paren == 0 && bracket == 0 && brace == 0 && i > 0 && bytes[i..].starts_with(ob) {
            // Avoid matching `==` inside `===`, or `<` inside `<=`, or `>` inside `>=`/`=>`
            let prev = bytes[i - 1];
            let next = bytes.get(i + ob.len()).copied().unwrap_or(0);
            let conflict = match op {
                "==" => prev == b'=' || prev == b'!' || next == b'=',
                "!=" => next == b'=',
                "<" => next == b'=',
                ">" => prev == b'=' || next == b'=',
                "||" => false,
                _ => false,
            };
            if !conflict {
                return Some((&s[..i], &s[i + ob.len()..]));
            }
        }
        i += 1;
    }
    None
}

fn split_top_level_addsub(s: &str) -> Option<(&str, char, &str)> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut last: Option<(usize, char)> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(s, i) {
            let mut p = JsxParser::new(s, i);
            if p.parse_element().is_ok() {
                i = p.pos;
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
            b'+' | b'-' if paren == 0 && bracket == 0 && brace == 0 && i > 0 => {
                // Skip unary +/- after operator
                let prev = s[..i].trim_end().as_bytes().last().copied().unwrap_or(0);
                if !matches!(prev, b'+' | b'-' | b'*' | b'/' | b'%' | b'(' | b'[' | b',' | b'=' | b'?' | b':' | b'&' | b'|' | b'!') {
                    last = Some((i, b as char));
                }
            }
            _ => {}
        }
        i += 1;
    }
    last.map(|(idx, op)| (&s[..idx], op, &s[idx + 1..]))
}

fn split_top_level_muldiv(s: &str) -> Option<(&str, char, &str)> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut brace = 0usize;
    let mut last: Option<(usize, char)> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(s, i) {
            let mut p = JsxParser::new(s, i);
            if p.parse_element().is_ok() {
                i = p.pos;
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
            b'*' | b'/' | b'%' if paren == 0 && bracket == 0 && brace == 0 && i > 0 => {
                last = Some((i, b as char));
            }
            _ => {}
        }
        i += 1;
    }
    last.map(|(idx, op)| (&s[..idx], op, &s[idx + 1..]))
}

fn split_free_call(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'(' {
        return None;
    }
    let close = find_matching_paren(s, i + 1);
    if close + 1 != bytes.len() {
        return None;
    }
    Some((&s[..i], &s[i + 1..close]))
}

fn find_top_level_colon(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if bytes[i] == b':' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn find_top_level_open_brace(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut bracket = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        match bytes[i] {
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

fn parse_closure_args_and_body(s: &str) -> (Vec<String>, &str) {
    if let Some(rest) = s.strip_prefix("||") {
        return (Vec::new(), rest.trim());
    }
    if let Some(rest) = s.strip_prefix('|') {
        if let Some(end) = rest.find('|') {
            let params: Vec<String> = rest[..end]
                .split(',')
                .map(|p| p.trim().split(':').next().unwrap_or("").trim().to_string())
                .filter(|p| !p.is_empty())
                .collect();
            return (params, rest[end + 1..].trim());
        }
    }
    if let Some(arrow) = s.find("=>") {
        let head = s[..arrow].trim().trim_start_matches('(').trim_end_matches(')');
        let params: Vec<String> = head
            .split(',')
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect();
        return (params, s[arrow + 2..].trim());
    }
    (Vec::new(), s)
}
