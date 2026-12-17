//! Lyn-Rust project loader (`lyn.json`), `.lynrs` file discovery, file-based routing,
//! cross-file diagnostics, and `.lyn-cache/` incremental compilation manifest.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::compiler::compiler::{
    compile_source_with_externals, scan_server_fn_names, CompiledFile, DiscoveredPermission,
    FunctionMeta,
};
use crate::compiler::directives::AdminDirective;
use crate::compiler::jsx_parser::Diagnostic;
use crate::crypto::sha256_hex;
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
    /// One of the bundled example apps, whose server functions are compiled into `lynrs` (see src/demo)
    pub demo: Option<String>,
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
            demo: None,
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
        cfg.demo = json.get("demo").and_then(Json::as_str).map(str::to_string);
        cfg
    }
}

#[derive(Debug, Clone)]
pub struct PageEntry {
    pub method: String,
    pub route_path: String,
    pub component: String,
    pub source_file: String,
    pub is_layout: bool,
    pub is_not_found: bool,
    pub is_interactive: bool,
}

#[derive(Debug, Clone)]
pub struct EndpointEntry {
    pub method: String,
    pub path: String,
    pub fn_name: String,
    pub source_file: String,
    pub auth_ability: Option<String>,
    pub service: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AdminEntry {
    pub fn_name: String,
    pub source_file: String,
    pub directive: AdminDirective,
    pub route_method: Option<String>,
    pub route_path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CompiledProject {
    pub root: PathBuf,
    pub config: LynConfig,
    pub files: Vec<CompiledFile>,
    pub pages: Vec<PageEntry>,
    pub endpoints: Vec<EndpointEntry>,
    pub rpcs: Vec<(String, String, Option<String>)>, // (fn_name, file, service)
    pub permissions: Vec<DiscoveredPermission>,
    pub admin_entries: Vec<AdminEntry>,
    pub services: Vec<String>,
    pub diagnostics: Vec<Diagnostic>,
}

impl CompiledProject {
    pub fn scan_and_compile(project_dir: impl AsRef<Path>) -> Self {
        let root = project_dir.as_ref().to_path_buf();
        let config = LynConfig::load(&root);
        let mut lynrs_files = Vec::new();

        for src_dir in config.sources.keys() {
            let full = root.join(src_dir);
            collect_lynrs_files(&full, &mut lynrs_files);
        }
        if lynrs_files.is_empty() {
            collect_lynrs_files(&root, &mut lynrs_files);
        }
        lynrs_files.sort();

        let mut files = Vec::new();
        let mut pages = Vec::new();
        let mut endpoints = Vec::new();
        let mut rpcs = Vec::new();
        let mut permissions: Vec<DiscoveredPermission> = Vec::new();
        let mut admin_entries = Vec::new();
        let mut services: Vec<String> = Vec::new();
        let mut diagnostics = Vec::new();

        let pages_prefix = config.pages.clone().unwrap_or_else(|| "ui/pages".to_string());

        // Pre-pass: load all `.lynrs` sources and collect cross-file server RPC names
        let mut loaded: Vec<(String, String)> = Vec::new();
        let mut project_server_fns: BTreeSet<String> = BTreeSet::new();
        for abs_path in &lynrs_files {
            let rel = abs_path
                .strip_prefix(&root)
                .unwrap_or(abs_path)
                .to_string_lossy()
                .replace('\\', "/");
            if let Ok(source) = fs::read_to_string(abs_path) {
                for name in scan_server_fn_names(&source) {
                    project_server_fns.insert(name);
                }
                loaded.push((rel, source));
            }
        }

        let mut all_called_rpcs: BTreeSet<String> = BTreeSet::new();

        for (rel, source) in loaded {
            let cf = compile_source_with_externals(&source, &rel, &project_server_fns);
            diagnostics.extend(cf.diagnostics.iter().cloned());
            for rpc in &cf.server_rpcs {
                all_called_rpcs.insert(rpc.clone());
            }

            for p in &cf.permissions {
                if !permissions.iter().any(|e| e.key == p.key) {
                    permissions.push(p.clone());
                }
            }

            let in_pages = is_in_pages_dir(&rel, &pages_prefix);

            // A file of the pages folder has one page: what has a #[route], or the component named after the file
            let routed = cf.functions.iter().any(|f| f.is_component && f.directives.route.is_some());
            let comps: Vec<&FunctionMeta> = cf.functions.iter().filter(|f| f.is_component).collect();
            let stem = Path::new(&rel).file_stem().and_then(|s| s.to_str()).unwrap_or("").replace(['_', '-', '[', ']'], "").to_ascii_lowercase();
            let the_page = match comps.as_slice() {
                _ if routed => None,
                [one] => Some(one.name.clone()),
                many => many.iter().find(|f| f.name.to_ascii_lowercase() == stem).map(|f| f.name.clone()),
            };

            for func in &cf.functions {
                if let Some(svc) = &func.directives.service {
                    if !services.contains(svc) {
                        services.push(svc.clone());
                    }
                }
                if let Some(adm) = &func.directives.admin {
                    admin_entries.push(AdminEntry {
                        fn_name: func.name.clone(),
                        source_file: rel.clone(),
                        directive: adm.clone(),
                        route_method: func.directives.route.as_ref().map(|r| r.method.clone()),
                        route_path: func.directives.route.as_ref().map(|r| r.path.clone()),
                    });
                }

                if func.is_component {
                    let lower_file = Path::new(&rel)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let is_layout = lower_file == "layout";
                    let is_not_found = lower_file == "not_found" || lower_file == "notfound";

                    if let Some(rt) = &func.directives.route {
                        pages.push(PageEntry {
                            method: rt.method.clone(),
                            route_path: rt.path.clone(),
                            component: func.name.clone(),
                            source_file: rel.clone(),
                            is_layout,
                            is_not_found,
                            is_interactive: func.is_interactive,
                        });
                    } else if in_pages && the_page.as_deref() == Some(func.name.as_str()) {
                        let inferred = infer_route_from_file(&rel, &pages_prefix);
                        pages.push(PageEntry {
                            method: "GET".to_string(),
                            route_path: inferred,
                            component: func.name.clone(),
                            source_file: rel.clone(),
                            is_layout,
                            is_not_found,
                            is_interactive: func.is_interactive,
                        });
                    }
                } else {
                    if let Some(rt) = &func.directives.route {
                        endpoints.push(EndpointEntry {
                            method: rt.method.clone(),
                            path: rt.path.clone(),
                            fn_name: func.name.clone(),
                            source_file: rel.clone(),
                            auth_ability: func.directives.auth.as_ref().and_then(|a| a.ability.clone()),
                            service: func.directives.service.clone(),
                        });
                    }
                }
            }

            files.push(cf);
        }

        // Collect all discovered RPCs defined in any project file (whether called locally or cross-file)
        for cf in &files {
            for func in &cf.functions {
                if !func.is_component && all_called_rpcs.contains(&func.name) {
                    if !rpcs.iter().any(|(n, _, _)| n == &func.name) {
                        rpcs.push((
                            func.name.clone(),
                            cf.source_path.clone(),
                            func.directives.service.clone(),
                        ));
                    }
                }
            }
        }

        // An app of one's own is compiled by `native`: what it can't follow is an error there
        if config.demo.is_none() {
            let all = crate::native::run::sources(&root, &config);
            let app = crate::native::codegen::translate(all, &pages_prefix);
            for p in &mut pages {
                p.is_interactive = app.scripts.iter().any(|s| s.0 == p.component);
            }
            diagnostics = app.problems;
        }

        Self {
            root,
            config,
            files,
            pages,
            endpoints,
            rpcs,
            permissions,
            admin_entries,
            services,
            diagnostics,
        }
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics
            .iter()
            .any(|d| d.severity == crate::compiler::jsx_parser::DiagnosticSeverity::Error)
    }

    pub fn components_map(&self) -> BTreeMap<String, FunctionMeta> {
        let mut map = BTreeMap::new();
        for cf in &self.files {
            for f in &cf.functions {
                if f.is_component {
                    map.insert(f.name.clone(), f.clone());
                }
            }
        }
        map
    }

    /// Writes compiled `.rs`, `.js`, and `manifest.json` into `.lyn-cache/gen/`.
    pub fn write_cache(&self) -> std::io::Result<PathBuf> {
        let cache_dir = self.root.join(&self.config.cache);
        let gen_dir = cache_dir.join("gen");
        fs::create_dir_all(&gen_dir)?;

        let mut manifest = Json::object();
        let mut entries = Json::object();

        for cf in &self.files {
            let safe_base = cf
                .source_path
                .replace('/', "_")
                .replace('\\', "_")
                .trim_end_matches(".lynrs")
                .to_string();
            let hash = &sha256_hex(cf.rs_code.as_bytes())[..10];
            let rs_file = format!("{}.{}.rs", safe_base, hash);
            fs::write(gen_dir.join(&rs_file), &cf.rs_code)?;

            let mut rec = Json::object();
            rec.insert("rs", Json::from(rs_file));
            if !cf.js_code.is_empty() {
                let js_file = format!("{}.{}.js", safe_base, hash);
                fs::write(gen_dir.join(&js_file), &cf.js_code)?;
                rec.insert("js", Json::from(js_file));
            }
            rec.insert("static", Json::Bool(cf.is_static_only()));
            entries.insert(cf.source_path.clone(), rec);
        }

        manifest.insert("version", Json::from(env!("CARGO_PKG_VERSION")));
        manifest.insert("files", entries);
        fs::write(cache_dir.join("manifest.json"), manifest.to_json_string())?;
        Ok(cache_dir)
    }

    pub fn layout_file(&self) -> Option<&CompiledFile> {
        self.pages
            .iter()
            .find(|p| p.is_layout)
            .and_then(|p| self.files.iter().find(|f| f.source_path == p.source_file))
    }

    pub fn not_found_file(&self) -> Option<&CompiledFile> {
        self.pages
            .iter()
            .find(|p| p.is_not_found)
            .and_then(|p| self.files.iter().find(|f| f.source_path == p.source_file))
    }

    pub fn file_by_path(&self, rel: &str) -> Option<&CompiledFile> {
        self.files.iter().find(|f| f.source_path == rel)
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

fn is_in_pages_dir(rel: &str, pages_prefix: &str) -> bool {
    let p_lower = pages_prefix.trim_matches('/').to_ascii_lowercase();
    let r_lower = rel.to_ascii_lowercase();
    r_lower.starts_with(&format!("{}/", p_lower))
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
            segs.push(format!("{{{}}}", &seg[1..seg.len() - 1]));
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
    }
}
