//! Semantic Z-Index Layer Manager (SSR + browser `rust.js` parity) and Shareable UI Kit
//! (`DataTable`, `Pagination`, `VirtualList`, `CrudPanel`, `Modal`, `.lyn-ui.json` bundles, CRUD generator).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::compiler::{LynConfig, source_file};
use crate::json::Json;
use crate::sync::Held;

pub(crate) mod crud;
pub mod remote;

pub use crud::Crud;

/// What a bundle says it is: the same in every port of Lyn.
pub const BUNDLE_SCHEMA: &str = "lyn-ui/v1";
/// What this port wrote until 0.3
const OLD_BUNDLE_FORMAT: &str = "lyn-ui-v1";

pub const Z_LAYERS: &[(&str, i32)] = &[
    ("base", 0),
    ("sticky", 100),
    ("dropdown", 200),
    ("overlay", 300),
    ("drawer", 400),
    ("modal", 500),
    ("popover", 600),
    ("toast", 700),
    ("tooltip", 800),
];

#[derive(Clone, Default)]
pub struct ZIndex {
    stacks: Arc<Mutex<BTreeMap<String, i32>>>,
}

impl ZIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn base_for(layer: &str) -> i32 {
        let lower = layer.to_ascii_lowercase();
        Z_LAYERS
            .iter()
            .find(|(n, _)| *n == lower)
            .map(|(_, v)| *v)
            .unwrap_or(0)
    }

    pub fn get(layer: &str, offset: i32) -> i32 {
        Self::base_for(layer) + offset
    }

    pub fn next(&self, layer: &str) -> i32 {
        let key = layer.to_ascii_lowercase();
        let base = if Self::base_for(&key) == 0 && key != "base" { 500 } else { Self::base_for(&key) };
        let mut stacks = self.stacks.lock().held();
        let cur = stacks.entry(key).or_insert(0);
        *cur += 1;
        base + *cur
    }

    pub fn current(&self, layer: &str) -> i32 {
        let key = layer.to_ascii_lowercase();
        let base = if Self::base_for(&key) == 0 && key != "base" { 500 } else { Self::base_for(&key) };
        let stacks = self.stacks.lock().held();
        base + stacks.get(&key).copied().unwrap_or(0)
    }

    pub fn release(&self, layer: &str) -> i32 {
        let key = layer.to_ascii_lowercase();
        let base = if Self::base_for(&key) == 0 && key != "base" { 500 } else { Self::base_for(&key) };
        let mut stacks = self.stacks.lock().held();
        let cur = stacks.entry(key).or_insert(0);
        if *cur > 0 {
            *cur -= 1;
        }
        base + *cur
    }
}

#[derive(Debug, Clone)]
pub struct BuiltinUiComponent {
    pub name: &'static str,
    pub version: &'static str,
    pub category: &'static str,
    pub description: &'static str,
    pub tags: &'static [&'static str],
    pub source: &'static str,
}

