//! Embedded minified browser runtime assets (`runtime/dist/*`) and per-page tree-shaking bundler.
//! Serves `/_lyn/lyn.js`, `/_lyn/nav.js`, and `/_lyn/hmr.js`, and synthesizes minimal inline
//! extension scripts + tree-shaken Rust browser helpers (`__pe.rust.*`).

use std::collections::{BTreeSet, VecDeque};
use std::sync::OnceLock;

use crate::crypto::sha256_hex;
use crate::json::Json;

pub const LYN_JS: &str = include_str!("../../runtime/dist/lyn.js");
pub const NAV_JS: &str = include_str!("../../runtime/dist/nav.js");
pub const HMR_JS: &str = include_str!("../../runtime/dist/hmr.js");
pub const BLOCKS_JS: &str = include_str!("../../runtime/dist/blocks.js");
pub const COMPONENTS_JS: &str = include_str!("../../runtime/dist/components.js");
pub const CONTEXT_JS: &str = include_str!("../../runtime/dist/context.js");
pub const SERVER_JS: &str = include_str!("../../runtime/dist/server.js");
pub const CALL_JS: &str = include_str!("../../runtime/dist/call.js");
pub const LIVE_JS: &str = include_str!("../../runtime/dist/live.js");
pub const RUST_JSON: &str = include_str!("../../runtime/dist/rust.json");
pub const MANIFEST_JSON: &str = include_str!("../../runtime/dist/manifest.json");

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeatureFlags {
    pub blocks: bool,
    pub components: bool,
    pub context: bool,
    pub server: bool,
    pub call: bool,
    pub live: bool,
    pub nav: bool,
    pub hmr: bool,
}

impl FeatureFlags {
    pub fn merge(&mut self, other: &FeatureFlags) {
        self.blocks |= other.blocks;
        self.components |= other.components;
        self.context |= other.context;
        self.server |= other.server;
        self.call |= other.call;
        self.live |= other.live;
        self.nav |= other.nav;
        self.hmr |= other.hmr;
    }
}

pub fn module_script(name: &str) -> Option<&'static str> {
    match name {
        "lyn" | "lyn.js" => Some(LYN_JS),
        "nav" | "nav.js" => Some(NAV_JS),
        "hmr" | "hmr.js" => Some(HMR_JS),
        "blocks" | "blocks.js" => Some(BLOCKS_JS),
        "components" | "components.js" => Some(COMPONENTS_JS),
        "context" | "context.js" => Some(CONTEXT_JS),
        "server" | "server.js" => Some(SERVER_JS),
        "call" | "call.js" => Some(CALL_JS),
        "live" | "live.js" => Some(LIVE_JS),
        "rust.json" => Some(RUST_JSON),
        "manifest.json" => Some(MANIFEST_JSON),
        _ => None,
    }
}

pub fn etag_for(content: &str) -> String {
    let h = sha256_hex(content.as_bytes());
    format!("\"{}\"", &h[..16])
}

/// The version of the embedded browser runtime: a hash of all its files. Pages link the scripts with it (`script_url`),
/// so a page never runs with a script another version of Lyn left in a browser's or a proxy's cache.
pub fn runtime_version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let mut all = String::new();
        for part in [
            LYN_JS, NAV_JS, HMR_JS, BLOCKS_JS, COMPONENTS_JS, CONTEXT_JS, SERVER_JS, CALL_JS, LIVE_JS, RUST_JSON,
        ] {
            all.push_str(&sha256_hex(part.as_bytes()));
        }
        sha256_hex(all.as_bytes())[..16].to_string()
    })
}

/// The address pages link a runtime script at: `/_lyn/lyn.js?v=<runtime version>`.
pub fn script_url(name: &str) -> String {
    format!("/_lyn/{}?v={}", name, runtime_version())
}

/// What a runtime script asked for with `?v=version` may be cached as: for good when that is the version this server
/// has, never without asking otherwise.
pub fn script_cache_control(version: Option<&str>) -> &'static str {
    if version == Some(runtime_version()) {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    }
}

