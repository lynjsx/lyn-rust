//! Full `.lynrs` (JSX-in-Rust) File Compiler and live SSR renderer.
//!
//! Compiles a `.lynrs` source file into:
//! 1. Idiomatic Rust SSR code (`rs_code`) using `lyn::core::Node` with `Island` wrappers
//! 2. Real fine-grained reactive browser JS (`js_code`) matching `runtime/lyn.js` + `blocks.js` +
//!    `context.js` + `call.js` + `live.js` + `server.js` — **0 bytes** for static components!
//! 3. Source Map v3 (`source_map`, disabled in production per H-02)
//! 4. Discovered metadata: Components, Server RPCs, Routes, Admin items, Granular RBAC Permission Objects,
//!    Microservices, FeatureFlags, tree-shaken Rust stdlib helpers, and exact `file:line:col` Diagnostics.

use std::collections::{BTreeMap, BTreeSet};

use crate::compiler::directives::{parse_leading_block, FunctionDirectives};
use crate::compiler::expr_lower::{
    find_matching_brace as lower_find_brace, find_matching_paren as lower_find_paren,
    is_closure_expr, lower_handler, lower_local_helper_fn, lower_value_expr,
    lower_value_expr_with_locals, split_top_level_args, LowerCtx,
};
use crate::compiler::jsx_parser::{
    loc_at, looks_like_jsx_start, Diagnostic, DiagnosticSeverity, JsxAttr, JsxAttrValue, JsxChild,
    JsxElement, JsxParser,
};
use crate::compiler::source_map::SourceMap;
use crate::compiler::ssr_eval::{render_eval_attr, SsrEvalCtx};
use crate::core::{escape_attr_into, escape_html_into, safe_url, URL_ATTRS, VOID_ELEMENTS};
use crate::json::Json;
use crate::runtime::FeatureFlags;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StateKind {
    State,
    Context,
    Live,
    LiveChannel,
    Call,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateVar {
    pub name: String,
    pub kind: StateKind,
    pub init_expr: String,
    pub channel_or_key: Option<String>,
    pub call_vars: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSpecMeta {
    pub data_var: Option<String>,
    pub status_var: Option<String>,
    pub error_var: Option<String>,
    pub loading_var: Option<String>,
    pub run_var: Option<String>,
    pub progress_var: Option<String>,
    pub target_expr: String,
    pub method_expr: Option<String>,
    pub lazy: bool,
    pub is_fn: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    pub name: String,
    pub expr: String,
    pub is_closure: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageEffectMeta {
    pub kind: String, // "title" | "head"
    pub expr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPermission {
    pub key: String,
    pub label: Option<String>,
    pub group: Option<String>,
    pub description: Option<String>,
    pub source_file: String,
    pub source_kind: String, // "jsx", "directive", "call"
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamMeta {
    pub name: String,
    pub ty: String,
}

#[derive(Debug, Clone)]
pub struct FunctionMeta {
    pub name: String,
    pub is_pub: bool,
    pub is_component: bool,
    pub is_interactive: bool,
    pub has_upload_param: bool,
    pub params: Vec<ParamMeta>,
    pub params_raw: String,
    pub return_type: String,
    pub line: usize,
    pub directives: FunctionDirectives,
    pub states: Vec<StateVar>,
    pub calls: Vec<CallSpecMeta>,
    pub derived: Vec<LocalBinding>,
    pub local_handlers: Vec<LocalBinding>,
    pub page_effects: Vec<PageEffectMeta>,
    pub called_rpcs: Vec<String>,
    pub root_jsx: Option<JsxElement>,
}

#[derive(Debug, Clone)]
pub struct CompiledFile {
    pub source_path: String,
    pub rs_code: String,
    pub js_code: String,
    pub source_map: SourceMap,
    pub functions: Vec<FunctionMeta>,
    pub permissions: Vec<DiscoveredPermission>,
    pub diagnostics: Vec<Diagnostic>,
    pub used_helpers: Vec<String>,
    pub server_rpcs: Vec<String>,
    pub features: FeatureFlags,
}

impl CompiledFile {
    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error)
    }

    pub fn is_static_only(&self) -> bool {
        self.js_code.trim().is_empty()
    }

    pub fn component_names(&self) -> Vec<&str> {
        self.functions
            .iter()
            .filter(|f| f.is_component)
            .map(|f| f.name.as_str())
            .collect()
    }

    pub fn find_component(&self, name: &str) -> Option<&FunctionMeta> {
        self.functions
            .iter()
            .find(|f| f.is_component && f.name == name)
    }

    pub fn primary_component(&self) -> Option<&FunctionMeta> {
        self.functions.iter().find(|f| f.is_component)
    }

    fn record_permission(&mut self, perm: DiscoveredPermission) {
        if perm.key.is_empty() {
            return;
        }
        if let Some(existing) = self.permissions.iter_mut().find(|p| p.key == perm.key) {
            if existing.label.is_none() && perm.label.is_some() {
                existing.label = perm.label;
            }
            if existing.group.is_none() && perm.group.is_some() {
                existing.group = perm.group;
            }
            if existing.description.is_none() && perm.description.is_some() {
                existing.description = perm.description;
            }
        } else {
            self.permissions.push(perm);
        }
    }
}

struct IslandBindings {
    next_el_id: usize,
    next_text_id: usize,
    next_block_id: usize,
    events: Vec<(usize, String, String)>,        // (el_id, dom_event, js_fn)
    texts: Vec<(usize, String, bool)>,           // (slot_id, js_expr, uses_derived)
    attrs: Vec<(usize, String, String, bool)>,   // (el_id, attr_name, js_expr, uses_derived)
    blocks: Vec<(usize, String, bool)>,          // (block_id, js_expr, uses_derived)
    page_effects: Vec<(String, String, bool)>,   // (kind, js_expr, uses_derived)
    derived_js: Vec<(String, String)>,           // (name, js_expr)
    local_handlers_js: Vec<(String, String)>,    // (name, js_fn)
    calls_js: Vec<String>,                       // call.js spec entries
    uses_nav: bool,
}

impl IslandBindings {
    fn new() -> Self {
        Self {
            next_el_id: 0,
            next_text_id: 0,
            next_block_id: 0,
            events: Vec::new(),
            texts: Vec::new(),
            attrs: Vec::new(),
            blocks: Vec::new(),
            page_effects: Vec::new(),
            derived_js: Vec::new(),
            local_handlers_js: Vec::new(),
            calls_js: Vec::new(),
            uses_nav: false,
        }
    }

    fn has_any(&self) -> bool {
        !self.events.is_empty()
            || !self.texts.is_empty()
            || !self.attrs.is_empty()
            || !self.blocks.is_empty()
            || !self.page_effects.is_empty()
            || !self.calls_js.is_empty()
    }
}

struct FnSpan {
    meta_idx: usize,
    body_start: usize,
    body_end: usize,
}

/// Scans top-level non-component function names in a `.lynrs` source file (used for cross-file RPC discovery).
pub fn scan_server_fn_names(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let mut scan = pos;
        while scan < bytes.len() && matches!(bytes[scan], b' ' | b'\t' | b'\r' | b'\n') {
            scan += 1;
        }
        if scan >= bytes.len() {
            break;
        }
        if scan + 1 < bytes.len() && bytes[scan] == b'/' && bytes[scan + 1] == b'/' {
            while scan < bytes.len() && bytes[scan] != b'\n' {
                scan += 1;
            }
            pos = scan;
            continue;
        }
        if scan + 1 < bytes.len() && bytes[scan] == b'#' && bytes[scan + 1] == b'[' {
            while scan < bytes.len() && bytes[scan] != b'\n' {
                scan += 1;
            }
            pos = scan;
            continue;
        }
        let (matched, _, after_fn) = match_fn_header(source, scan);
        if matched {
            let mut p = after_fn;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let nstart = p;
            while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
                p += 1;
            }
            let fn_name = &source[nstart..p];
            while p < bytes.len() && bytes[p] != b'{' {
                p += 1;
            }
            let ret_slice = &source[nstart..p];
            let body_end = if p < bytes.len() && bytes[p] == b'{' {
                find_matching_brace(source, p)
            } else {
                p
            };
            let is_comp = ret_slice.contains("-> Node")
                || ret_slice.contains("-> lyn::core::Node")
                || fn_name
                    .as_bytes()
                    .first()
                    .map(|b| b.is_ascii_uppercase())
                    .unwrap_or(false);
            if !is_comp && !fn_name.is_empty() {
                out.push(fn_name.to_string());
            }
            pos = if body_end > scan { body_end } else { scan + 1 };
            continue;
        }
        while scan < bytes.len() && bytes[scan] != b'\n' {
            scan += 1;
        }
        pos = if scan < bytes.len() { scan + 1 } else { bytes.len() };
    }
    out
}

pub fn compile_source(source: &str, path: &str) -> CompiledFile {
    let empty = BTreeSet::new();
    compile_source_with_externals(source, path, &empty)
}

pub fn compile_source_with_externals(
    source: &str,
    path: &str,
    external_server_fns: &BTreeSet<String>,
) -> CompiledFile {
    let mut compiled = CompiledFile {
        source_path: path.to_string(),
        rs_code: String::new(),
        js_code: String::new(),
        source_map: SourceMap::new(format!("{}.js", path), path),
        functions: Vec::new(),
        permissions: Vec::new(),
        diagnostics: Vec::new(),
        used_helpers: Vec::new(),
        server_rpcs: Vec::new(),
        features: FeatureFlags::default(),
    };

    let mut all_server_fns: BTreeSet<String> = external_server_fns.clone();
    let mut fn_spans: Vec<FnSpan> = Vec::new();
    let mut helper_set: BTreeSet<String> = BTreeSet::new();
    let mut rpc_set: BTreeSet<String> = BTreeSet::new();

    // Pass 1: Scan top-level functions, Rust attributes `#[...]`, and `//lyn:` / `/// @` directives
    let bytes = source.as_bytes();
    let mut pos = 0usize;
    while pos < bytes.len() {
        let mut leading_lines: Vec<&str> = Vec::new();
        let mut scan = pos;

        while scan < bytes.len() {
            while scan < bytes.len() && matches!(bytes[scan], b' ' | b'\t' | b'\r') {
                scan += 1;
            }
            if scan < bytes.len() && bytes[scan] == b'\n' {
                leading_lines.clear();
                scan += 1;
                continue;
            }
            if scan + 1 < bytes.len() && bytes[scan] == b'/' && bytes[scan + 1] == b'/' {
                let lstart = scan;
                while scan < bytes.len() && bytes[scan] != b'\n' {
                    scan += 1;
                }
                leading_lines.push(&source[lstart..scan]);
                if scan < bytes.len() {
                    scan += 1;
                }
                continue;
            }
            if scan + 1 < bytes.len() && bytes[scan] == b'#' && bytes[scan + 1] == b'[' {
                let lstart = scan;
                let mut depth = 0usize;
                while scan < bytes.len() {
                    if bytes[scan] == b'[' {
                        depth += 1;
                    } else if bytes[scan] == b']' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            scan += 1;
                            break;
                        }
                    }
                    scan += 1;
                }
                leading_lines.push(&source[lstart..scan]);
                while scan < bytes.len() && bytes[scan] != b'\n' {
                    scan += 1;
                }
                if scan < bytes.len() {
                    scan += 1;
                }
                continue;
            }
            break;
        }

        if scan >= bytes.len() {
            break;
        }

        let (matched, is_pub, after_fn) = match_fn_header(source, scan);
        if matched {
            let fn_loc = loc_at(source, scan);
            let mut p = after_fn;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            let nstart = p;
            while p < bytes.len() && (bytes[p].is_ascii_alphanumeric() || bytes[p] == b'_') {
                p += 1;
            }
            let fn_name = source[nstart..p].to_string();

            // Skip optional generic params `<...>`
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if p < bytes.len() && bytes[p] == b'<' {
                let mut gdepth = 0usize;
                while p < bytes.len() {
                    if bytes[p] == b'<' {
                        gdepth += 1;
                    } else if bytes[p] == b'>' {
                        gdepth = gdepth.saturating_sub(1);
                        if gdepth == 0 {
                            p += 1;
                            break;
                        }
                    }
                    p += 1;
                }
            }

            // Parameter list `(...)`
            while p < bytes.len() && bytes[p] != b'(' && bytes[p] != b'{' {
                p += 1;
            }
            let mut params_raw = String::new();
            if p < bytes.len() && bytes[p] == b'(' {
                let popen = p + 1;
                let mut depth = 1usize;
                p += 1;
                while p < bytes.len() && depth > 0 {
                    if bytes[p] == b'(' {
                        depth += 1;
                    } else if bytes[p] == b')' {
                        depth -= 1;
                    }
                    p += 1;
                }
                if p > popen {
                    params_raw = source[popen..p - 1].trim().to_string();
                }
            }

            // Return type up to `{`
            let ret_start = p;
            while p < bytes.len() && bytes[p] != b'{' {
                p += 1;
            }
            let ret_type = source[ret_start..p]
                .trim()
                .strip_prefix("->")
                .map(str::trim)
                .unwrap_or("")
                .to_string();

            let body_start = p;
            let body_end = if p < bytes.len() && bytes[p] == b'{' {
                find_matching_brace(source, p)
            } else {
                p
            };

            let directives = parse_leading_block(&leading_lines);
            let returns_node = ret_type.contains("Node");
            let is_capitalized = fn_name
                .as_bytes()
                .first()
                .map(|b| b.is_ascii_uppercase())
                .unwrap_or(false);
            let is_comp = returns_node || (is_capitalized && ret_type.is_empty());

            // Check reserved component names (LYNRS007)
            if is_comp
                && matches!(
                    fn_name.as_str(),
                    "Fn" | "Match" | "Loop" | "Struct" | "Enum" | "Impl" | "Self"
                )
            {
                compiled.diagnostics.push(Diagnostic {
                    file: path.to_string(),
                    line: fn_loc.line,
                    col: fn_loc.col,
                    severity: DiagnosticSeverity::Error,
                    code: "LYNRS007".to_string(),
                    message: format!(
                        "Component name '{}' collides with a Rust reserved keyword",
                        fn_name
                    ),
                    hint: Some("Rename the component to avoid Rust keyword conflicts".to_string()),
                });
            }

            let params = parse_params(&params_raw);
            let mut fmeta = FunctionMeta {
                name: fn_name.clone(),
                is_pub,
                is_component: is_comp,
                is_interactive: false,
                has_upload_param: params_raw.contains("UploadedFile"),
                params,
                params_raw,
                return_type: ret_type,
                line: fn_loc.line,
                directives,
                states: Vec::new(),
                calls: Vec::new(),
                derived: Vec::new(),
                local_handlers: Vec::new(),
                page_effects: Vec::new(),
                called_rpcs: Vec::new(),
                root_jsx: None,
            };

            for pd in &fmeta.directives.permissions {
                compiled.record_permission(DiscoveredPermission {
                    key: pd.key.clone(),
                    label: pd.label.clone(),
                    group: pd.group.clone(),
                    description: pd.description.clone(),
                    source_file: path.to_string(),
                    source_kind: "directive".to_string(),
                });
            }

            if body_end > body_start {
                let body_slice = &source[body_start..body_end];
                analyze_fn_body(
                    &mut compiled,
                    &mut fmeta,
                    body_slice,
                    body_start,
                    source,
                    path,
                    &mut helper_set,
                );
            }

            if !is_comp && !fn_name.is_empty() {
                all_server_fns.insert(fn_name);
            }

            let meta_idx = compiled.functions.len();
            compiled.functions.push(fmeta);
            fn_spans.push(FnSpan {
                meta_idx,
                body_start,
                body_end,
            });

            pos = if body_end > scan { body_end } else { scan + 1 };
            continue;
        }

        while scan < bytes.len() && bytes[scan] != b'\n' {
            scan += 1;
        }
        pos = if scan < bytes.len() { scan + 1 } else { bytes.len() };
    }

    // Pass 2: Transform JSX expressions into Rust SSR code & emit real `lyn.js` island definitions
    let mut rs_out = String::with_capacity(source.len() + 256);
    let mut js_out = String::new();
    rs_out.push_str(&format!("// Auto-generated by lynrs compiler from {}\n", path));

    let mut cursor = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }

        if bytes[i] == b'<' && looks_like_jsx_start(source, i) {
            let mut parser = JsxParser::new(source, i);
            match parser.parse_element() {
                Err(err) => {
                    compiled.diagnostics.push(Diagnostic {
                        file: path.to_string(),
                        line: err.loc.line,
                        col: err.loc.col,
                        severity: DiagnosticSeverity::Error,
                        code: "LYNRS001".to_string(),
                        message: err.message,
                        hint: None,
                    });
                    i += 1;
                    continue;
                }
                Ok(elem) => {
                    let enclosing_idx = fn_spans
                        .iter()
                        .find(|sp| i >= sp.body_start && i < sp.body_end)
                        .map(|sp| sp.meta_idx);

                    rs_out.push_str(&source[cursor..i]);

                    let (state_set, prop_set, derived_set, call_runners, derived_defs, handler_defs, call_defs, page_defs) =
                        if let Some(idx) = enclosing_idx {
                            let f = &compiled.functions[idx];
                            let ss: BTreeSet<String> = f.states.iter().map(|s| s.name.clone()).collect();
                            let ps: BTreeSet<String> = f.params.iter().map(|p| p.name.clone()).collect();
                            let ds: BTreeSet<String> = f.derived.iter().map(|d| d.name.clone()).collect();
                            let mut cr: BTreeMap<String, usize> = BTreeMap::new();
                            for (cidx, c) in f.calls.iter().enumerate() {
                                if let Some(rv) = &c.run_var {
                                    cr.insert(rv.clone(), cidx);
                                }
                            }
                            (
                                ss,
                                ps,
                                ds,
                                cr,
                                f.derived.clone(),
                                f.local_handlers.clone(),
                                f.calls.clone(),
                                f.page_effects.clone(),
                            )
                        } else {
                            (
                                BTreeSet::new(),
                                BTreeSet::new(),
                                BTreeSet::new(),
                                BTreeMap::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                                Vec::new(),
                            )
                        };

                    let mut bindings = IslandBindings::new();
                    let mut called_rpcs_local = BTreeSet::new();

                    // Pre-determine async flags for local handlers (fixpoint 2 passes)
                    let mut handler_async_map: BTreeMap<String, bool> = BTreeMap::new();
                    for h in &handler_defs {
                        handler_async_map.insert(h.name.clone(), false);
                    }
                    for _pass in 0..2 {
                        for h in &handler_defs {
                            let mut dummy_helpers = BTreeSet::new();
                            let mut dummy_rpcs = BTreeSet::new();
                            let mut dummy_nav = false;
                            let mut dummy_der = false;
                            let mut dummy_blk = false;
                            let mut lctx = LowerCtx {
                                state_vars: &state_set,
                                prop_vars: &prop_set,
                                derived_vars: &derived_set,
                                server_fns: &all_server_fns,
                                local_handlers: &handler_async_map,
                                call_runners: &call_runners,
                                used_helpers: &mut dummy_helpers,
                                called_rpcs: &mut dummy_rpcs,
                                uses_page_path: &mut dummy_nav,
                                uses_derived: &mut dummy_der,
                                has_blocks: &mut dummy_blk,
                            };
                            let (_, is_async) = lower_local_helper_fn(&h.expr, &mut lctx);
                            if is_async {
                                handler_async_map.insert(h.name.clone(), true);
                            }
                        }
                    }

                    // Lower derived locals (each earlier derived local is already in JS scope directly)
                    let mut seen_derived_locals = BTreeSet::new();
                    for d in &derived_defs {
                        let mut dummy_der = false;
                        let mut has_blk = false;
                        let mut lctx = LowerCtx {
                            state_vars: &state_set,
                            prop_vars: &prop_set,
                            derived_vars: &derived_set,
                            server_fns: &all_server_fns,
                            local_handlers: &handler_async_map,
                            call_runners: &call_runners,
                            used_helpers: &mut helper_set,
                            called_rpcs: &mut called_rpcs_local,
                            uses_page_path: &mut bindings.uses_nav,
                            uses_derived: &mut dummy_der,
                            has_blocks: &mut has_blk,
                        };
                        let js_expr = lower_value_expr_with_locals(&d.expr, &seen_derived_locals, &mut lctx);
                        if has_blk {
                            compiled.features.blocks = true;
                        }
                        bindings.derived_js.push((d.name.clone(), js_expr));
                        seen_derived_locals.insert(d.name.clone());
                    }

                    // Lower local handlers
                    for h in &handler_defs {
                        let mut dummy_der = false;
                        let mut has_blk = false;
                        let mut lctx = LowerCtx {
                            state_vars: &state_set,
                            prop_vars: &prop_set,
                            derived_vars: &derived_set,
                            server_fns: &all_server_fns,
                            local_handlers: &handler_async_map,
                            call_runners: &call_runners,
                            used_helpers: &mut helper_set,
                            called_rpcs: &mut called_rpcs_local,
                            uses_page_path: &mut bindings.uses_nav,
                            uses_derived: &mut dummy_der,
                            has_blocks: &mut has_blk,
                        };
                        let (fn_js, _) = lower_local_helper_fn(&h.expr, &mut lctx);
                        if has_blk {
                            compiled.features.blocks = true;
                        }
                        bindings.local_handlers_js.push((h.name.clone(), fn_js));
                    }

                    // Lower `call(...)` specs
                    for c in &call_defs {
                        let mut uses_der = false;
                        let mut has_blk = false;
                        let mut lctx = LowerCtx {
                            state_vars: &state_set,
                            prop_vars: &prop_set,
                            derived_vars: &derived_set,
                            server_fns: &all_server_fns,
                            local_handlers: &handler_async_map,
                            call_runners: &call_runners,
                            used_helpers: &mut helper_set,
                            called_rpcs: &mut called_rpcs_local,
                            uses_page_path: &mut bindings.uses_nav,
                            uses_derived: &mut uses_der,
                            has_blocks: &mut has_blk,
                        };
                        let mut vars_parts = Vec::new();
                        if let Some(v) = &c.data_var {
                            vars_parts.push(format!("data: {:?}", v));
                        }
                        if let Some(v) = &c.status_var {
                            vars_parts.push(format!("status: {:?}", v));
                        }
                        if let Some(v) = &c.error_var {
                            vars_parts.push(format!("error: {:?}", v));
                        }
                        if let Some(v) = &c.loading_var {
                            vars_parts.push(format!("loading: {:?}", v));
                        }
                        if let Some(v) = &c.progress_var {
                            vars_parts.push(format!("progress: {:?}", v));
                        }
                        let mut spec_fields = vec![format!("vars: {{ {} }}", vars_parts.join(", "))];
                        if c.is_fn {
                            let (fn_js, _) = lower_local_helper_fn(&c.target_expr, &mut lctx);
                            spec_fields.push(format!("fn: {}", fn_js));
                        } else {
                            let url_js = lower_value_expr(&c.target_expr, &mut lctx);
                            let pre = if *lctx.uses_derived { "const __d = __derived(__s, __p); " } else { "" };
                            spec_fields.push(format!("url: (__s, __p) => {{ {}return ({}); }}", pre, url_js));
                            if let Some(m) = &c.method_expr {
                                let m_js = lower_value_expr(m, &mut lctx);
                                spec_fields.push(format!("method: (__s, __p) => ({})", m_js));
                            }
                        }
                        if c.lazy {
                            spec_fields.push("lazy: true".to_string());
                        }
                        bindings.calls_js.push(format!("{{ {} }}", spec_fields.join(", ")));
                    }

                    // Lower reactive `Page::title` / `Page::head` effects
                    for pe in &page_defs {
                        if expr_references_any(&pe.expr, &state_set)
                            || expr_references_any(&pe.expr, &derived_set)
                        {
                            let mut uses_der = false;
                            let mut has_blk = false;
                            let mut lctx = LowerCtx {
                                state_vars: &state_set,
                                prop_vars: &prop_set,
                                derived_vars: &derived_set,
                                server_fns: &all_server_fns,
                                local_handlers: &handler_async_map,
                                call_runners: &call_runners,
                                used_helpers: &mut helper_set,
                                called_rpcs: &mut called_rpcs_local,
                                uses_page_path: &mut bindings.uses_nav,
                                uses_derived: &mut uses_der,
                                has_blocks: &mut has_blk,
                            };
                            let expr_js = lower_value_expr(&pe.expr, &mut lctx);
                            bindings.page_effects.push((pe.kind.clone(), expr_js, uses_der));
                        }
                    }

                    // Inspect JSX tree & collect events, texts, attrs, blocks
                    inspect_and_collect_bindings(
                        &elem,
                        &mut compiled,
                        &state_set,
                        &prop_set,
                        &derived_set,
                        &all_server_fns,
                        &handler_async_map,
                        &call_runners,
                        &mut helper_set,
                        &mut called_rpcs_local,
                        &mut bindings,
                    );

                    for rpc in &called_rpcs_local {
                        rpc_set.insert(rpc.clone());
                        compiled.features.server = true;
                    }

                    let mut is_interactive = false;
                    if let Some(idx) = enclosing_idx {
                        let f = &mut compiled.functions[idx];
                        for rpc in &called_rpcs_local {
                            if !f.called_rpcs.contains(rpc) {
                                f.called_rpcs.push(rpc.clone());
                            }
                        }
                        if bindings.has_any() || !f.states.is_empty() || !f.calls.is_empty() {
                            f.is_interactive = true;
                        }
                        is_interactive = f.is_interactive;
                        if f.root_jsx.is_none() {
                            f.root_jsx = Some(elem.clone());
                        }
                    }

                    // Emit Rust SSR Node builder code
                    let mut el_counter = 0usize;
                    let mut text_counter = 0usize;
                    emit_rs_node(
                        &mut rs_out,
                        &elem,
                        is_interactive,
                        &state_set,
                        &derived_set,
                        &mut el_counter,
                        &mut text_counter,
                    );

                    // Emit fine-grained `lyn.js` registration ONLY for interactive components (0 bytes when static!)
                    if let Some(idx) = enclosing_idx {
                        let f = &compiled.functions[idx];
                        if f.is_interactive {
                            let gen_line = js_out.lines().count();
                            compiled.source_map.add(
                                gen_line,
                                0,
                                elem.start_loc.line.saturating_sub(1),
                                elem.start_loc.col.saturating_sub(1),
                            );
                            emit_island_js(&mut js_out, f, &bindings);
                        }
                    }

                    cursor = elem.end_offset;
                    i = elem.end_offset;
                    continue;
                }
            }
        }
        i += 1;
    }

    if cursor < bytes.len() {
        rs_out.push_str(&source[cursor..]);
    }

    compiled.rs_code = rs_out;
    compiled.js_code = js_out;
    compiled.used_helpers = helper_set.into_iter().collect();
    compiled.server_rpcs = rpc_set.into_iter().collect();
    compiled
}

