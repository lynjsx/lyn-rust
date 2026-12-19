//! `lyn.json`, the `.lynrs` files of a project, the addresses of its pages folder, and what is in a project.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::compiler::diagnostics::{Diagnostic, DiagnosticSeverity};
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct LynConfig {
    pub sources: BTreeMap<String, String>,
    pub cache: String,
    pub pages: Option<String>,
    pub public: String,
    pub navigation: String,
    pub rpc_path: String,
    pub bootstrap: Option<String>,
    /// The folder with the `.sql` files of `lynrs migrate`
    pub migrations: String,
}

impl Default for LynConfig {
    fn default() -> Self {
        let mut sources = BTreeMap::new();
        sources.insert("ui".to_string(), "app".to_string());
        Self {
            sources,
            cache: ".lyn-cache".to_string(),
            pages: Some("ui/pages".to_string()),
            public: "public".to_string(),
            navigation: "spa".to_string(),
            rpc_path: "/_lyn/rpc".to_string(),
            bootstrap: None,
            migrations: "database/migrations".to_string(),
        }
    }
}

impl LynConfig {
    pub fn load(project_dir: &Path) -> Self {
        let cfg_path = project_dir.join("lyn.json");
        let Ok(raw) = fs::read_to_string(&cfg_path) else {
            return Self::default();
        };
        let Ok(json) = Json::parse(&raw) else {
            return Self::default();
        };
        let mut cfg = Self::default();
        if let Some(srcs) = json.get("sources").and_then(Json::as_object) {
            cfg.sources.clear();
            for (k, v) in srcs {
                if let Some(ns) = v.as_str() {
                    cfg.sources.insert(k.clone(), ns.to_string());
                }
            }
        }
        if let Some(c) = json.get("cache").and_then(Json::as_str) {
            cfg.cache = c.to_string();
        }
        if let Some(p) = json.get("pages") {
            match p {
                Json::Bool(false) => cfg.pages = None,
                Json::Str(s) => cfg.pages = Some(s.clone()),
                _ => {}
            }
        }
        if let Some(pub_dir) = json.get("public").and_then(Json::as_str) {
            cfg.public = pub_dir.to_string();
        }
        if let Some(nav) = json.get("navigation").and_then(Json::as_str) {
            cfg.navigation = nav.to_string();
        }
        if let Some(rpc) = json.get("rpc_path").and_then(Json::as_str) {
            cfg.rpc_path = rpc.to_string();
        }
        if let Some(boot) = json.get("bootstrap").and_then(Json::as_str) {
            cfg.bootstrap = Some(boot.to_string());
        }
        if let Some(m) = json.get("migrations").and_then(Json::as_str) {
            cfg.migrations = m.to_string();
        }
        cfg
    }
}

#[derive(Debug, Clone)]
pub struct PageEntry {
    pub method: String,
    pub route_path: String,
    pub component: String,
    pub source_file: String,
    /// It has browser code of its own
    pub is_interactive: bool,
}

#[derive(Debug, Clone)]
pub struct EndpointEntry {
    pub method: String,
    pub path: String,
    pub fn_name: String,
    pub source_file: String,
}

#[derive(Debug, Clone)]
pub struct DiscoveredPermission {
    pub key: String,
    pub label: Option<String>,
    pub group: Option<String>,
    pub source_file: String,
}

/// A function that browsers can call.
#[derive(Debug, Clone)]
pub struct ServerFn {
    pub name: String,
    pub source_file: String,
    pub service: Option<String>,
}