/// Tree-shakes `runtime/dist/rust.json` to emit only the `__pe.rust.*` helpers actually referenced
/// by interactive components on a page (plus their transitive helper & function dependencies).
pub fn bundle_rust_helpers(used_names: &[String]) -> String {
    if used_names.is_empty() {
        return String::new();
    }
    let Ok(parsed) = Json::parse(RUST_JSON) else {
        return String::new();
    };
    let params = parsed
        .get("params")
        .and_then(Json::as_str)
        .unwrap_or("{php,global,raw,isPlainObject,isArrayLike,valuesOf,entriesOf,keysOf,utf8Length}");
    let Some(helpers_obj) = parsed.get("helpers") else { return String::new() };
    let Some(funcs_obj) = parsed.get("functions") else { return String::new() };
    let Some(needs_obj) = parsed.get("needs") else { return String::new() };

    let mut wanted_funcs = BTreeSet::new();
    let mut wanted_helpers = BTreeSet::new();
    let mut queue = VecDeque::new();

    for name in used_names {
        if funcs_obj.get(name).is_some() && wanted_funcs.insert(name.clone()) {
            queue.push_back(name.clone());
        }
    }

    while let Some(cur) = queue.pop_front() {
        if let Some(deps) = needs_obj.get(&cur).and_then(Json::as_array) {
            for dep_val in deps {
                if let Some(dep) = dep_val.as_str() {
                    if helpers_obj.get(dep).is_some() {
                        if wanted_helpers.insert(dep.to_string()) {
                            queue.push_back(dep.to_string());
                        }
                    } else if funcs_obj.get(dep).is_some() {
                        if wanted_funcs.insert(dep.to_string()) {
                            queue.push_back(dep.to_string());
                        }
                    }
                }
            }
        }
    }

    if wanted_funcs.is_empty() {
        return String::new();
    }

    let mut out = String::new();
    out.push_str("__pe.php.extend((");
    out.push_str(params);
    out.push_str(")=>{");
    for h in &wanted_helpers {
        if let Some(code) = helpers_obj.get(h).and_then(Json::as_str) {
            out.push_str(code);
            out.push(';');
        }
    }
    out.push_str("return{");
    for (i, f) in wanted_funcs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if let Some(code) = funcs_obj.get(f).and_then(Json::as_str) {
            out.push_str(code);
        }
    }
    out.push_str("};});\n");
    out
}

/// Builds the combined inline extension script for interactive islands on a page.
pub fn build_inline_extensions(flags: &FeatureFlags, used_helpers: &[String]) -> String {
    let mut out = String::new();
    if flags.blocks {
        out.push_str(BLOCKS_JS);
    }
    if flags.components {
        out.push_str(COMPONENTS_JS);
    }
    if flags.context {
        out.push_str(CONTEXT_JS);
    }
    if flags.server {
        out.push_str(SERVER_JS);
    }
    if flags.call {
        out.push_str(CALL_JS);
    }
    if flags.live {
        out.push_str(LIVE_JS);
    }
    let helpers = bundle_rust_helpers(used_helpers);
    if !helpers.is_empty() {
        out.push_str(&helpers);
    }
    out
}

/// Lists all available Rust browser helper names embedded in `rust.json`.
pub fn list_rust_helpers() -> Vec<String> {
    let Ok(parsed) = Json::parse(RUST_JSON) else {
        return Vec::new();
    };
    parsed
        .get("functions")
        .and_then(Json::as_object)
        .map(|entries| entries.iter().map(|(k, _)| k.clone()).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embeds_assets_and_tree_shakes_helpers() {
        assert!(LYN_JS.len() > 10_000);
        assert!(module_script("nav.js").is_some());
        assert!(module_script("hmr.js").is_some());
        assert!(module_script("missing.js").is_none());

        let js = bundle_rust_helpers(&[
            "is_allowed".to_string(),
            "z_index_next".to_string(),
            "number_format".to_string(),
        ]);
        assert!(js.contains("__pe.php.extend("));
        assert!(js.contains("is_allowed"));
        assert!(js.contains("permList"));
        assert!(js.contains("permMatch"));
        assert!(js.contains("zState"));
        assert!(js.contains("number_format"));
        assert!(!js.contains("slugify"));
    }
}