fn match_fn_header(source: &str, pos: usize) -> (bool, bool, usize) {
    let bytes = &source.as_bytes()[pos..];
    if bytes.starts_with(b"pub async fn ") {
        return (true, true, pos + 13);
    }
    if bytes.starts_with(b"pub fn ") {
        return (true, true, pos + 7);
    }
    if bytes.starts_with(b"async fn ") {
        return (true, false, pos + 9);
    }
    if bytes.starts_with(b"fn ") {
        return (true, false, pos + 3);
    }
    (false, false, pos)
}

fn parse_params(raw: &str) -> Vec<ParamMeta> {
    if raw.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    let bytes = raw.as_bytes();
    for i in 0..=bytes.len() {
        let split = if i == bytes.len() {
            true
        } else {
            match bytes[i] {
                b'<' | b'(' | b'[' => {
                    depth += 1;
                    false
                }
                b'>' | b')' | b']' => {
                    depth = depth.saturating_sub(1);
                    false
                }
                b',' if depth == 0 => true,
                _ => false,
            }
        };
        if split {
            let piece = raw[start..i].trim();
            if let Some(colon) = piece.find(':') {
                let name = piece[..colon].trim().trim_start_matches("mut ").trim().to_string();
                let ty = piece[colon + 1..].trim().to_string();
                if !name.is_empty() && name != "self" && name != "&self" && name != "&mut self" {
                    out.push(ParamMeta { name, ty });
                }
            }
            start = i + 1;
        }
    }
    out
}

