//! The page of a demo in Studio's Online Explorer: the component and its example become an app of their own in the cache
//! folder. It is built as the app itself is, started once to give its page, and ended. It gets nothing of the app's
//! environment, so none of its secrets.

use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::compiler::LynConfig;
use crate::crypto::sha256_hex;
use crate::native::run::Builder;

const BUILD_LIMIT: Duration = Duration::from_secs(240);
const RENDER_LIMIT: Duration = Duration::from_secs(15);
/// How many demos stay in the cache folder
const KEPT: usize = 20;
/// The program's name, which must be another than the app's: both are built in one folder
const PACKAGE: &str = "lyn-demo";

const PAGE: &str = "#[route(\"GET\", \"/\")]\npub fn LynStudioDemoPage() -> Node {\n    return (<Demo />);\n}\n";

/// The HTML of the example's component `Demo`.
pub(crate) fn page(project_dir: &Path, component: &str, example: &str) -> Result<String, String> {
    let config = LynConfig::load(project_dir);
    let project = fs::canonicalize(project_dir).map_err(|e| format!("{}: {}", project_dir.display(), e))?;
    let cache = project.join(&config.cache);
    let key = &sha256_hex(format!("{}\0{}\0{}\0{}", env!("CARGO_PKG_VERSION"), component, example, cfg!(feature = "sqlite")).as_bytes())[..16];
    let dir = cache.join("studio-demos").join(key);
    let kept = dir.join("page.html");
    if let Ok(html) = fs::read_to_string(&kept) {
        return Ok(html);
    }
    if !crate::ui::components_of("demo.lynrs", example).iter().any(|c| c == "Demo") {
        return Err("The demo has no component `Demo`".into());
    }
    let write = |name: &str, text: &str| {
        let path = dir.join(name);
        path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(&path, text)).map_err(|e| format!("{}: {}", path.display(), e))
    };
    write("lyn.json", "{\"navigation\": \"mpa\"}\n")?;
    write("ui/components/component.lynrs", component)?;
    write("ui/components/demo.lynrs", example)?;
    write("ui/pages/index.lynrs", PAGE)?;
    let builder = Builder::new(&dir, false)?.package(PACKAGE).target(cache.join("app/target")).alone(BUILD_LIMIT);
    let exe = builder.build(&LynConfig::load(&dir)).map_err(|e| format!("The demo doesn't build:\n{}", e))?;
    let html = builder.run(&exe, &["--render", "/"], RENDER_LIMIT)?;
    write("page.html", &html)?;
    forget_old(&cache.join("studio-demos"));
    Ok(html)
}

/// Keeps the demos that were made last. Another one is built again when somebody looks at it.
fn forget_old(demos: &Path) {
    let made = |d: &fs::DirEntry| fs::metadata(d.path().join("page.html")).and_then(|m| m.modified()).ok();
    let mut all: Vec<_> = fs::read_dir(demos).into_iter().flatten().flatten().filter_map(|d| Some((made(&d)?, d.path()))).collect();
    all.sort();
    for (_, old) in all.iter().rev().skip(KEPT) {
        let _ = fs::remove_dir_all(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest_demos() {
        let dir = std::env::temp_dir().join(format!("lyn_demos_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        for i in 0..KEPT + 3 {
            fs::create_dir_all(dir.join(i.to_string())).unwrap();
            fs::write(dir.join(i.to_string()).join("page.html"), "").unwrap();
            let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + i as u64);
            fs::File::options().write(true).open(dir.join(i.to_string()).join("page.html")).unwrap().set_modified(then).unwrap();
        }
        fs::create_dir_all(dir.join("being-made")).unwrap();
        forget_old(&dir);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), KEPT + 1);
        assert!(!dir.join("2").exists() && dir.join("3").exists() && dir.join("being-made").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