pub const BUILTIN_COMPONENTS: &[BuiltinUiComponent] = &[
    BuiltinUiComponent {
        name: "DataTable",
        version: "1.0.0",
        tags: &["table", "search", "data"],
        category: "Data",
        description: "Sortable, searchable data table component with zero JS overhead when static.",
        source: r#"use lyn::core::Node;

pub fn DataTable(title: &str) -> Node {
    let mut query = state("");
    return (
        <section class="lyn-card">
            <header class="lyn-row">
                <h3>{title}</h3>
                <input value={query} onInput={|e| query = e.target.value} placeholder="Filter rows..." />
            </header>
            <p class="muted">Active filter: {query}</p>
        </section>
    );
}
"#,
    },
    BuiltinUiComponent {
        name: "Pagination",
        version: "1.0.0",
        tags: &["pages", "navigation"],
        category: "Navigation",
        description: "Reactive page stepper with prev/next buttons and page counter.",
        source: r#"use lyn::core::Node;

pub fn Pagination(total_pages: i64) -> Node {
    let mut page = state(1);
    return (
        <nav class="lyn-pagination">
            <button onClick={|| page = max(1, page - 1)}>Prev</button>
            <span>Page {page} of {total_pages}</span>
            <button onClick={|| page = min(total_pages, page + 1)}>Next</button>
        </nav>
    );
}
"#,
    },
    BuiltinUiComponent {
        name: "VirtualList",
        version: "1.0.0",
        tags: &["list", "performance"],
        category: "Performance",
        description: "Windowed list container for large datasets.",
        source: r#"use lyn::core::Node;

pub fn VirtualList(label: &str) -> Node {
    let mut offset = state(0);
    return (
        <div class="lyn-virtual-list" data-offset={offset}>
            <div class="lyn-row">
                <strong>{label}</strong>
                <button onClick={|| offset += 25}>Load next window</button>
            </div>
        </div>
    );
}
"#,
    },
    BuiltinUiComponent {
        name: "CrudPanel",
        version: "1.0.0",
        tags: &["form", "admin", "permission"],
        category: "Admin",
        description: "Reusable Create/Edit/Delete panel with RBAC permission gates.",
        source: r#"use lyn::core::Node;

#[permission("records.manage", label = "Manage Records", group = "Records")]
pub fn CrudPanel(resource: &str) -> Node {
    let mut draft = state("");
    let mut status = state("Ready");
    return (
        <section class="lyn-card" permission="records.manage">
            <h3>{resource}</h3>
            <input value={draft} onInput={|e| draft = e.target.value} placeholder="New entry title..." />
            <button onClick={|| { status = draft; draft = ""; }}>Save</button>
            <p>{status}</p>
        </section>
    );
}
"#,
    },
    BuiltinUiComponent {
        name: "Modal",
        version: "1.0.0",
        tags: &["dialog", "overlay"],
        category: "Overlay",
        description: "Accessible dialog overlay using Lyn's semantic Z-Index manager.",
        source: r#"use lyn::core::Node;

pub fn Modal(title: &str) -> Node {
    let mut open = state(false);
    return (
        <div>
            <button onClick={|| open = true}>Open {title}</button>
            <div class="lyn-modal" data-open={open}>
                <header>
                    <h4>{title}</h4>
                    <button onClick={|| open = false}>Close</button>
                </header>
            </div>
        </div>
    );
}
"#,
    },
];

/// A folder of lyn.json that something is written to: one of the project's own.
pub fn inside<'a>(key: &str, folder: &'a str) -> Result<&'a Path, String> {
    let path = Path::new(folder);
    if folder.is_empty() || !path.components().all(|c| matches!(c, std::path::Component::Normal(_) | std::path::Component::CurDir)) {
        return Err(format!("lyn.json: \"{}\": {:?} is not a folder of the project, so nothing is written there", key, folder));
    }
    Ok(path)
}

pub struct UiKit;