fn analyze_fn_body(
    compiled: &mut CompiledFile,
    fmeta: &mut FunctionMeta,
    body: &str,
    body_offset: usize,
    full_source: &str,
    path: &str,
    helper_set: &mut BTreeSet<String>,
) {
    // 1. Scan entire body for `is_allowed(...)` permissions & nested reactive hooks (LYNRS003)
    let bytes = body.as_bytes();
    let mut depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'{' {
            depth += 1;
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
        }

        for needle in ["is_allowed(", "isAllowed("] {
            if match_call_prefix(body, i, needle) {
                let arg_start = i + needle.len();
                if let Some(perm_key) = extract_first_string_arg(&body[arg_start..]) {
                    compiled.record_permission(DiscoveredPermission {
                        key: perm_key,
                        label: None,
                        group: None,
                        description: None,
                        source_file: path.to_string(),
                        source_kind: "call".to_string(),
                    });
                    helper_set.insert("is_allowed".to_string());
                }
            }
        }

        // Check nested hooks (`depth > 1`) for LYNRS003
        if fmeta.is_component && depth > 1 {
            for needle in [
                "lyn::state(",
                "state(",
                "lyn::context(",
                "context(",
                "lyn::live(",
                "live(",
                "lyn::live_channel(",
                "live_channel(",
                "lyn::call(",
                "call(",
            ] {
                if match_call_prefix(body, i, needle) && find_assigned_binding(body, i).is_some() {
                    let loc = loc_at(full_source, body_offset + i);
                    compiled.diagnostics.push(Diagnostic {
                        file: path.to_string(),
                        line: loc.line,
                        col: loc.col,
                        severity: DiagnosticSeverity::Error,
                        code: "LYNRS003".to_string(),
                        message: "Reactive declarations (state/context/live/call) must be at the top level of a component".to_string(),
                        hint: Some("Move this declaration outside of if/for/while/match blocks to the top of the component".to_string()),
                    });
                    break;
                }
            }
        }

        i += 1;
    }

    if !fmeta.is_component || body.len() < 2 {
        return;
    }

    // 2. Parse top-level statements inside the component body before `return (`
    let inner = &body[1..body.len() - 1];
    for raw_stmt in split_top_level_statements(inner) {
        let stmt = strip_leading_comments(raw_stmt).trim();
        if stmt.is_empty() || stmt.starts_with("return ") || stmt.starts_with("return(") {
            break;
        }

        // `Page::title(...)` / `Page::head(...)`
        if let Some(rest) = stmt.strip_prefix("Page::title(").and_then(|s| s.strip_suffix(')')) {
            fmeta.page_effects.push(PageEffectMeta {
                kind: "title".to_string(),
                expr: rest.trim().to_string(),
            });
            continue;
        }
        if let Some(rest) = stmt.strip_prefix("Page::head(").and_then(|s| s.strip_suffix(')')) {
            fmeta.page_effects.push(PageEffectMeta {
                kind: "head".to_string(),
                expr: rest.trim().to_string(),
            });
            continue;
        }

        // `let [mut] <lhs> = <rhs>`
        let Some(after_let) = stmt.strip_prefix("let ") else {
            continue;
        };
        let Some((lhs_raw, rhs_raw)) = split_let_assignment(after_let) else {
            continue;
        };
        let lhs = lhs_raw.trim().trim_start_matches("mut ").trim();
        let rhs = rhs_raw.trim();

        // Check reactive hooks
        if let Some(args) = strip_hook_call(rhs, &["lyn::state(", "state("]) {
            let name = clean_var_name(lhs);
            if !name.is_empty() {
                fmeta.states.push(StateVar {
                    name,
                    kind: StateKind::State,
                    init_expr: args.to_string(),
                    channel_or_key: None,
                    call_vars: Vec::new(),
                });
                fmeta.is_interactive = true;
            }
            continue;
        }

        if let Some(args) = strip_hook_call(rhs, &["lyn::context(", "context("]) {
            let name = clean_var_name(lhs);
            let parts = split_top_level_args(args);
            let key = parts.first().and_then(|a| extract_first_string_arg(a));
            let def_expr = parts.get(1).map(|s| s.trim().to_string()).unwrap_or_else(|| "null".to_string());
            if !name.is_empty() {
                fmeta.states.push(StateVar {
                    name,
                    kind: StateKind::Context,
                    init_expr: def_expr,
                    channel_or_key: key,
                    call_vars: Vec::new(),
                });
                fmeta.is_interactive = true;
                compiled.features.context = true;
            }
            continue;
        }

        if let Some(args) = strip_hook_call(rhs, &["lyn::live_channel(", "live_channel(", "lyn::live(", "live("]) {
            let name = clean_var_name(lhs);
            let parts = split_top_level_args(args);
            let (ch_key, init_expr) = if parts.len() >= 2 {
                (extract_first_string_arg(parts[0]), parts[1].trim().to_string())
            } else {
                (None, args.to_string())
            };
            let kind = if rhs.contains("live_channel(") {
                StateKind::LiveChannel
            } else {
                StateKind::Live
            };
            if !name.is_empty() {
                fmeta.states.push(StateVar {
                    name,
                    kind,
                    init_expr,
                    channel_or_key: ch_key,
                    call_vars: Vec::new(),
                });
                fmeta.is_interactive = true;
                compiled.features.live = true;
                compiled.features.server = true;
            }
            continue;
        }

        if let Some(args) = strip_hook_call(rhs, &["lyn::call(", "call("]) {
            let vars = parse_tuple_or_single_vars(lhs);
            let spec = parse_call_spec(&vars, args);
            let mut register_state = |opt_name: &Option<String>, init: &str, kind: StateKind| {
                if let Some(v) = opt_name {
                    fmeta.states.push(StateVar {
                        name: v.clone(),
                        kind,
                        init_expr: init.to_string(),
                        channel_or_key: None,
                        call_vars: vars.clone(),
                    });
                }
            };
            register_state(&spec.data_var, "null", StateKind::Call);
            register_state(&spec.status_var, "\"idle\"", StateKind::State);
            register_state(&spec.error_var, "null", StateKind::State);
            register_state(&spec.loading_var, "false", StateKind::State);
            register_state(&spec.progress_var, "0", StateKind::State);

            fmeta.calls.push(spec);
            fmeta.is_interactive = true;
            compiled.features.call = true;
            continue;
        }

        // Local helper closure or derived local expression
        let name = clean_var_name(lhs);
        if name.is_empty() {
            continue;
        }
        if is_closure_expr(rhs) {
            fmeta.local_handlers.push(LocalBinding {
                name,
                expr: rhs.to_string(),
                is_closure: true,
            });
        } else {
            fmeta.derived.push(LocalBinding {
                name,
                expr: rhs.to_string(),
                is_closure: false,
            });
        }
    }
}

