//! `lyn.json`, the source files of a project, the addresses of its pages folder, and what is in a project.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::compiler::diagnostics::{Diagnostic, DiagnosticSeverity};
use crate::compiler::source_file;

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
    /// The extension of the source files that the generators write: `lynrs` or `lrs`. Both are read
    pub extension: &'static str,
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
    /// `cache` as lyn.json has it, when that can't be used: `lynrs clear` says so
    pub(crate) cache_given: Option<String>,
    /// A line for each old name that this project still uses, which says the new one, and for each key that isn't one
    pub notices: Vec<String>,
    /// What is wrong in lyn.json, when the defaults can stand in for it: `lynrs check` fails until it is right
    pub problems: Vec<Diagnostic>,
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
            extension: source_file::EXTENSIONS[0],
            public: "public".to_string(),
            navigation: "spa".to_string(),
            rpc_path: "/_lyn/rpc".to_string(),
            bootstrap: None,
            database: None,
            migrations: "database/migrations".to_string(),
            port: None,
            cache_given: None,
            notices: Vec::new(),
            problems: Vec::new(),
        }
    }
}

impl LynConfig {
    /// What lyn.json says, and the defaults for what it doesn't say or says wrong.
    pub fn load(project_dir: &Path) -> Self {
        crate::native::settings::read(project_dir).0
    }

    /// Says when the database is still where it was.
    pub(crate) fn look_for_old_database(&mut self, project_dir: &Path) {
        if self.database.is_none() && self.database_file(project_dir) == OLD_DATABASE {
            self.notices.push(format!("{0} is now {1}: move it there, or say \"database\": \"{0}\" in lyn.json", OLD_DATABASE, DEFAULT_DATABASE));
        }
    }

    /// The app's SQLite file: what lyn.json says, else `database/app.sqlite`, else the `app.db` that an older project has.
    pub fn database_file(&self, project_dir: &Path) -> String {
        match &self.database {
            Some(d) => d.clone(),
            None if !project_dir.join(DEFAULT_DATABASE).exists() && project_dir.join(OLD_DATABASE).is_file() => OLD_DATABASE.into(),
            None => DEFAULT_DATABASE.into(),
        }
    }

    /// The file that a setting names: `data/shop.sqlite`, also as an address (`sqlite:data/shop.sqlite`,
    /// `sqlite:///srv/shop.sqlite`, `file:...`). An address of another database is refused, never the name of a new file.
    /// The error doesn't repeat it, as there may be a password in it.
    pub(crate) fn sqlite_file(named: &str) -> Result<String, String> {
        const OTHERS: &[&str] = &["postgres", "postgresql", "pgsql", "mysql", "mariadb", "mssql", "sqlsrv", "sqlserver", "oracle", "mongodb", "redis"];
        let named = named.trim();
        // (one letter before the colon is a drive of Windows)
        let Some((scheme, rest)) = named.split_once(':').filter(|(s, _)| s.len() > 1 && s.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c))) else {
            return Ok(named.to_string());
        };
        let scheme = scheme.to_ascii_lowercase();
        if ["sqlite", "sqlite3", "file"].contains(&scheme.as_str()) {
            let file = rest.strip_prefix("//").unwrap_or(rest);
            if file.contains('?') {
                return Err(format!("options behind a ? aren't read: {}:{}", scheme, file.split('?').next().unwrap_or("")));
            }
            return if file.is_empty() { Err("it names no file".into()) } else { Ok(file.to_string()) };
        }
        if rest.starts_with("//") || OTHERS.contains(&scheme.as_str()) {
            return Err(format!("Lyn Rust works with SQLite, not with {}: give the path of a file", scheme));
        }
        Ok(named.to_string())
    }

    /// Links load the next page in the background.
    pub fn is_spa(&self) -> bool {
        self.navigation == "spa"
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
        let (config, stops) = crate::native::settings::read(dir);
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
            diagnostics: stops.into_iter().chain(config.problems.iter().cloned()).chain(app.problems).collect(),
            config,
        }
    }

    pub fn has_errors(&self) -> bool {
        self.diagnostics.iter().any(|d| d.severity == DiagnosticSeverity::Error)
    }
}

pub(crate) fn collect_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str.starts_with('.') || name_str == "target" || name_str == "node_modules" {
            continue;
        }
        if p.is_dir() {
            collect_sources(&p, out);
        } else if source_file::is(&name_str) {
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
    let mut segs: Vec<String> = Vec::new();
    for seg in source_file::bare(stripped).split('/') {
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

/// `my-shop` as "My Shop".
pub(crate) fn app_title(folder: &str) -> String {
    let words: Vec<String> = folder
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or(String::new(), |f| f.to_uppercase().collect::<String>() + c.as_str())
        })
        .collect();
    if words.is_empty() { "Lyn App".into() } else { words.join(" ") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_standard_keys_and_the_old_ones() {
        let dir = crate::temp::Temp::new("lyn_config");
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
        // The defaults stand in for values of a wrong kind (native::settings says more)
        let c = load(r#"{"name": 3, "sources": 3, "pages": 3, "components": null, "navigation": [], "database": {}, "port": 70000, "more": 1}"#);
        assert_eq!((c.name.as_deref(), c.pages.as_deref(), c.components.as_str(), c.port, c.is_spa()), (None, Some("ui/pages"), "ui/components", None, true));
        assert_eq!((c.problems.len(), c.sources.len(), c.notices.len()), (5, 1, 1), "{:?}", c.problems);
        let c = load("not json");
        assert_eq!((c.pages.as_deref(), c.port), (Some("ui/pages"), None));
        // What stands in the way of a build, and what only says something
        let wrong = |text: &str| { load(text); CompiledProject::scan_and_compile(&dir).has_errors() };
        assert_eq!([wrong("not json"), wrong(r#"{"port": "x"}"#), wrong(r#"{"more": 1}"#), wrong("{}")], [true, true, false, false]);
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
        // (one of another folder, and one of another case, as macOS has it)
        assert_eq!(infer_route_from_file("app/about.lynrs", "ui/pages"), "/app/about");
        assert_eq!(infer_route_from_file("UI/Pages/about.lynrs", "/ui/pages/"), "/about");
    }
}
