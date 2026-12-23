//! The names of Lyn's source files. `card.lynrs` and `card.lrs` are the same kind of file: a project may use either
//! extension, or both side by side. `"extension"` in lyn.json says which one the generators write.

use std::path::{Path, PathBuf};

/// The extensions that a source file may have, the default first.
pub const EXTENSIONS: [&str; 2] = ["lynrs", "lrs"];

/// Whether a path is that of a source file, by its name.
pub fn is(path: &str) -> bool {
    bare(path).len() != path.len()
}

/// The path without its extension: `ui/pages/index.lrs` as `ui/pages/index`. One of no source file stays as it is.
pub fn bare(path: &str) -> &str {
    let named = |p: &&str| !p.is_empty() && !p.ends_with(['/', '\\']);
    EXTENSIONS.iter().find_map(|e| path.strip_suffix(e)?.strip_suffix('.').filter(named)).unwrap_or(path)
}

/// The file's name without its folder and extension: `ui/pages/index.lrs` as `index`.
pub fn name(path: &str) -> &str {
    let bare = bare(path);
    bare.rsplit('/').next().unwrap_or(bare)
}

/// The extension that `text` names, when it is one of them.
pub fn extension(text: &str) -> Option<&'static str> {
    EXTENSIONS.into_iter().find(|e| *e == text)
}