impl UiKit {
    pub fn list() -> &'static [BuiltinUiComponent] {
        BUILTIN_COMPONENTS
    }

    pub fn find(name: &str) -> Option<&'static BuiltinUiComponent> {
        BUILTIN_COMPONENTS
            .iter()
            .find(|c| c.name.eq_ignore_ascii_case(name))
    }

    /// The folder for components: `"components"` in lyn.json.
    pub fn folder(project_dir: &Path) -> PathBuf {
        project_dir.join(LynConfig::load(project_dir).components)
    }

    /// Where a component goes in a project: the file that it has there with either extension, else a new one with the
    /// project's.
    pub fn place(project_dir: &Path, name: &str) -> PathBuf {
        let config = LynConfig::load(project_dir);
        source_file::target(&project_dir.join(config.components), name, config.extension)
    }

    pub fn add_to_project(project_dir: &Path, name: &str, force: bool) -> Result<String, String> {
        inside("components", &crate::native::settings::load_or_say(project_dir)?.components)?;
        let comp = Self::find(name).ok_or_else(|| format!("Unknown UI Kit component '{}'", name))?;
        let dest = Self::place(project_dir, comp.name);
        write_component(&dest, comp.source, force)?;
        Ok(dest.to_string_lossy().into_owned())
    }

    /// A bundle to share: the source of a component's file, with what it is. `about` can have `name`, `version`, `author`
    /// and `description`.
    pub fn export(file: &Path, about: &Json) -> Result<Json, String> {
        let source = fs::read_to_string(file).map_err(|e| format!("{}: {}", file.display(), e))?;
        let found = components_of(&file.to_string_lossy(), &source);
        if found.is_empty() {
            return Err(format!("{} has no component", file.display()));
        }
        Self::bundle(&file.file_stem().unwrap_or_default().to_string_lossy(), source, found, about)
    }

    /// The same for a file of a project, by its path there: the bundle names the project's other components that it uses,
    /// under `requires`.
    pub fn export_of(project_dir: &Path, rel: &str, about: &Json) -> Result<Json, String> {
        let mut bundle = Self::export(&project_dir.join(rel), about)?;
        let graph = crate::native::graph::graph(project_dir);
        let list = |j: &Json, k: &str| j.get(k).and_then(Json::as_array).unwrap_or_default().to_vec();
        let text = |j: &Json, k: &str| j.get(k).and_then(Json::as_str).unwrap_or("").to_string();
        let (own, others): (Vec<Json>, Vec<Json>) = list(&graph, "components").into_iter().partition(|c| text(c, "file") == rel);
        let used: Vec<String> = own.iter().flat_map(|c| list(c, "renders")).map(|r| text(&r, "component")).collect();
        let needs: std::collections::BTreeSet<String> = others.iter().filter(|c| used.contains(&text(c, "id"))).map(|c| text(c, "name")).collect();
        if !needs.is_empty() {
            bundle.insert("requires", Json::from(needs.into_iter().collect::<Vec<_>>()));
        }
        Ok(bundle)
    }

    fn bundle(name: &str, source: String, components: Vec<String>, about: &Json) -> Result<Json, String> {
        let text = |k: &str| about.get(k).and_then(Json::as_str).map(str::trim).filter(|s| !s.is_empty());
        let name = component_name(text("name").unwrap_or(name))?;
        Ok(Json::from_pairs([
            ("schema", Json::from(BUNDLE_SCHEMA)),
            ("name", Json::from(name.as_str())),
            ("version", Json::from(text("version").unwrap_or("1.0.0"))),
            ("description", Json::from(text("description").map_or_else(|| format!("Shareable Lyn UI component ({})", name), str::to_string))),
            ("author", Json::from(text("author").unwrap_or(""))),
            ("license", Json::from("MIT")),
            ("tags", Json::from(vec!["lyn-ui"])),
            ("components", Json::from(components)),
            ("source", Json::from(source)),
        ]))
    }

    /// Writes the bundle of a component of the project, or of the kit, to a file.
    pub fn export_bundle(project_dir: &Path, name: &str, out_path: &Path) -> Result<String, String> {
        let own = Some(project_dir.join(name)).filter(|p| source_file::is(name) && p.is_file()); // (named by its file)
        let file = own.unwrap_or_else(|| Self::place(project_dir, name));
        let bundle = match Self::find(name).filter(|_| !file.is_file()) {
            Some(c) => Self::bundle(c.name, c.source.into(), vec![c.name.into()], &Json::from_pairs([("version", Json::from(c.version)), ("description", Json::from(c.description))])),
            None => Self::export_of(project_dir, &file.strip_prefix(project_dir).unwrap_or(&file).to_string_lossy().replace('\\', "/"), &Json::Null),
        }?;
        fs::write(out_path, bundle.to_json_string()).map_err(|e| format!("{}: {}", out_path.display(), e))?;
        Ok(out_path.to_string_lossy().into_owned())
    }

    /// Installs the component of a bundle's text. It must be one that the compiler can read; nothing is written otherwise.
    pub fn install_text(project_dir: &Path, bundle: &str, force: bool) -> Result<String, String> {
        let json = Json::parse(bundle).map_err(|e| format!("Invalid .lyn-ui.json bundle: {}", e))?;
        let text = |k: &str| json.get(k).and_then(Json::as_str).unwrap_or("");
        if text("schema") != BUNDLE_SCHEMA && text("format") != OLD_BUNDLE_FORMAT {
            return Err(format!("This isn't a UI bundle: its \"schema\" isn't {}", BUNDLE_SCHEMA));
        }
        let name = component_name(text("name"))?;
        if text("source").trim().is_empty() {
            return Err("The bundle has no \"source\"".into());
        }
        let there: Vec<String> = crate::native::run::sources(project_dir, &LynConfig::load(project_dir)).iter().flat_map(|(path, source)| components_of(path, source)).collect();
        let needs = json.get("requires").and_then(Json::as_array).unwrap_or_default().iter().filter_map(Json::as_str);
        let missing: Vec<&str> = needs.filter(|n| !there.iter().any(|t| t == n)).collect();
        if !missing.is_empty() {
            return Err(format!("{} needs {}, which this project doesn't have: install that first", name, missing.join(", ")));
        }
        install_source(project_dir, &name, text("source"), force)
    }

    pub fn install_bundle(project_dir: &Path, bundle_path: &Path, force: bool) -> Result<String, String> {
        let raw = fs::read_to_string(bundle_path).map_err(|e| format!("{}: {}", bundle_path.display(), e))?;
        Self::install_text(project_dir, &raw, force)
    }

    /// Writes a page that lists, adds, changes and deletes the rows of a table, with its migration: gives the page's path.
    pub fn generate_crud(project_dir: &Path, resource: &str, force: bool) -> Result<String, String> {
        Ok(crud::generate(project_dir, resource, &[], &CrudOptions { force, ..Default::default() })?.page)
    }

    /// The same with fields, such as `price:float`, for a table that isn't there yet: gives the files it wrote.
    pub fn generate_crud_with(project_dir: &Path, resource: &str, fields: &[String], force: bool) -> Result<Vec<String>, String> {
        Ok(crud::generate(project_dir, resource, fields, &CrudOptions { force, ..Default::default() })?.files)
    }

    /// The same, and says what it made.
    pub fn crud(project_dir: &Path, resource: &str, fields: &[String], options: &CrudOptions) -> Result<Crud, String> {
        crud::generate(project_dir, resource, fields, options)
    }
}

