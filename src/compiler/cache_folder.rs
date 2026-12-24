//! The folder that lyn.json's `cache` names: what of it is Lyn's, and `lynrs clear`. The setting can name a folder that holds
//! other things too, or by mistake the app's own: nothing is deleted there but what Lyn has made.

use std::fs;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};

use super::LynConfig;

/// The Cargo package that lynrs builds the app in begins with this.
pub(crate) const WRITTEN: &str = "# Written by lynrs\n";

/// What Lyn makes in the cache folder. `#`: eight hexadecimal digits or more, `%`: digits; a `/` at the end: the folder with
/// all that is in it.
const NAMES: &[&str] = &[
    "studio-compile.json", "remote-ui-#.json", "studio-demos/#.html", "service-calls/#.jti", "studio/on.json", "studio/schedule.json", "studio/schedule.lock", "studio/#.tmp",
    "studio/mail/%-#.json", "studio/mail/#.tmp", "studio/runs/%-#-#.run", "studio/runs/#.lock", "studio/runs/#.answer",
];
/// The folders of those.
const FOLDERS: &[&str] = &["studio-demos", "service-calls", "studio", "studio/mail", "studio/runs"];
/// And in the packages for the app and for the editor's checks, which are names that others use too: only next to a Cargo.toml
/// that lynrs wrote.
const PACKAGES: &[&str] = &["app", "lsp"];
const OF_A_PACKAGE: &[&str] = &["src", "target", "status", "status.txt", "Cargo.lock", "Cargo.toml"];

/// Whether this is a folder only for Lyn, by its name.
fn is_own(cache: &Path) -> bool {
    cache.file_name().is_some_and(|n| n == ".lyn-cache")
}

/// Deletes what Lyn made in the cache folder of the project in `root`: its path, or why nothing or not all of it was deleted.
pub(crate) fn clear(root: &Path, config: &LynConfig) -> Result<PathBuf, String> {
    let given = config.cache_given.as_ref().unwrap_or(&config.cache);
    let cache = root.join(&config.cache);
    // (a setting that isn't used may be meant all the same: "cache": ".")
    for folder in [&root.join(given), &cache] {
        if let Some(what) = holds(root, folder, config) {
            return Err(format!("lyn.json's \"cache\" is {given}, which holds {what}: nothing was deleted"));
        }
    }
    let Ok(kind) = fs::symlink_metadata(&cache).map(|m| m.file_type()) else { return Ok(cache) };
    if is_own(&cache) && !kind.is_symlink() {
        delete(&cache)?;
    } else {
        // Of a folder with another name only what Lyn made goes, and of a link only what is behind it
        sweep(&cache, "")?;
        if !kind.is_symlink() {
            let _ = fs::remove_dir(&cache); // (only when it is empty)
        }
    }
    Ok(cache)
}

/// What of the app is in this folder, or is this folder: "the app itself", "the app's ui".
fn holds(root: &Path, folder: &Path, config: &LynConfig) -> Option<String> {
    let folder = identity(folder)?;
    let is_in = |path: &Path| fs::canonicalize(path).is_ok_and(|p| p.ancestors().any(|a| identity(a).as_ref() == Some(&folder)));
    if is_in(root) {
        return Some("the app itself".into());
    }
    let own = config.sources.keys().map(String::as_str).chain(config.pages.as_deref()).chain([&*config.components, &*config.public, &*config.migrations]);
    let own = own.chain(config.database.as_deref()).chain(config.bootstrap.as_deref()).chain(["app", "storage", "tests", "lyn.json", ".env", ".git"]);
    for rel in own {
        // Each folder on the way there, too: `public` can be a link to elsewhere, and what is behind it is the app's as well
        if Path::new(rel).ancestors().filter(|p| !p.as_os_str().is_empty()).any(|p| is_in(&root.join(p))) {
            return Some(format!("the app's {rel}"));
        }
    }
    None
}

/// The same for two spellings of one folder, and for a link to it.
#[cfg(unix)]
fn identity(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}
#[cfg(not(unix))]
fn identity(path: &Path) -> Option<PathBuf> {
    fs::canonicalize(path).ok()
}

/// Whether lynrs may write a package into this folder of the cache folder: it is new, or lynrs wrote the one that is there.
pub(crate) fn may_write(package: &Path) -> Result<(), String> {
    let there = |name: &str| fs::symlink_metadata(package.join(name)).is_ok();
    if is_package(package) || package.parent().is_some_and(is_own) || !there("Cargo.toml") && !there("src") {
        return Ok(());
    }
    Err(format!("{} has code that lynrs didn't write: name another folder as \"cache\" in lyn.json", package.display()))
}

fn is_package(dir: &Path) -> bool {
    let mut begins = [0; WRITTEN.len()];
    fs::File::open(dir.join("Cargo.toml")).and_then(|mut f| f.read_exact(&mut begins)).is_ok() && begins == *WRITTEN.as_bytes()
}