fn parse_tuple_or_single_vars(lhs: &str) -> Vec<String> {
    let t = lhs.trim();
    if t.starts_with('(') && t.ends_with(')') {
        t[1..t.len() - 1]
            .split(',')
            .map(|s| clean_var_name(s))
            .collect()
    } else {
        vec![clean_var_name(t)]
    }
}

fn parse_call_spec(vars: &[String], args: &str) -> CallSpecMeta {
    let slot = |idx: usize| -> Option<String> {
        vars.get(idx)
            .filter(|s| !s.is_empty() && s.as_str() != "_")
            .cloned()
    };
    let parts = split_top_level_args(args);
    let target_expr = parts.first().map(|s| s.trim().to_string()).unwrap_or_default();
    let is_fn = is_closure_expr(&target_expr);
    let mut method_expr: Option<String> = None;
    let mut lazy = false;

    for arg in parts.iter().skip(1) {
        let a = arg.trim();
        if let Some(colon) = a.find(':') {
            let k = a[..colon].trim();
            let v = a[colon + 1..].trim();
            match k {
                "method" => method_expr = Some(v.to_string()),
                "lazy" => lazy = v == "true",
                _ => {}
            }
        } else if a == "true" {
            lazy = true;
        } else if (a.starts_with('"') && a.ends_with('"')) || (a.starts_with('\'') && a.ends_with('\'')) {
            method_expr = Some(a.to_string());
        }
    }

    CallSpecMeta {
        data_var: slot(0),
        status_var: slot(1),
        error_var: slot(2),
        loading_var: slot(3),
        run_var: slot(4),
        progress_var: slot(5),
        target_expr,
        method_expr,
        lazy,
        is_fn,
    }
}

fn strip_hook_call<'a>(rhs: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    for p in prefixes {
        if let Some(rest) = rhs.strip_prefix(p) {
            if let Some(inner) = rest.strip_suffix(')') {
                if lower_find_paren(rhs, p.len()) + 1 == rhs.len() {
                    return Some(inner.trim());
                }
            }
        }
    }
    None
}

fn clean_var_name(lhs: &str) -> String {
    let s = lhs.trim().trim_start_matches("mut ").trim();
    let before_colon = s.split(':').next().unwrap_or(s).trim();
    before_colon.split_whitespace().last().unwrap_or("").to_string()
}