/// What is in a project, for `lynrs check`, `lynrs list` and Studio.
#[derive(Debug, Clone)]
pub struct CompiledProject {
    pub config: LynConfig,
    pub files: Vec<String>,
    pub pages: Vec<PageEntry>,
    pub endpoints: Vec<EndpointEntry>,
    pub rpcs: Vec<ServerFn>,
    pub permissions: Vec<DiscoveredPermission>,
    pub services: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl CompiledProject {
    pub fn scan_and_compile(dir: impl AsRef<Path>) -> Self {
        let dir = dir.as_ref();
        let config = LynConfig::load(dir);
        let app = crate::native::codegen::translate(crate::native::run::sources(dir, &config), &crate::native::run::pages_dir(&config));
        let file = |i: usize| app.files[i].path.clone();
        let funcs = || app.files.iter().flat_map(|f| f.funcs.iter().map(move |x| (f, x)));

        let mut permissions: Vec<DiscoveredPermission> = Vec::new();
        let mut services: Vec<String> = Vec::new();
        for (f, func) in funcs() {
            for p in &func.directives.permissions {
                if !permissions.iter().any(|e| e.key == p.key) {
                    permissions.push(DiscoveredPermission { key: p.key.clone(), label: p.label.clone(), group: p.group.clone(), source_file: f.path.clone() });
                }
            }
            services.extend(func.directives.service.iter().filter(|s| !services.contains(s)).cloned().collect::<Vec<_>>());
        }
        Self {
            pages: app
                .pages
                .iter()
                .map(|p| PageEntry {
                    method: p.method.clone(),
                    route_path: p.path.clone(),
                    component: p.name.clone(),
                    source_file: file(p.file),
                    is_interactive: app.scripts.iter().any(|s| s.0 == p.name),
                })
                .collect(),
            endpoints: app.endpoints.iter().map(|e| EndpointEntry { method: e.method.clone(), path: e.path.clone(), fn_name: e.name.clone(), source_file: file(e.file) }).collect(),
            rpcs: app
                .rpcs
                .iter()
                .map(|(name, i)| ServerFn {
                    name: name.clone(),
                    source_file: file(*i),
                    service: app.files[*i].funcs.iter().find(|f| f.name == *name).and_then(|f| f.directives.service.clone()),
                })
                .collect(),
            files: app.files.iter().map(|f| f.path.clone()).collect(),
            permissions,
            services,
            diagnostics: app.problems,
            config,
        }
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.severity == DiagnosticSeverity::Error)
    }
}

pub(crate) fn collect_lynrs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str == "target" || name_str == "node_modules" {
            continue;
        }
        if p.is_dir() {
            collect_lynrs_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("lynrs") {
            out.push(p);
        }
    }
}

pub fn infer_route_from_file(rel: &str, pages_prefix: &str) -> String {
    let prefix = format!("{}/", pages_prefix.trim_matches('/'));
    let stripped = if rel.to_ascii_lowercase().starts_with(&prefix.to_ascii_lowercase()) {
        &rel[prefix.len()..]
    } else {
        rel
    };
    let no_ext = stripped.strip_suffix(".lynrs").unwrap_or(stripped);
    let mut segs: Vec<String> = Vec::new();
    for seg in no_ext.split('/') {
        let lower = seg.to_ascii_lowercase();
        if lower == "index" {
            continue;
        }
        if seg.starts_with('[') && seg.ends_with(']') && seg.len() > 2 {
            let name = &seg[1..seg.len() - 1];
            segs.push(match name.strip_prefix("...") {
                Some(rest) if !rest.is_empty() => format!("{{{}*}}", rest),
                _ => format!("{{{}}}", name),
            });
        } else {
            segs.push(lower.replace('_', "-"));
        }
    }
    if segs.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", segs.join("/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn infers_file_based_routes() {
        assert_eq!(infer_route_from_file("ui/pages/index.lynrs", "ui/pages"), "/");
        assert_eq!(infer_route_from_file("ui/pages/about.lynrs", "ui/pages"), "/about");
        assert_eq!(
            infer_route_from_file("ui/pages/products/[slug].lynrs", "ui/pages"),
            "/products/{slug}"
        );
        assert_eq!(infer_route_from_file("ui/pages/docs/[...path].lynrs", "ui/pages"), "/docs/{path*}");
    }
}