fn entries(dir: &Path) -> Result<Vec<(String, fs::DirEntry)>, String> {
    match fs::read_dir(dir) {
        // (a name that isn't text is none of ours; `delete` goes by the paths)
        Ok(d) => Ok(d.flatten().map(|e| (e.file_name().to_string_lossy().into_owned(), e)).collect()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(format!("{} can't be deleted: {e}", dir.display())),
    }
}

/// Deletes what of this folder has a name of ours, and those of our folders that are empty after that.
fn sweep(dir: &Path, rel: &str) -> Result<(), String> {
    for (name, e) in entries(dir)? {
        let (path, inside) = (e.path(), if rel.is_empty() { name } else { format!("{rel}/{name}") });
        if !e.file_type().is_ok_and(|t| t.is_dir()) {
            if NAMES.iter().any(|n| matches(n, &inside)) {
                delete(&path)?;
            }
        } else if FOLDERS.contains(&&*inside) {
            sweep(&path, &inside)?;
            let _ = fs::remove_dir(&path);
        } else if PACKAGES.contains(&&*inside) {
            if is_package(&path) {
                for ours in OF_A_PACKAGE {
                    delete(&path.join(ours))?;
                }
            } else if entries(&path)?.iter().all(|(name, _)| name == "target") {
                delete(&path.join("target"))?; // (of Studio's demos, without a build of the app)
            }
            let _ = fs::remove_dir(&path);
        }
    }
    Ok(())
}

/// Deletes this and what is in it. A link is deleted, never followed.
fn delete(path: &Path) -> Result<(), String> {
    let Ok(kind) = fs::symlink_metadata(path).map(|m| m.file_type()) else { return Ok(()) };
    let gone = if kind.is_dir() {
        for (_, e) in entries(path)? {
            delete(&e.path())?;
        }
        fs::remove_dir(path)
    } else {
        // (Windows has links that go like a folder)
        fs::remove_file(path).or_else(|e| if kind.is_symlink() { fs::remove_dir(path).map_err(|_| e) } else { Err(e) })
    };
    gone.or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(format!("{} can't be deleted: {e}", path.display())) })
}

