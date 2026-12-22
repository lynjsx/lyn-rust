//! `lyn.json`, the `.lynrs` files of a project, the addresses of its pages folder, and what is in a project.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::compiler::diagnostics::{Diagnostic, DiagnosticSeverity};
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct LynConfig {
    /// The app's name: the Admin Console's title has it
    pub name: Option<String>,
    /// The source folders. Rust has no namespace to give them: what each one maps to isn't used
    pub sources: BTreeMap<String, String>,
    pub cache: String,
    pub pages: Option<String>,
    /// Where `lynrs ui:add` and Studio's UI kit put components
    pub components: String,
    pub public: String,
    /// `spa` or `mpa`
    pub navigation: String,
    pub rpc_path: String,
    pub bootstrap: Option<String>,
    /// The app's SQLite file, when lyn.json names one: `database_file()` says which it is otherwise
    pub database: Option<String>,
    /// The folder with the `.sql` files of `lynrs migrate`
    pub migrations: String,
    pub port: Option<u16>,
    /// A line for each old name that this project still uses, which says the new one
    pub notices: Vec<String>,
}

/// Where a new app has its database.
pub const DEFAULT_DATABASE: &str = "database/app.sqlite";
/// Where it was before every port of Lyn had the same folders.
const OLD_DATABASE: &str = "app.db";

impl Default for LynConfig {
    fn default() -> Self {
        let mut sources = BTreeMap::new();
        sources.insert("ui".to_string(), String::new());
        Self {
            name: None,
            sources,
            cache: ".lyn-cache".to_string(),
            pages: Some("ui/pages".to_string()),
            components: "ui/components".to_string(),
            public: "public".to_string(),
            navigation: "spa".to_string(),
            rpc_path: "/_lyn/rpc".to_string(),
            bootstrap: None,
            database: None,
            migrations: "database/migrations".to_string(),
            port: None,
            notices: Vec::new(),
        }
    }
}

impl LynConfig {
    pub fn load(project_dir: &Path) -> Self {
        let mut cfg = Self::default();
        if let Ok(json) = fs::read_to_string(project_dir.join("lyn.json")).map_err(drop).and_then(|raw| Json::parse(&raw).map_err(drop)) {
            cfg.read(&json);
        }
        if cfg.database_file(project_dir) == OLD_DATABASE && cfg.database.is_none() {
            cfg.notices.push(format!("{0} is now {1}: move it there, or say \"database\": \"{0}\" in lyn.json", OLD_DATABASE, DEFAULT_DATABASE));
        }
        cfg
    }

    /// The app's SQLite file: what lyn.json says, else `database/app.sqlite`, else the `app.db` that an older project has.
    pub fn database_file(&self, project_dir: &Path) -> String {
        match &self.database {
            Some(d) => d.clone(),
            None if !project_dir.join(DEFAULT_DATABASE).exists() && project_dir.join(OLD_DATABASE).is_file() => OLD_DATABASE.into(),
            None => DEFAULT_DATABASE.into(),
        }
    }

    /// Links load the next page in the background.
    pub fn is_spa(&self) -> bool {
        self.navigation == "spa"
    }

    fn read(&mut self, json: &Json) {
        let cfg = self;
        cfg.name = json.get("name").and_then(Json::as_str).map(|n| n.trim().to_string()).filter(|n| !n.is_empty());
        if let Some(c) = json.get("components").and_then(Json::as_str) {
            cfg.components = c.to_string();
        }
        cfg.database = json.get("database").and_then(Json::as_str).filter(|d| !d.is_empty()).map(str::to_string);
        cfg.port = json.get("port").and_then(Json::as_i64).and_then(|p| u16::try_from(p).ok()).filter(|p| *p > 0);
        // (a list gives the folders alone)
        if let Some(list) = json.get("sources").and_then(Json::as_array) {
            cfg.sources = list.iter().filter_map(Json::as_str).map(|s| (s.to_string(), String::new())).collect();
        }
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
            cfg.navigation = if nav.eq_ignore_ascii_case("spa") { "spa" } else { "mpa" }.to_string();
            if nav.eq_ignore_ascii_case("ssr") {
                cfg.notices.push("lyn.json: \"navigation\": \"ssr\" is now \"mpa\" (both work)".into());
            }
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
    fn reads_the_standard_keys_and_the_old_ones() {
        let dir = std::env::temp_dir().join(format!("lyn_config_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("database")).unwrap();
        let load = |text: &str| {
            fs::write(dir.join("lyn.json"), text).unwrap();
            LynConfig::load(&dir)
        };
        let c = load("{}");
        assert_eq!((c.pages.as_deref(), c.components.as_str(), c.database_file(&dir).as_str(), c.port), (Some("ui/pages"), "ui/components", "database/app.sqlite", None));
        assert!(c.is_spa() && c.name.is_none() && c.notices.is_empty());
        let c = load(r#"{"name": "My app", "sources": ["ui", "more"], "components": "ui/parts", "navigation": "mpa", "database": "data/x.sqlite", "port": 9000}"#);
        assert_eq!((c.name.as_deref(), c.components.as_str(), c.database_file(&dir).as_str(), c.port), (Some("My app"), "ui/parts", "data/x.sqlite", Some(9000)));
        assert!(!c.is_spa() && c.sources.len() == 2 && c.notices.is_empty());
        let c = load(r#"{"pages": false, "rpc_path": "/calls"}"#);
        assert_eq!((c.pages.as_deref(), c.rpc_path.as_str()), (None, "/calls"));
        // Values of a wrong kind are the defaults here; `lynrs` has said what is wrong with them before (native::settings)
        let c = load(r#"{"name": 3, "sources": 3, "pages": 3, "components": null, "navigation": [], "database": {}, "port": 70000, "more": 1}"#);
        assert_eq!((c.name.as_deref(), c.pages.as_deref(), c.components.as_str(), c.port, c.is_spa()), (None, Some("ui/pages"), "ui/components", None, true));
        let c = load("not json");
        assert_eq!((c.pages.as_deref(), c.port), (Some("ui/pages"), None));
        // Old: "ssr", and a database beside lyn.json. One line for each
        fs::write(dir.join("app.db"), "").unwrap();
        let c = load(r#"{"sources": {"ui": "app"}, "navigation": "SSR"}"#);
        assert_eq!(c.database_file(&dir), "app.db");
        assert!(!c.is_spa() && c.notices.len() == 2, "{:?}", c.notices);
        assert!(c.notices[0].contains("\"mpa\"") && c.notices[1].contains("database/app.sqlite"), "{:?}", c.notices);
        // (the new one is there: the old one isn't looked at)
        fs::write(dir.join("database/app.sqlite"), "").unwrap();
        let c = load("{}");
        assert_eq!((c.database_file(&dir).as_str(), c.notices.len()), ("database/app.sqlite", 0));
        fs::remove_dir_all(&dir).unwrap();
    }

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
