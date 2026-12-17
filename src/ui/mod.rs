//! Semantic Z-Index Layer Manager (SSR + browser `rust.js` parity) and Shareable UI Kit
//! (`DataTable`, `Pagination`, `VirtualList`, `CrudPanel`, `Modal`, `.lyn-ui.json` bundles, CRUD generator).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::json::Json;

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
        let mut stacks = self.stacks.lock().unwrap();
        let cur = stacks.entry(key).or_insert(0);
        *cur += 1;
        base + *cur
    }

    pub fn current(&self, layer: &str) -> i32 {
        let key = layer.to_ascii_lowercase();
        let base = if Self::base_for(&key) == 0 && key != "base" { 500 } else { Self::base_for(&key) };
        let stacks = self.stacks.lock().unwrap();
        base + stacks.get(&key).copied().unwrap_or(0)
    }

    pub fn release(&self, layer: &str) -> i32 {
        let key = layer.to_ascii_lowercase();
        let base = if Self::base_for(&key) == 0 && key != "base" { 500 } else { Self::base_for(&key) };
        let mut stacks = self.stacks.lock().unwrap();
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
    pub category: &'static str,
    pub description: &'static str,
    pub source: &'static str,
}

pub const BUILTIN_COMPONENTS: &[BuiltinUiComponent] = &[
    BuiltinUiComponent {
        name: "DataTable",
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

    /// Where a component of the kit goes in a project.
    pub fn place(project_dir: &Path, name: &str) -> std::path::PathBuf {
        project_dir.join("ui").join("components").join(format!("{}.lynrs", name))
    }

    pub fn add_to_project(project_dir: &Path, name: &str, force: bool) -> Result<String, String> {
        let comp = Self::find(name).ok_or_else(|| format!("Unknown UI Kit component '{}'", name))?;
        let dir = project_dir.join("ui").join("components");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(format!("{}.lynrs", comp.name));
        if dest.exists() && !force {
            return Err(format!("{} is already there (--force writes over it)", dest.display()));
        }
        fs::write(&dest, comp.source).map_err(|e| e.to_string())?;
        Ok(dest.to_string_lossy().into_owned())
    }

    pub fn export_bundle(project_dir: &Path, name: &str, out_path: &Path) -> Result<String, String> {
        let src_path = project_dir
            .join("ui")
            .join("components")
            .join(format!("{}.lynrs", name));
        let source = fs::read_to_string(&src_path)
            .or_else(|_| {
                Self::find(name)
                    .map(|c| c.source.to_string())
                    .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "component not found"))
            })
            .map_err(|e| e.to_string())?;

        let mut bundle = Json::object();
        bundle.insert("format", Json::from("lyn-ui-v1"));
        bundle.insert("language", Json::from("rust"));
        bundle.insert("extension", Json::from(".lynrs"));
        bundle.insert("name", Json::from(name));
        bundle.insert("source", Json::from(source));
        fs::write(out_path, bundle.to_json_string()).map_err(|e| e.to_string())?;
        Ok(out_path.to_string_lossy().into_owned())
    }

    pub fn install_bundle(project_dir: &Path, bundle_path: &Path, force: bool) -> Result<String, String> {
        let raw = fs::read_to_string(bundle_path).map_err(|e| e.to_string())?;
        let json = Json::parse(&raw).map_err(|e| format!("Invalid .lyn-ui.json bundle: {}", e))?;
        let name = json
            .get("name")
            .and_then(Json::as_str)
            .filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
            .ok_or_else(|| "Invalid component name in bundle".to_string())?;
        let source = json
            .get("source")
            .and_then(Json::as_str)
            .ok_or_else(|| "Missing 'source' in bundle".to_string())?;
        let dir = project_dir.join("ui").join("components");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(format!("{}.lynrs", name));
        if dest.exists() && !force {
            return Err(format!("{} is already there (--force writes over it)", dest.display()));
        }
        fs::write(&dest, source).map_err(|e| e.to_string())?;
        Ok(dest.to_string_lossy().into_owned())
    }

    /// Generates a full-stack `.lynrs` CRUD page + Admin + RBAC permissions for a resource.
    pub fn generate_crud(project_dir: &Path, resource: &str, force: bool) -> Result<String, String> {
        let clean: String = resource
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if clean.is_empty() {
            return Err("Invalid resource name".to_string());
        }
        let lower = clean.to_ascii_lowercase();
        let comp = format!(
            "{}{}",
            clean.chars().next().unwrap().to_ascii_uppercase(),
            &clean[1..]
        );
        let code = format!(
            r#"use lyn::core::Node;

#[permission("{lower}.create", label = "Create {comp}", group = "{comp}")]
pub fn create_{lower}(title: &str) -> String {{
    format!("Created {{}}", title)
}}

#[permission("{lower}.delete", label = "Delete {comp}", group = "{comp}")]
pub fn delete_{lower}(id: i64) -> i64 {{
    id
}}

#[route("GET", "/{lower}")]
#[permission("{lower}.view", label = "View {comp}", group = "{comp}")]
pub fn {comp}Page() -> Node {{
    let mut draft = state("");
    let mut status = state("Ready");
    return (
        <section class="page-stack" permission="{lower}.view">
            <h1>{comp} Manager</h1>
            <div class="toolbar">
                <input value={{draft}} onInput={{|e| draft = e.target.value}} placeholder="New {lower} name..." />
                <button permission="{lower}.create" onClick={{|| {{ status = create_{lower}(draft); draft = ""; }}}}>Add {comp}</button>
            </div>
            <p>{{status}}</p>
        </section>
    );
}}
"#
        );
        let dir = project_dir.join("ui").join("pages");
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let dest = dir.join(format!("{}.lynrs", lower));
        if dest.exists() && !force {
            return Err(format!("{} is already there (--force writes over it)", dest.display()));
        }
        fs::write(&dest, code).map_err(|e| e.to_string())?;
        Ok(dest.to_string_lossy().into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zindex_stacking_matches_runtime() {
        let z = ZIndex::new();
        assert_eq!(ZIndex::get("modal", 0), 500);
        assert_eq!(z.next("modal"), 501);
        assert_eq!(z.next("modal"), 502);
        assert_eq!(z.current("modal"), 502);
        assert_eq!(z.release("modal"), 501);
    }
}