/// How `UiKit::crud` writes a page.
#[derive(Debug, Clone, Default)]
pub struct CrudOptions {
    /// Writes over a page that is there already
    pub force: bool,
    /// Adds `#[auth]` to the page and its functions, which have a `#[permission]` each
    pub auth: bool,
    /// For many rows: up to 10,000 of them, of which the page has 50 at a time
    pub virtual_list: bool,
}

/// `name` as the name of a component's file.
fn component_name(name: &str) -> Result<String, String> {
    let kept: String = name.trim().chars().filter(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
    if !kept.starts_with(|c: char| c.is_ascii_alphabetic()) || kept.len() > 80 || kept != name.trim() {
        return Err(format!("{:?} can't be a component's name: use letters, digits and _", name));
    }
    Ok(kept)
}

/// The components that a source has, by their names.
pub(crate) fn components_of(path: &str, source: &str) -> Vec<String> {
    crate::native::items::scan(path, source).funcs.iter().filter(|f| f.is_component()).map(|f| f.name.clone()).collect()
}

/// The most bytes that a component from elsewhere may have, in every port of Lyn. The bundled ones have a few thousand.
const MAX_SOURCE: usize = 200_000;

/// Writes a component from elsewhere, once the compiler can read it with the rest of the project.
pub(crate) fn install_source(project_dir: &Path, name: &str, source: &str, force: bool) -> Result<String, String> {
    if source.len() > MAX_SOURCE {
        return Err(format!("{} is larger than {} bytes, the most that a component to install may have", name, MAX_SOURCE));
    }
    let config = crate::native::settings::load_or_say(project_dir)?;
    inside("components", &config.components)?;
    let dest = UiKit::place(project_dir, name);
    let rel = dest.strip_prefix(project_dir).unwrap_or(&dest).to_string_lossy().replace('\\', "/");
    if components_of(&rel, source).is_empty() {
        return Err(format!("{} has no component: a `pub fn` with a capital letter that returns Node", name));
    }
    let mut all = crate::native::run::sources(project_dir, &config);
    all.retain(|(path, _)| *path != rel);
    all.push((rel.clone(), source.to_string()));
    let app = crate::native::codegen::translate(all, &crate::native::run::pages_dir(&config));
    if let Some(p) = app.problems.iter().find(|p| p.file == rel) {
        return Err(format!("{} doesn't compile, so nothing was written: line {}: {}", name, p.line, p.message));
    }
    write_component(&dest, source, force)?;
    Ok(dest.to_string_lossy().into_owned())
}

/// Writes a component's file, but never through a symbolic link: that would change a file somewhere else, even one that
/// isn't there yet.
fn write_component(path: &Path, source: &str, force: bool) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {}", path.display(), e);
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(format!("{} is a symbolic link: nothing was written", path.display()));
        }
        if !force {
            return Err(format!("{} is already there (--force writes over it)", path.display()));
        }
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(failed)?;
    }
    if force { replace(path, source) } else { create_new(path, source) }.map_err(failed)
}