/// Where a generator writes `name` in `dir`: the file that is there with either extension, so that a component never gets
/// a second file beside its first, else a new one with `extension`.
pub fn target(dir: &Path, name: &str, extension: &str) -> PathBuf {
    let path = |e: &str| dir.join(format!("{name}.{e}"));
    let there = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir());
    EXTENSIONS.into_iter().map(path).find(there).unwrap_or_else(|| path(extension))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::CompiledProject;
    use crate::temp::Temp;
    use std::fs;

    #[test]
    fn names_of_source_files() {
        for (path, short) in [("ui/pages/index.lynrs", "index"), ("ui/pages/index.lrs", "index"), ("/a.lynrs/b.lrs", "b"), ("two.lynrs.lrs", "two.lynrs"), ("kärtchen.lrs", "kärtchen"), ("[...path].lrs", "[...path]")] {
            assert!(is(path), "{path}");
            assert_eq!(name(path), short, "{path}");
        }
        for path in ["card.rs", "card.lynrs.bak", "card.lrs~", "card.lrs.txt", "card.lyn-ui.json", "card.LRS", "card.Lynrs", "lrs", ".lrs", ".lynrs", "ui/.lrs", "cardlrs", "card.lrs/", ""] {
            assert!(!is(path) && bare(path) == path, "{path}");
        }
        assert_eq!((extension("lrs"), extension("lynrs"), extension(".lrs"), extension("")), (Some("lrs"), Some("lynrs"), None, None));
    }

    #[test]
    fn a_generator_finds_the_file_that_is_there() {
        let dir = Temp::new("lyn_target");
        assert_eq!((target(&dir, "Card", "lrs"), target(&dir, "Card", "lynrs")), (dir.join("Card.lrs"), dir.join("Card.lynrs")));
        fs::create_dir(dir.join("Card.lynrs")).unwrap(); // (a folder isn't the component's file)
        fs::write(dir.join("Card.lrs"), "").unwrap();
        assert_eq!(target(&dir, "Card", "lynrs"), dir.join("Card.lrs"));
        #[cfg(unix)]
        {
            // A link to nowhere is there too: write_component() refuses to write through it
            std::os::unix::fs::symlink(dir.join("nowhere"), dir.join("Link.lrs")).unwrap();
            assert_eq!(target(&dir, "Link", "lynrs"), dir.join("Link.lrs"));
        }
    }

    fn project(files: &[(&str, &str)]) -> Temp {
        let dir = Temp::new("lyn extensions");
        for (path, text) in files {
            let path = dir.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        dir
    }

    fn said(dir: &Temp) -> Vec<String> {
        CompiledProject::scan_and_compile(&**dir).diagnostics.iter().map(|d| format!("{}: {}", d.file, d.message)).collect()
    }

    /// Pages, layouts, the 404 page, endpoints and components of both extensions, used across the two.
    #[test]
    fn a_project_of_both() {
        let dir = project(&[
            ("lyn.json", "{}"),
            ("ui/pages/layout.lrs", "pub fn Layout(children: Node) -> Node { return (<main><Old text=\"menu\" />{children}</main>); }"),
            ("ui/pages/index.lynrs", "pub fn Index() -> Node { return (<New text=\"home\" />); }"),
            ("ui/pages/blog/[slug].lrs", "pub fn Post(slug: String) -> Node { return (<Old text={slug} />); }"),
            ("ui/pages/not_found.lrs", "pub fn NotFound() -> Node { return (<p>nothing here</p>); }"),
            ("ui/api/teas.lrs", "#[route(\"GET\", \"/api/teas\")]\npub fn teas() -> i64 { 3 }"),
            ("ui/components/new.lrs", "pub fn New(text: &str) -> Node { let mut n = state(0); return (<b onClick={|| n += 1}>{text}{n}</b>); }"),
            ("ui/components/old.lynrs", "pub fn Old(text: &str) -> Node { return (<i>{text}</i>); }"),
            ("ui/components/notes.lrs.txt", "no source"),
            ("ui/components/old.lrs~", "no source"),
            ("ui/components/.lrs", "no source"),
        ]);
        let pages = |p: &CompiledProject| p.pages.iter().map(|p| format!("{} {}", p.route_path, p.source_file)).collect::<Vec<_>>();
        let p = CompiledProject::scan_and_compile(&*dir);
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        assert_eq!(p.files.len(), 7, "{:?}", p.files);
        assert_eq!(pages(&p), ["/blog/{slug} ui/pages/blog/[slug].lrs", "/ ui/pages/index.lynrs"]);
        assert_eq!(p.endpoints[0].source_file, "ui/api/teas.lrs");
        // A rename changes no address
        fs::rename(dir.join("ui/pages/blog/[slug].lrs"), dir.join("ui/pages/blog/[slug].lynrs")).unwrap();
        fs::rename(dir.join("ui/components/old.lynrs"), dir.join("ui/components/old.lrs")).unwrap();
        let p = CompiledProject::scan_and_compile(&*dir);
        assert!(p.diagnostics.is_empty(), "{:?}", p.diagnostics);
        assert_eq!(pages(&p), ["/blog/{slug} ui/pages/blog/[slug].lynrs", "/ ui/pages/index.lynrs"]);
    }

    /// Two files that differ in their extension alone are two files: what both declare is named with both.
    #[test]
    fn one_component_in_two_files() {
        let card = "pub fn Card() -> Node { return (<p>x</p>); }";
        let dir = project(&[("lyn.json", "{}"), ("ui/components/card.lynrs", card), ("ui/components/card.lrs", card), ("ui/pages/index.lynrs", "pub fn Index() -> Node { return (<Card />); }")]);
        let all = said(&dir);
        assert!(all.len() == 1 && all[0].starts_with("ui/components/card.lynrs: Card is also in ui/components/card.lrs: "), "{all:?}");
        // Two pages of one address, whatever their functions are called
        let about = |name: &str| format!("pub fn {name}() -> Node {{ return (<p>x</p>); }}");
        let dir = project(&[("lyn.json", "{}"), ("ui/pages/about.lynrs", &about("About")), ("ui/pages/about.lrs", &about("Us"))]);
        assert_eq!(said(&dir), ["ui/pages/about.lynrs: GET /about is already Us in ui/pages/about.lrs"]);
        // Two layouts of one folder, which would both be around its pages, and two 404 pages. (One for each folder is right.)
        let layout = |name: &str| format!("pub fn {name}(children: Node) -> Node {{ return (<div>{{children}}</div>); }}");
        let dir = project(&[
            ("lyn.json", "{}"), ("ui/pages/layout.lynrs", &layout("Layout")), ("ui/pages/layout.lrs", &layout("Frame")), ("ui/pages/shop/layout.lrs", &layout("Shop")), ("ui/pages/a/b/layout.lynrs", &layout("Deep")),
            ("ui/pages/not_found.lynrs", &about("Gone")), ("ui/pages/not_found.lrs", &about("Lost")), ("ui/pages/index.lynrs", &about("Index")),
        ]);
        let all = said(&dir);
        assert!(all.len() == 2 && all[0].starts_with("ui/pages/layout.lynrs: ui/pages/layout.lrs has the layout of this folder already"), "{all:?}");
        assert!(all[1].starts_with("ui/pages/not_found.lynrs: ui/pages/not_found.lrs is the not-found page"), "{all:?}");
    }
}