fn split_let_assignment(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut paren = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'=' if paren == 0 && !(i + 1 < bytes.len() && bytes[i + 1] == b'=') => {
                return Some((&s[..i], &s[i + 1..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_statements(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = src.as_bytes();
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
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        match b {
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' => brace += 1,
            b'}' => brace = brace.saturating_sub(1),
            b';' if paren == 0 && bracket == 0 && brace == 0 => {
                out.push(&src[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < src.len() {
        out.push(&src[start..]);
    }
    out
}

fn strip_leading_comments(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with("//") {
            if let Some(nl) = s.find('\n') {
                s = &s[nl + 1..];
                continue;
            }
            return "";
        }
        return s;
    }
}

/// Returns true when a JSX `{expr}` child produces dynamic DOM markup (inline JSX `<...>` or `map`/`map_idx`),
/// so it must bind to `blocks` (`<!--pe:b:N-->...<!--/pe:b:N-->`) instead of a plain text node.
pub fn expr_is_block(expr: &str) -> bool {
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'"' || b == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if b == b'<' && looks_like_jsx_start(expr, i) {
            return true;
        }
        if match_call_prefix(expr, i, "map(") || match_call_prefix(expr, i, "map_idx(") {
            return true;
        }
        i += 1;
    }
    false
}

fn attr_is_reactive(
    attr: &JsxAttr,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
) -> bool {
    if attr.is_event_handler() {
        return true;
    }
    if let JsxAttrValue::Expr(expr) = &attr.value {
        return expr_references_any(expr, state_set)
            || expr_references_any(expr, derived_set)
            || expr.contains("Page::");
    }
    false
}

fn expr_is_reactive_text(
    expr: &str,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
) -> bool {
    !expr_is_block(expr)
        && (expr_references_any(expr, state_set)
            || expr_references_any(expr, derived_set)
            || expr.contains("is_allowed(")
            || expr.contains("Page::"))
}

#[allow(clippy::too_many_arguments)]
fn inspect_and_collect_bindings(
    elem: &JsxElement,
    compiled: &mut CompiledFile,
    state_set: &BTreeSet<String>,
    prop_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    server_fns: &BTreeSet<String>,
    local_handlers: &BTreeMap<String, bool>,
    call_runners: &BTreeMap<String, usize>,
    helper_set: &mut BTreeSet<String>,
    called_rpcs: &mut BTreeSet<String>,
    bindings: &mut IslandBindings,
) {
    if elem.is_component {
        compiled.features.components = true;
        return;
    }

    let mut elem_needs_id = false;
    let mut pending_events: Vec<(String, String)> = Vec::new();
    let mut pending_attrs: Vec<(String, String, bool)> = Vec::new();

    for attr in &elem.attrs {
        // H-25: `srcdoc={...}` is a compile error (LYNRS005)
        if attr.name.eq_ignore_ascii_case("srcdoc") {
            compiled.diagnostics.push(Diagnostic {
                file: compiled.source_path.clone(),
                line: attr.loc.line,
                col: attr.loc.col,
                severity: DiagnosticSeverity::Error,
                code: "LYNRS005".to_string(),
                message: "srcdoc attribute is forbidden on elements for XSS safety (H-25)".to_string(),
                hint: Some("Use a same-origin src URL instead of srcdoc".to_string()),
            });
            continue;
        }

        // H-25: lowercase `on*={...}` dynamic attribute is a compile error (LYNRS006)
        if attr.is_forbidden_lowercase_event() {
            compiled.diagnostics.push(Diagnostic {
                file: compiled.source_path.clone(),
                line: attr.loc.line,
                col: attr.loc.col,
                severity: DiagnosticSeverity::Error,
                code: "LYNRS006".to_string(),
                message: format!(
                    "Inline lowercase '{}' attribute is forbidden; use camelCase event handler (e.g. onClick={{...}})",
                    attr.name
                ),
                hint: None,
            });
            continue;
        }

        // LYNRS002: `html={...}` cannot also have children
        if attr.name == "html" && !elem.children.is_empty() {
            compiled.diagnostics.push(Diagnostic {
                file: compiled.source_path.clone(),
                line: attr.loc.line,
                col: attr.loc.col,
                severity: DiagnosticSeverity::Error,
                code: "LYNRS002".to_string(),
                message: "Element with html={...} cannot also have children".to_string(),
                hint: Some("Remove inner children or render escaped text normally".to_string()),
            });
        }

        // LYNRS004: `permission="..."` discovery
        if attr.name == "permission" {
            if let JsxAttrValue::StringLit(val) = &attr.value {
                if val.trim().is_empty() {
                    compiled.diagnostics.push(Diagnostic {
                        file: compiled.source_path.clone(),
                        line: attr.loc.line,
                        col: attr.loc.col,
                        severity: DiagnosticSeverity::Error,
                        code: "LYNRS004".to_string(),
                        message: "permission attribute cannot be empty".to_string(),
                        hint: None,
                    });
                } else {
                    compiled.record_permission(DiscoveredPermission {
                        key: val.clone(),
                        label: None,
                        group: None,
                        description: None,
                        source_file: compiled.source_path.clone(),
                        source_kind: "jsx".to_string(),
                    });
                    helper_set.insert("is_allowed".to_string());
                }
            }
            continue;
        }

        if attr.is_event_handler() {
            if let JsxAttrValue::Expr(expr) = &attr.value {
                let mut uses_der = false;
                let mut has_blk = false;
                let mut lctx = LowerCtx {
                    state_vars: state_set,
                    prop_vars: prop_set,
                    derived_vars: derived_set,
                    server_fns,
                    local_handlers,
                    call_runners,
                    used_helpers: helper_set,
                    called_rpcs,
                    uses_page_path: &mut bindings.uses_nav,
                    uses_derived: &mut uses_der,
                    has_blocks: &mut has_blk,
                };
                let js_fn = lower_handler(expr, &mut lctx);
                if has_blk {
                    compiled.features.blocks = true;
                }
                pending_events.push((attr.dom_event_name(), js_fn));
                elem_needs_id = true;
            }
        } else if attr_is_reactive(attr, state_set, derived_set) {
            if let JsxAttrValue::Expr(expr) = &attr.value {
                let mut uses_der = false;
                let mut has_blk = false;
                let mut lctx = LowerCtx {
                    state_vars: state_set,
                    prop_vars: prop_set,
                    derived_vars: derived_set,
                    server_fns,
                    local_handlers,
                    call_runners,
                    used_helpers: helper_set,
                    called_rpcs,
                    uses_page_path: &mut bindings.uses_nav,
                    uses_derived: &mut uses_der,
                    has_blocks: &mut has_blk,
                };
                let js_expr = lower_value_expr(expr, &mut lctx);
                if has_blk {
                    compiled.features.blocks = true;
                }
                pending_attrs.push((attr.name.clone(), js_expr, uses_der));
                elem_needs_id = true;
            }
        }
    }

    if elem_needs_id {
        let el_id = bindings.next_el_id;
        bindings.next_el_id += 1;
        for (ev, fn_js) in pending_events {
            bindings.events.push((el_id, ev, fn_js));
        }
        for (aname, js_expr, uses_der) in pending_attrs {
            bindings.attrs.push((el_id, aname, js_expr, uses_der));
        }
    }

    for child in &elem.children {
        match child {
            JsxChild::Text(_) => {}
            JsxChild::Expr(expr) => {
                if expr_is_block(expr) {
                    // Only bind as a reactive block if interactive (references state/derived/Page/is_allowed OR contains event handlers)
                    let block_is_dynamic = expr_references_any(expr, state_set)
                        || expr_references_any(expr, derived_set)
                        || expr.contains("onClick=")
                        || expr.contains("onInput=")
                        || expr.contains("onChange=")
                        || expr.contains("onSubmit=")
                        || expr.contains("onDrag")
                        || expr.contains("onDrop")
                        || expr.contains("onKeyDown")
                        || expr.contains("is_allowed(")
                        || expr.contains("Page::")
                        || !state_set.is_empty();
                    if block_is_dynamic {
                        let mut uses_der = false;
                        let mut has_blk = false;
                        let mut lctx = LowerCtx {
                            state_vars: state_set,
                            prop_vars: prop_set,
                            derived_vars: derived_set,
                            server_fns,
                            local_handlers,
                            call_runners,
                            used_helpers: helper_set,
                            called_rpcs,
                            uses_page_path: &mut bindings.uses_nav,
                            uses_derived: &mut uses_der,
                            has_blocks: &mut has_blk,
                        };
                        let js_expr = lower_value_expr(expr, &mut lctx);
                        let block_id = bindings.next_block_id;
                        bindings.next_block_id += 1;
                        bindings.blocks.push((block_id, js_expr, uses_der));
                        compiled.features.blocks = true;
                    }
                } else if expr_is_reactive_text(expr, state_set, derived_set) {
                    let mut uses_der = false;
                    let mut has_blk = false;
                    let mut lctx = LowerCtx {
                        state_vars: state_set,
                        prop_vars: prop_set,
                        derived_vars: derived_set,
                        server_fns,
                        local_handlers,
                        call_runners,
                        used_helpers: helper_set,
                        called_rpcs,
                        uses_page_path: &mut bindings.uses_nav,
                        uses_derived: &mut uses_der,
                        has_blocks: &mut has_blk,
                    };
                    let js_expr = lower_value_expr(expr, &mut lctx);
                    let slot_id = bindings.next_text_id;
                    bindings.next_text_id += 1;
                    bindings.texts.push((slot_id, js_expr, uses_der));
                }
            }
            JsxChild::Element(child_el) => {
                inspect_and_collect_bindings(
                    child_el,
                    compiled,
                    state_set,
                    prop_set,
                    derived_set,
                    server_fns,
                    local_handlers,
                    call_runners,
                    helper_set,
                    called_rpcs,
                    bindings,
                );
            }
        }
    }
}

fn wrap_expr_fn(js_expr: &str, uses_derived: bool) -> String {
    if uses_derived {
        format!("(__s, __p) => {{ const __d = __derived(__s, __p); return ({}); }}", js_expr)
    } else {
        format!("(__s, __p) => ({})", js_expr)
    }
}

fn emit_island_js(out: &mut String, fmeta: &FunctionMeta, bindings: &IslandBindings) {
    let mut parts: Vec<String> = Vec::new();

    if !bindings.calls_js.is_empty() {
        parts.push(format!("  calls: [\n    {}\n  ]", bindings.calls_js.join(",\n    ")));
    }

    if !bindings.events.is_empty() {
        let lines: Vec<String> = bindings
            .events
            .iter()
            .map(|(el, ev, js)| format!("    {{ el: {}, event: {:?}, fn: {} }}", el, ev, js))
            .collect();
        parts.push(format!("  events: [\n{}\n  ]", lines.join(",\n")));
    }

    if !bindings.texts.is_empty() {
        let lines: Vec<String> = bindings
            .texts
            .iter()
            .map(|(id, js, ud)| format!("    {}: {}", id, wrap_expr_fn(js, *ud)))
            .collect();
        parts.push(format!("  texts: {{\n{}\n  }}", lines.join(",\n")));
    }

    if !bindings.attrs.is_empty() {
        let lines: Vec<String> = bindings
            .attrs
            .iter()
            .map(|(el, attr, js, ud)| {
                format!("    {{ el: {}, attr: {:?}, fn: {} }}", el, attr, wrap_expr_fn(js, *ud))
            })
            .collect();
        parts.push(format!("  attrs: [\n{}\n  ]", lines.join(",\n")));
    }

    if !bindings.blocks.is_empty() {
        let lines: Vec<String> = bindings
            .blocks
            .iter()
            .map(|(id, js, ud)| format!("    {}: {}", id, wrap_expr_fn(js, *ud)))
            .collect();
        parts.push(format!("  blocks: {{\n{}\n  }}", lines.join(",\n")));
    }

    if !bindings.page_effects.is_empty() {
        let lines: Vec<String> = bindings
            .page_effects
            .iter()
            .map(|(kind, js, ud)| {
                format!("    {{ kind: {:?}, fn: {} }}", kind, wrap_expr_fn(js, *ud))
            })
            .collect();
        parts.push(format!("  page: [\n{}\n  ]", lines.join(",\n")));
    }

    let contexts: Vec<(&str, &str)> = fmeta
        .states
        .iter()
        .filter(|s| s.kind == StateKind::Context)
        .filter_map(|s| s.channel_or_key.as_deref().map(|k| (s.name.as_str(), k)))
        .collect();
    if !contexts.is_empty() {
        let mut obj = Json::object();
        for (v, k) in contexts {
            obj.insert(v, Json::from(k));
        }
        parts.push(format!("  context: {}", obj.to_json_string()));
    }

    if fmeta
        .states
        .iter()
        .any(|s| matches!(s.kind, StateKind::Live | StateKind::LiveChannel))
    {
        parts.push("  live: true".to_string());
    }

    if bindings.uses_nav {
        parts.push("  nav: true".to_string());
    }

    let needs_iife = !bindings.derived_js.is_empty() || !bindings.local_handlers_js.is_empty();
    if needs_iife {
        out.push_str("(() => {\n");
        if !bindings.derived_js.is_empty() {
            out.push_str("  const __derived = (__s, __p) => {\n");
            let mut names = Vec::new();
            for (name, expr) in &bindings.derived_js {
                out.push_str(&format!("    const {} = ({});\n", name, expr));
                names.push(name.as_str());
            }
            out.push_str(&format!("    return {{ {} }};\n", names.join(", ")));
            out.push_str("  };\n");
        }
        if !bindings.local_handlers_js.is_empty() {
            out.push_str("  const __h = {};\n");
            for (name, fn_js) in &bindings.local_handlers_js {
                out.push_str(&format!("  __h.{} = {};\n", name, fn_js));
            }
        }
    }

    out.push_str(&format!(
        "window.__lyn && window.__lyn.register({:?}, {{\n{}\n}});\n",
        fmeta.name,
        parts.join(",\n")
    ));

    if needs_iife {
        out.push_str("})();\n");
    }
}

fn emit_rs_node(
    out: &mut String,
    elem: &JsxElement,
    is_interactive: bool,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    el_counter: &mut usize,
    text_counter: &mut usize,
) {
    if elem.is_fragment {
        out.push_str("lyn::core::Node::fragment(vec![");
        for (idx, ch) in elem.children.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            emit_rs_child(out, ch, is_interactive, state_set, derived_set, el_counter, text_counter);
        }
        out.push_str("])");
        return;
    }

    if elem.is_component {
        out.push_str(&elem.tag);
        out.push('(');
        let mut pcount = 0usize;
        for attr in &elem.attrs {
            if attr.name == "permission" || attr.name == "key" {
                continue;
            }
            if pcount > 0 {
                out.push_str(", ");
            }
            match &attr.value {
                JsxAttrValue::StringLit(s) => out.push_str(&format!("{:?}", s)),
                JsxAttrValue::Expr(e) => out.push_str(e),
                JsxAttrValue::BoolTrue => out.push_str("true"),
            }
            pcount += 1;
        }
        out.push(')');
        return;
    }

    let needs_id = is_interactive && elem.attrs.iter().any(|a| attr_is_reactive(a, state_set, derived_set));

    out.push_str(&format!("lyn::core::Node::el({:?}, vec![", elem.tag));
    let mut acount = 0usize;
    if needs_id {
        let id = *el_counter;
        *el_counter += 1;
        out.push_str(&format!("lyn::core::Attr::str(\"data-pe-e\", \"{}\")", id));
        acount += 1;
    }
    for attr in &elem.attrs {
        if attr.is_event_handler() || attr.name == "key" || attr.name == "permission" {
            continue;
        }
        if acount > 0 {
            out.push_str(", ");
        }
        match &attr.value {
            JsxAttrValue::StringLit(s) => {
                out.push_str(&format!("lyn::core::Attr::str({:?}, {:?})", attr.name, s));
            }
            JsxAttrValue::Expr(e) => {
                out.push_str(&format!("lyn::core::Attr::str({:?}, format!(\"{{}}\", {}))", attr.name, e));
            }
            JsxAttrValue::BoolTrue => {
                out.push_str(&format!("lyn::core::Attr::boolean({:?}, true)", attr.name));
            }
        }
        acount += 1;
    }
    out.push_str("], vec![");
    for (idx, ch) in elem.children.iter().enumerate() {
        if idx > 0 {
            out.push_str(", ");
        }
        emit_rs_child(out, ch, is_interactive, state_set, derived_set, el_counter, text_counter);
    }
    out.push_str("])");
}

fn emit_rs_child(
    out: &mut String,
    child: &JsxChild,
    is_interactive: bool,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    el_counter: &mut usize,
    text_counter: &mut usize,
) {
    match child {
        JsxChild::Text(t) => out.push_str(&format!("lyn::core::Node::text({:?})", t)),
        JsxChild::Expr(e) => {
            if is_interactive && expr_is_reactive_text(e, state_set, derived_set) {
                let slot = *text_counter;
                *text_counter += 1;
                out.push_str(&format!(
                    "lyn::core::Node::fragment(vec![lyn::core::Node::comment(\"pe:t:{}\"), lyn::core::Node::text(format!(\"{{}}\", {}))])",
                    slot, e
                ));
            } else {
                out.push_str(&format!("lyn::core::Node::text(format!(\"{{}}\", {}))", e));
            }
        }
        JsxChild::Element(el) => {
            emit_rs_node(out, el, is_interactive, state_set, derived_set, el_counter, text_counter)
        }
    }
}

pub struct SsrRenderOpts<'a> {
    pub current_path: &'a str,
    pub query: &'a BTreeMap<String, String>,
    pub live_meta: Option<&'a Json>,
    pub components: Option<&'a BTreeMap<String, FunctionMeta>>,
    pub perm_checker: Option<&'a dyn Fn(&str) -> bool>,
}

/// Evaluates and renders a compiled `.lynrs` component directly to SSR HTML (simple legacy API).
pub fn render_component_ssr(
    fmeta: &FunctionMeta,
    island_id: &str,
    state_overrides: &BTreeMap<String, Json>,
    props: &BTreeMap<String, Json>,
    perm_checker: Option<&dyn Fn(&str) -> bool>,
) -> String {
    let empty_q = BTreeMap::new();
    let opts = SsrRenderOpts {
        current_path: "/",
        query: &empty_q,
        live_meta: None,
        components: None,
        perm_checker,
    };
    render_component_ssr_ext(fmeta, island_id, state_overrides, props, &opts)
}

/// Full SSR renderer supporting derived locals, reactive blocks (`<!--pe:b:N-->`),
/// nested components, `live()` subscription metadata, and `Page::path()` / `Page::query()`.
pub fn render_component_ssr_ext(
    fmeta: &FunctionMeta,
    island_id: &str,
    state_overrides: &BTreeMap<String, Json>,
    props: &BTreeMap<String, Json>,
    opts: &SsrRenderOpts<'_>,
) -> String {
    let Some(root) = &fmeta.root_jsx else {
        return String::new();
    };

    // Build initial evaluation environment (props + resolved states + derived locals)
    let mut env = SsrEvalCtx {
        vars: BTreeMap::new(),
        current_path: opts.current_path,
        query: opts.query,
        perm_checker: opts.perm_checker,
    };
    for (k, v) in props {
        env.vars.insert(k.clone(), v.clone());
    }

    let mut state_map: BTreeMap<String, Json> = BTreeMap::new();
    for st in &fmeta.states {
        let val = if let Some(ov) = state_overrides.get(&st.name) {
            ov.clone()
        } else {
            let evaluated = env.eval(&st.init_expr).as_json();
            if evaluated.is_null() && !st.init_expr.trim().is_empty() && st.init_expr.trim() != "null" && st.init_expr.trim() != "None" {
                parse_literal_init(&st.init_expr)
            } else {
                evaluated
            }
        };
        env.vars.insert(st.name.clone(), val.clone());
        state_map.insert(st.name.clone(), val);
    }
    // Also inject any extra state overrides (e.g. page-supplied SSR variables for static pages!)
    for (k, v) in state_overrides {
        if !env.vars.contains_key(k) {
            env.vars.insert(k.clone(), v.clone());
        }
    }

    // Evaluate derived locals in declaration order
    for d in &fmeta.derived {
        let v = env.eval(&d.expr).as_json();
        env.vars.insert(d.name.clone(), v);
    }

    let state_set: BTreeSet<String> = fmeta.states.iter().map(|s| s.name.clone()).collect();
    let derived_set: BTreeSet<String> = fmeta.derived.iter().map(|d| d.name.clone()).collect();

    let mut html = String::new();
    let mut el_counter = 0usize;
    let mut text_counter = 0usize;
    let mut block_counter = 0usize;
    let mut child_comp_counter = 0usize;

    render_jsx_live(
        root,
        true,
        fmeta.is_interactive,
        island_id,
        &fmeta.name,
        &env,
        &state_set,
        &derived_set,
        state_overrides,
        opts,
        &mut el_counter,
        &mut text_counter,
        &mut block_counter,
        &mut child_comp_counter,
        &mut html,
    );

    if fmeta.is_interactive {
        let mut st_json = Json::object();
        for (k, v) in &state_map {
            st_json.insert(k.clone(), v.clone());
        }
        let mut pr_json = Json::object();
        for (k, v) in props {
            pr_json.insert(k.clone(), v.clone());
        }
        let mut payload = Json::object();
        payload.insert("state", st_json);
        payload.insert("props", pr_json);
        if let Some(lm) = opts.live_meta {
            if !lm.is_null() {
                payload.insert("live", lm.clone());
            }
        }
        html.push_str("<script type=\"application/json\" data-pe-state=\"");
        escape_attr_into(&mut html, island_id);
        html.push_str("\">");
        html.push_str(&payload.to_script_json());
        html.push_str("</script>");
    }

    html
}

#[allow(clippy::too_many_arguments)]
fn render_jsx_live(
    elem: &JsxElement,
    is_root: bool,
    is_interactive: bool,
    island_id: &str,
    comp_name: &str,
    env: &SsrEvalCtx<'_>,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    state_overrides: &BTreeMap<String, Json>,
    opts: &SsrRenderOpts<'_>,
    el_counter: &mut usize,
    text_counter: &mut usize,
    block_counter: &mut usize,
    child_comp_counter: &mut usize,
    out: &mut String,
) {
    // Nested component rendering `<JobProgressBar jobId={jobId} ... />`
    if elem.is_component {
        if let Some(comps) = opts.components {
            if let Some(child_meta) = comps.get(&elem.tag) {
                let mut child_props = BTreeMap::new();
                for attr in &elem.attrs {
                    if attr.name == "permission" || attr.name == "key" {
                        continue;
                    }
                    let val = match &attr.value {
                        JsxAttrValue::StringLit(s) => Json::Str(s.clone()),
                        JsxAttrValue::BoolTrue => Json::Bool(true),
                        JsxAttrValue::Expr(e) => env.eval(e).as_json(),
                    };
                    child_props.insert(attr.name.clone(), val);
                }
                let cid = format!("{}_c{}", island_id, *child_comp_counter);
                *child_comp_counter += 1;
                let rendered = render_component_ssr_ext(child_meta, &cid, state_overrides, &child_props, opts);
                out.push_str(&rendered);
            }
        }
        return;
    }

    // Reserve el_id before permission omission so subsequent element IDs stay synchronized with JS bindings
    let needs_id = is_interactive && elem.attrs.iter().any(|a| attr_is_reactive(a, state_set, derived_set));
    let assigned_el_id = if needs_id {
        let id = *el_counter;
        *el_counter += 1;
        Some(id)
    } else {
        None
    };

    // Enforce `permission="key"` in SSR without leaking `permission=` into DOM HTML
    if let Some(pattr) = elem.get_attr("permission") {
        if let JsxAttrValue::StringLit(key) = &pattr.value {
            if let Some(checker) = opts.perm_checker {
                if !checker(key) {
                    advance_skipped_counters(elem, is_interactive, state_set, derived_set, el_counter, text_counter, block_counter);
                    return;
                }
            }
        }
    }

    if elem.is_fragment {
        if is_root && is_interactive {
            out.push_str("<div data-pe-id=\"");
            escape_attr_into(out, island_id);
            out.push_str("\" data-pe-comp=\"");
            escape_attr_into(out, comp_name);
            out.push_str("\">");
        }
        for ch in &elem.children {
            render_child_live(
                ch,
                is_interactive,
                island_id,
                env,
                state_set,
                derived_set,
                state_overrides,
                opts,
                el_counter,
                text_counter,
                block_counter,
                child_comp_counter,
                out,
            );
        }
        if is_root && is_interactive {
            out.push_str("</div>");
        }
        return;
    }

    out.push('<');
    out.push_str(&elem.tag);
    if is_root && is_interactive {
        out.push_str(" data-pe-id=\"");
        escape_attr_into(out, island_id);
        out.push_str("\" data-pe-comp=\"");
        escape_attr_into(out, comp_name);
        out.push('"');
    }
    if let Some(id) = assigned_el_id {
        out.push_str(&format!(" data-pe-e=\"{}\"", id));
    }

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
                JsxAttrValue::Expr(e) => env.eval(e).to_plain_string(),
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
                escape_attr_into(out, &effective);
                out.push('"');
            }
            JsxAttrValue::Expr(e) => {
                let val = env.eval(e).as_json();
                render_eval_attr(out, mapped, &lower, &val);
            }
        }
    }

    out.push('>');
    if VOID_ELEMENTS.contains(&elem.tag.to_ascii_lowercase().as_str()) {
        return;
    }
    if let Some(html) = raw_inner {
        out.push_str(&html);
    } else {
        for ch in &elem.children {
            render_child_live(
                ch,
                is_interactive,
                island_id,
                env,
                state_set,
                derived_set,
                state_overrides,
                opts,
                el_counter,
                text_counter,
                block_counter,
                child_comp_counter,
                out,
            );
        }
    }
    out.push_str("</");
    out.push_str(&elem.tag);
    out.push('>');
}

fn advance_skipped_counters(
    elem: &JsxElement,
    is_interactive: bool,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    el_counter: &mut usize,
    text_counter: &mut usize,
    block_counter: &mut usize,
) {
    if !is_interactive {
        return;
    }
    for ch in &elem.children {
        match ch {
            JsxChild::Text(_) => {}
            JsxChild::Expr(e) => {
                if expr_is_block(e) {
                    *block_counter += 1;
                } else if expr_is_reactive_text(e, state_set, derived_set) {
                    *text_counter += 1;
                }
            }
            JsxChild::Element(ce) => {
                if !ce.is_component {
                    if ce.attrs.iter().any(|a| attr_is_reactive(a, state_set, derived_set)) {
                        *el_counter += 1;
                    }
                    advance_skipped_counters(ce, is_interactive, state_set, derived_set, el_counter, text_counter, block_counter);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_child_live(
    child: &JsxChild,
    is_interactive: bool,
    island_id: &str,
    env: &SsrEvalCtx<'_>,
    state_set: &BTreeSet<String>,
    derived_set: &BTreeSet<String>,
    state_overrides: &BTreeMap<String, Json>,
    opts: &SsrRenderOpts<'_>,
    el_counter: &mut usize,
    text_counter: &mut usize,
    block_counter: &mut usize,
    child_comp_counter: &mut usize,
    out: &mut String,
) {
    match child {
        JsxChild::Text(t) => escape_html_into(out, t),
        JsxChild::Expr(e) => {
            if expr_is_block(e) {
                let is_dyn = is_interactive
                    && (expr_references_any(e, state_set)
                        || expr_references_any(e, derived_set)
                        || e.contains("onClick=")
                        || e.contains("onInput=")
                        || e.contains("onChange=")
                        || e.contains("onSubmit=")
                        || e.contains("onDrag")
                        || e.contains("onDrop")
                        || e.contains("onKeyDown")
                        || e.contains("is_allowed(")
                        || e.contains("Page::")
                        || !state_set.is_empty());
                if is_dyn {
                    let bid = *block_counter;
                    *block_counter += 1;
                    out.push_str(&format!("<!--pe:b:{}-->", bid));
                    let val = env.eval(e);
                    out.push_str(&val.to_html_string());
                    out.push_str(&format!("<!--/pe:b:{}-->", bid));
                } else {
                    let val = env.eval(e);
                    out.push_str(&val.to_html_string());
                }
            } else {
                if is_interactive && expr_is_reactive_text(e, state_set, derived_set) {
                    let slot = *text_counter;
                    *text_counter += 1;
                    out.push_str(&format!("<!--pe:t:{}-->", slot));
                }
                let val = env.eval(e);
                out.push_str(&val.to_html_string());
            }
        }
        JsxChild::Element(el) => {
            if el.tag == "lyn-slot" {
                out.push_str("<lyn-slot></lyn-slot>");
            } else {
                render_jsx_live(
                    el,
                    false,
                    is_interactive,
                    island_id,
                    "",
                    env,
                    state_set,
                    derived_set,
                    state_overrides,
                    opts,
                    el_counter,
                    text_counter,
                    block_counter,
                    child_comp_counter,
                    out,
                );
            }
        }
    }
}

fn parse_literal_init(expr: &str) -> Json {
    let t = expr.trim();
    if t.is_empty() || t == "None" || t == "null" {
        return Json::Null;
    }
    if t == "true" {
        return Json::Bool(true);
    }
    if t == "false" {
        return Json::Bool(false);
    }
    if let Ok(n) = t.parse::<i64>() {
        return Json::Int(n);
    }
    if let Ok(f) = t.parse::<f64>() {
        return Json::Float(f);
    }
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        return Json::Str(t[1..t.len() - 1].to_string());
    }
    if (t.starts_with("vec![") || t.starts_with('[')) && t.ends_with(']') {
        return Json::Array(Vec::new());
    }
    if t == "{}" {
        return Json::object();
    }
    if let Ok(parsed) = Json::parse(t) {
        return parsed;
    }
    Json::Null
}

fn expr_references_any(expr: &str, names: &BTreeSet<String>) -> bool {
    if names.is_empty() {
        return false;
    }
    let bytes = expr.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            i = skip_quoted(bytes, i);
            continue;
        }
        if bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' {
            let prev_dot = i > 0 && bytes[i - 1] == b'.';
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            if !prev_dot && names.contains(&expr[start..i]) {
                return true;
            }
            continue;
        }
        i += 1;
    }
    false
}

fn find_matching_brace(source: &str, open_idx: usize) -> usize {
    lower_find_brace(source, open_idx)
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

fn match_call_prefix(s: &str, pos: usize, needle: &str) -> bool {
    if !s.as_bytes()[pos..].starts_with(needle.as_bytes()) {
        return false;
    }
    if pos > 0 {
        let prev = s.as_bytes()[pos - 1];
        if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' {
            return false;
        }
    }
    true
}

fn extract_first_string_arg(args: &str) -> Option<String> {
    let t = args.trim_start();
    let bytes = t.as_bytes();
    if bytes.len() < 2 || (bytes[0] != b'"' && bytes[0] != b'\'') {
        return None;
    }
    let q = bytes[0];
    let mut i = 1;
    while i < bytes.len() && bytes[i] != q {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        i += 1;
    }
    if i >= bytes.len() {
        return None;
    }
    Some(t[1..i].to_string())
}

fn find_assigned_binding(body: &str, hook_pos: usize) -> Option<String> {
    let mut line_start = hook_pos;
    let bytes = body.as_bytes();
    while line_start > 0 && bytes[line_start - 1] != b'\n' {
        line_start -= 1;
    }
    let prefix = body[line_start..hook_pos].trim();
    let eq = prefix.rfind('=')?;
    let lhs = prefix[..eq].trim();
    let lhs = lhs.strip_prefix("let ").map(str::trim).unwrap_or(lhs);
    let lhs = lhs.strip_prefix("mut ").map(str::trim).unwrap_or(lhs);
    if lhs.starts_with('(') && lhs.ends_with(')') {
        return Some(lhs.to_string());
    }
    let before_colon = lhs.split(':').next().unwrap_or(lhs).trim();
    let name = before_colon.split_whitespace().last().unwrap_or("");
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_component_ships_zero_js_and_interactive_emits_real_lyn_js() {
        let static_src = r#"
pub fn Hero() -> Node {
    return (<header><h1>Hello Lyn-Rust</h1></header>);
}
"#;
        let res = compile_source(static_src, "ui/Hero.lynrs");
        assert!(!res.has_errors());
        assert!(res.is_static_only());
        assert!(res.rs_code.contains("lyn::core::Node::el(\"header\""));

        let dyn_src = r#"
#[service("billing")]
pub fn add_to_cart(sku: &str, qty: i64) -> i64 {
    qty
}

#[route("GET", "/")]
#[permission("cart.manage", label = "Manage Cart", group = "Shop")]
pub fn ProductCard(sku: &str) -> Node {
    let mut qty = state(1);
    let mut in_cart = state(0);
    return (
        <article permission="cart.view">
            <p>Qty: {qty}</p>
            <button onClick={|| qty = max(1, qty - 1)}>-</button>
            <button onClick={|| qty += 1}>+</button>
            <button onClick={|| in_cart = add_to_cart(sku, qty)}>Add</button>
            <p>{in_cart} in cart</p>
        </article>
    );
}
"#;
        let dyn_res = compile_source(dyn_src, "ui/ProductCard.lynrs");
        assert!(!dyn_res.has_errors(), "diagnostics: {:?}", dyn_res.diagnostics);
        assert!(!dyn_res.is_static_only());
        assert!(dyn_res.features.server);
        assert!(dyn_res.js_code.contains("window.__lyn.register(\"ProductCard\""));
        assert!(dyn_res.js_code.contains("await __lyn.callServer(\"add_to_cart\",[__p.sku, __s.qty])"));
        assert!(dyn_res.js_code.contains("__pe.rust.max(1, __s.qty - 1)"));
        assert!(dyn_res.js_code.contains("texts:"));
        assert_eq!(dyn_res.permissions.len(), 2);
        assert_eq!(dyn_res.server_rpcs, vec!["add_to_cart"]);

        let html = render_component_ssr(
            dyn_res.find_component("ProductCard").unwrap(),
            "i1",
            &BTreeMap::new(),
            &BTreeMap::from([("sku".to_string(), Json::from("uji-matcha"))]),
            Some(&|k| k == "cart.view"),
        );
        assert!(html.contains("data-pe-id=\"i1\""));
        assert!(html.contains("data-pe-comp=\"ProductCard\""));
        assert!(html.contains("<!--pe:t:0-->1"));
        assert!(html.contains("data-pe-e=\"0\""));
        assert!(!html.contains("permission="));
        assert!(html.contains("data-pe-state=\"i1\""));
    }

    #[test]
    fn compiles_blocks_derived_local_handlers_calls_and_ssr_lists() {
        let src = r#"
pub fn move_task(id: i64, col: i64) -> Json { Json::Null }

#[route("GET", "/")]
pub fn Board() -> Node {
    let mut board = live("kanban_board", load_board());
    let mut filter_prio = state("ALL");
    let (up_data, up_status, up_err, up_load, run_upload, up_progress) = call("/api/upload", method: "POST", lazy: true);
    let visible = filter(board.tasks, |t| filter_prio == "ALL" || t.priority == filter_prio);
    let do_move = |tid, cid| {
        move_task(tid, cid);
    };
    Page::title(format!("Board ({})", len(visible)));
    return (
        <div class="page">
            <h1>{board.title}</h1>
            <div class="board">
                {map(visible, |t| (
                    <article key={t.id} class={cx("task-card", { "urgent": t.priority == "urgent" })} onClick={|| do_move(t.id, 2)}>
                        <span>{t.title}</span>
                    </article>
                ))}
            </div>
        </div>
    );
}
"#;
        let cf = compile_source(src, "ui/pages/index.lynrs");
        assert!(!cf.has_errors(), "diagnostics: {:?}", cf.diagnostics);
        assert!(cf.features.blocks, "blocks feature must be enabled");
        assert!(cf.features.live, "live feature must be enabled");
        assert!(cf.features.call, "call feature must be enabled");
        assert!(cf.features.server, "server feature must be enabled");
        assert!(cf.js_code.contains("const __derived = (__s, __p) =>"));
        assert!(cf.js_code.contains("__h.do_move = async (__s, __p, tid, cid) =>"));
        assert!(cf.js_code.contains("calls:"));
        assert!(cf.js_code.contains("blocks:"));
        assert!(cf.js_code.contains("page:"));

        // Verify SSR renders the real task cards inside <!--pe:b:0-->...<!--/pe:b:0-->
        let board_val = Json::from_pairs([
            ("title", Json::from("SprintFlow Core")),
            (
                "tasks",
                Json::Array(vec![
                    Json::from_pairs([
                        ("id", Json::Int(1)),
                        ("title", Json::from("Ship DnD")),
                        ("priority", Json::from("urgent")),
                    ]),
                    Json::from_pairs([
                        ("id", Json::Int(2)),
                        ("title", Json::from("Docs")),
                        ("priority", Json::from("low")),
                    ]),
                ]),
            ),
        ]);
        let overrides = BTreeMap::from([("board".to_string(), board_val)]);
        let html = render_component_ssr(
            cf.find_component("Board").unwrap(),
            "i1",
            &overrides,
            &BTreeMap::new(),
            None,
        );
        assert!(html.contains("SprintFlow Core"), "html={}", html);
        assert!(html.contains("<!--pe:b:0-->"), "html={}", html);
        assert!(html.contains("Ship DnD"), "html={}", html);
        assert!(html.contains("task-card urgent"), "html={}", html);
        assert!(html.contains("<!--/pe:b:0-->"), "html={}", html);
    }

    #[test]
    fn rejects_srcdoc_lowercase_events_nested_state_and_html_children() {
        let bad = r#"
pub fn Bad() -> Node {
    if true {
        let mut x = state(1);
    }
    return (
        <div html={raw}><span>forbidden</span></div>
    );
}
"#;
        let res = compile_source(bad, "bad.lynrs");
        assert!(res.diagnostics.iter().any(|d| d.code == "LYNRS003"));
        assert!(res.diagnostics.iter().any(|d| d.code == "LYNRS002"));

        let bad_xss = r#"
pub fn Xss() -> Node {
    return (<iframe srcdoc={x} onclick={y}></iframe>);
}
"#;
        let res2 = compile_source(bad_xss, "xss.lynrs");
        assert!(res2.diagnostics.iter().any(|d| d.code == "LYNRS005"));
        assert!(res2.diagnostics.iter().any(|d| d.code == "LYNRS006"));
    }
}