/// Writes a file that may be there: all of it or nothing. (A rename replaces what is there, also when it is a link by now.)
pub(crate) fn replace(path: &Path, text: &str) -> std::io::Result<()> {
    static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let part = path.with_extension(format!("{}-{}.part", std::process::id(), COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = fs::remove_file(&part);
    create_new(&part, text).and_then(|_| fs::rename(&part, path)).inspect_err(|_| {
        let _ = fs::remove_file(&part);
    })
}

fn create_new(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    fs::OpenOptions::new().write(true).create_new(true).open(path)?.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;

    #[test]
    fn zindex_stacking_matches_runtime() {
        let z = ZIndex::new();
        assert_eq!(ZIndex::get("modal", 0), 500);
        assert_eq!(z.next("modal"), 501);
        assert_eq!(z.next("modal"), 502);
        assert_eq!(z.current("modal"), 502);
        assert_eq!(z.release("modal"), 501);
    }

    fn project(name: &str) -> Temp {
        let dir = Temp::new(&format!("lyn_ui_{name}"));
        fs::create_dir_all(dir.join("ui/pages")).unwrap();
        fs::write(dir.join("lyn.json"), "{}").unwrap();
        dir
    }

    #[test]
    fn shares_components() {
        let dir = project("share");
        UiKit::add_to_project(&dir, "modal", false).unwrap();
        assert!(UiKit::add_to_project(&dir, "Modal", false).unwrap_err().contains("already there"));
        let bundle = UiKit::export(&UiKit::place(&dir, "Modal"), &Json::from_pairs([("version", Json::from("2.0.0")), ("author", Json::from("Ann"))])).unwrap();
        for (key, value) in [("schema", "lyn-ui/v1"), ("name", "Modal"), ("version", "2.0.0"), ("author", "Ann"), ("license", "MIT")] {
            assert_eq!(bundle.get(key).and_then(Json::as_str), Some(value), "{key}");
        }
        assert_eq!(bundle.get("components"), Some(&Json::from(vec!["Modal"])));
        let text = bundle.to_json_string();
        assert!(UiKit::install_text(&dir, &text, false).unwrap_err().contains("already there"));
        UiKit::install_text(&dir, &text, true).unwrap();
        // As a file: one of the project, one of the kit that isn't in it, and none
        let file = dir.join("Shared é.lyn-ui.json");
        fs::write(UiKit::place(&dir, "Modal"), "pub fn Modal() -> Node { return (<p>mine</p>); }").unwrap();
        assert_eq!(UiKit::export_bundle(&dir, "Modal", &file).unwrap(), file.to_string_lossy());
        assert!(fs::read_to_string(&file).unwrap().contains("mine"), "the project's own, not the kit's");
        assert!(UiKit::install_bundle(&dir, &file, true).is_ok());
        UiKit::export_bundle(&dir, "DataTable", &file).unwrap();
        assert!(UiKit::install_bundle(&dir, &file, false).unwrap().ends_with("ui/components/DataTable.lynrs"));
        assert!(UiKit::export_bundle(&dir, "Nothing", &file).is_err() && UiKit::install_bundle(&dir, &dir.join("gone"), false).is_err());
        fs::write(dir.join("ui/components/helpers.lynrs"), "fn helper() {}").unwrap();
        assert!(UiKit::export(&dir.join("ui/components/helpers.lynrs"), &Json::Null).unwrap_err().contains("has no component"));
        // One that uses others of the project says so, and is installed where they are
        fs::write(UiKit::place(&dir, "Tray"), "pub fn Tray() -> Node { return (<div><Modal title=\"a\" /><Cup /><Cup /><Saucer /></div>); }\npub fn Saucer() -> Node { return (<p>-</p>); }").unwrap();
        fs::write(dir.join("ui/pages/cup.lynrs"), "pub fn Cup() -> Node { return (<p>c</p>); }").unwrap();
        let tray = UiKit::export_of(&dir, "ui/components/Tray.lynrs", &Json::Null).unwrap();
        assert_eq!((tray["requires"].to_json_string().as_str(), tray["components"].to_json_string().as_str()), (r#"["Cup","Modal"]"#, r#"["Tray","Saucer"]"#));
        assert!(bundle.get("requires").is_none() && UiKit::export_bundle(&dir, "Tray", &file).is_ok() && fs::read_to_string(&file).unwrap().contains("requires"));
        let other = project("share with");
        let install = || UiKit::install_text(&other, &tray.to_json_string(), false);
        assert_eq!(install().unwrap_err(), "Tray needs Cup, Modal, which this project doesn't have: install that first");
        UiKit::add_to_project(&other, "Modal", false).unwrap();
        assert!(install().unwrap_err().starts_with("Tray needs Cup, which") && !UiKit::place(&other, "Tray").exists());
        fs::write(UiKit::place(&other, "Cup"), "pub fn Cup() -> Node { return (<p>c</p>); }").unwrap();
        install().unwrap();
        // One that 0.3 wrote
        let old = Json::from_pairs([("format", Json::from("lyn-ui-v1")), ("name", Json::from("Old")), ("source", Json::from("pub fn Old() -> Node { return (<p>Old</p>); }"))]);
        assert!(UiKit::install_text(&dir, &old.to_json_string(), false).unwrap().ends_with("ui/components/Old.lynrs"));
        let with = |key: &str, value: &str| {
            let mut b = bundle.clone();
            b.insert(key, Json::from(value));
            UiKit::install_text(&dir, &b.to_json_string(), true).unwrap_err()
        };
        assert!(with("name", "../Evil").contains("can't be a component's name"));
        assert!(with("schema", "x").contains("isn't a UI bundle"));
        assert!(with("source", "<?php function Modal() { return (<p>Hi</p>); }").contains("has no component"), "one of another port");
        assert!(with("source", "pub fn Modal() -> Node { return (<p>").contains("nothing was written"));
        assert!(with("source", "fn helper() {}").contains("no component"));
        #[cfg(unix)]
        {
            let link = UiKit::place(&dir, "Link");
            std::os::unix::fs::symlink(dir.join("elsewhere"), &link).unwrap();
            let mut b = bundle.clone();
            b.insert("name", Json::from("Link"));
            b.insert("source", Json::from("pub fn Link() -> Node { return (<p>Link</p>); }"));
            assert!(UiKit::install_text(&dir, &b.to_json_string(), true).unwrap_err().contains("symbolic link"));
            assert!(!dir.join("elsewhere").exists());
        }
    }
}