/// Whether a file's name is one that Lyn gives, as `NAMES` has them.
pub(crate) fn matches(pattern: &str, name: &str) -> bool {
    let mut rest = name;
    for c in pattern.chars() {
        let (least, is): (usize, fn(&u8) -> bool) = match c {
            '#' => (8, u8::is_ascii_hexdigit),
            '%' => (1, u8::is_ascii_digit),
            c => match rest.strip_prefix(c) {
                Some(r) => {
                    rest = r;
                    continue;
                }
                None => return false,
            },
        };
        let n = rest.bytes().take_while(is).count();
        if n < least {
            return false;
        }
        rest = &rest[n..];
    }
    rest.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::temp::Temp;

    const OWN: &[&str] = &[
        ".env", ".git/HEAD", "app/boot.rs", "app/src/tax.rs", "bin/run.sh", "data/prices.csv", "database/app.sqlite", "database/migrations/001_a.sql", "public/a.css", "storage/a.pdf", "ui/pages/index.lynrs",
    ];

    fn put(file: PathBuf, text: &str) {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn app(top: &Path, cache: &str) -> PathBuf {
        let dir = top.join("shop");
        OWN.iter().for_each(|f| put(dir.join(f), f));
        put(dir.join("lyn.json"), &format!(r#"{{"bootstrap": "app/boot.rs", "database": "database/app.sqlite", "cache": {cache:?}}}"#));
        dir
    }

    fn cleared(dir: &Path) -> Result<PathBuf, String> {
        clear(dir, &LynConfig::load(dir))
    }

    #[test]
    fn a_cache_folder_that_holds_the_app_is_refused() {
        let app_itself = "the app itself";
        let mut cases = vec![
            (".", app_itself), ("./", app_itself), ("..", app_itself), ("ui/..", app_itself), ("ABSOLUTE", app_itself), ("ui", "the app's ui"), ("./ui/", "the app's ui"), ("ui/pages", "the app's ui/pages"),
            ("public", "the app's public"), ("database", "the app's database/migrations"), ("app", "the app's app/boot.rs"), ("storage", "the app's storage"), (".git", "the app's .git"),
        ];
        if cfg!(unix) {
            cases.extend([("../to-shop", app_itself), ("to-public", "the app's public")]);
        }
        let mut at = 0;
        while at < cases.len() {
            let (cache, what) = cases[at];
            at += 1;
            let top = Temp::new("lyn_clear");
            let cache = if cache == "ABSOLUTE" { top.join("shop").to_string_lossy().into_owned() } else { cache.into() };
            let dir = app(&top, &cache);
            #[cfg(unix)]
            for (to, link) in [("shop", "to-shop"), ("public", "shop/to-public")] {
                std::os::unix::fs::symlink(to, top.join(link)).unwrap();
            }
            if at == 1 && dir.join("UI").exists() {
                cases.push(("UI", "the app's ui")); // (a disk like a Mac's)
            }
            assert_eq!(cleared(&dir), Err(format!("lyn.json's \"cache\" is {cache}, which holds {what}: nothing was deleted")));
            OWN.iter().for_each(|f| assert_eq!(fs::read_to_string(dir.join(f)).unwrap(), *f, "{cache}"));
        }
    }

    #[test]
    fn what_others_have_in_the_folder_stays() {
        let hex = "0a".repeat(32);
        let made: Vec<String> = [
            "app/Cargo.toml", "app/Cargo.lock", "app/src/main.rs", "app/target/debug/app", "app/status/build.txt", "lsp/Cargo.toml", "lsp/src/main.rs", "studio-compile.json", "remote-ui-#.json", "studio-demos/#.html",
            "service-calls/#.jti", "studio/on.json", "studio/schedule.json", "studio/schedule.lock", "studio/0123456789ab.tmp", "studio/mail/1766580000000000-0a1b2c3d.json", "studio/runs/1766580000000000-0a1b2c3d-#.run",
        ].iter().map(|n| n.replace('#', &hex)).collect();
        let others = ["mine.txt", "app/notes.txt", "studio/mail/letter.json", "studio-demos/index.html", "remote-ui-mine.json", "data/a.csv", "target/x"];
        for cache in ["tmp/lyn", "../shared", "ABSOLUTE", "to-tmp", ".lyn-cache"] {
            if cache == "to-tmp" && !cfg!(unix) {
                continue;
            }
            let top = Temp::new("lyn_clear");
            let cache = if cache == "ABSOLUTE" { top.join("far").to_string_lossy().into_owned() } else { cache.into() };
            let dir = app(&top, &cache);
            let folder = if cache == "to-tmp" { dir.join("tmp/lyn") } else { dir.join(&cache) };
            assert!(cleared(&dir).is_ok(), "it isn't there yet");
            put(top.join("outside/letter.txt"), "mum");
            for f in made.iter().map(String::as_str).chain(others) {
                put(folder.join(f), if f.ends_with("Cargo.toml") { WRITTEN } else { "x" });
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink(top.join("outside"), folder.join("app/target/link")).unwrap();
                if cache == "to-tmp" {
                    std::os::unix::fs::symlink("tmp/lyn", dir.join("to-tmp")).unwrap();
                }
            }
            assert_eq!(cleared(&dir), Ok(dir.join(&cache)));
            let whole = cache == ".lyn-cache";
            made.iter().for_each(|f| assert!(!folder.join(f).exists(), "{cache} {f}"));
            others.iter().for_each(|f| assert_eq!(folder.join(f).exists(), !whole, "{cache} {f}"));
            assert_eq!(dir.join(&cache).exists(), !whole);
            assert_eq!(fs::read_to_string(top.join("outside/letter.txt")).unwrap(), "mum");
            // Without what others have, the folder goes too
            if cache == "tmp/lyn" {
                fs::remove_dir_all(&folder).unwrap();
                put(folder.join("studio-compile.json"), "{}");
                assert!(cleared(&dir).is_ok() && !folder.exists() && dir.join("tmp").exists());
            }
        }
    }

    #[test]
    fn a_package_of_somebody_else_is_left_alone() {
        let top = Temp::new("lyn_clear");
        let dir = app(&top, "shared");
        put(dir.join("shared/app/src/main.rs"), "fn main() {}");
        assert!(may_write(&dir.join("shared/app")).unwrap_err().contains("has code that lynrs didn't write"));
        assert!(cleared(&dir).is_ok() && dir.join("shared/app/src/main.rs").exists());
        put(dir.join("shared/app/Cargo.toml"), "[package]");
        assert!(may_write(&dir.join("shared/app")).is_err());
        put(dir.join("shared/app/Cargo.toml"), WRITTEN);
        assert!(may_write(&dir.join("shared/app")).is_ok() && may_write(&dir.join("shared/lsp")).is_ok());
        // (a first build of an older lynrs, which was stopped)
        put(dir.join(".lyn-cache/app/src/main.rs"), "");
        assert!(may_write(&dir.join(".lyn-cache/app")).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn what_cant_be_deleted_is_named() {
        use std::os::unix::fs::PermissionsExt;
        let top = Temp::new("lyn_clear");
        let dir = app(&top, ".lyn-cache");
        put(dir.join(".lyn-cache/app/a.rs"), "");
        fs::set_permissions(dir.join(".lyn-cache/app"), PermissionsExt::from_mode(0o500)).unwrap();
        if fs::write(dir.join(".lyn-cache/app/b.rs"), "").is_err() {
            // (root can)
            assert!(cleared(&dir).unwrap_err().contains("app/a.rs can't be deleted: "));
        }
    }
}
