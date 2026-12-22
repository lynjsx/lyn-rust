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
    Ok(html)
}
