//! The page of a demo in Studio's Online Explorer: the component and its example, from a repository, become an app of
//! their own. That is somebody else's code, so nothing of it runs in this process, or is part of the project:
//!
//! - its code is made of what a component needs, and of nothing that reads a file or runs while it is built
//!   (`demo_rules`);
//! - it is built and run in a folder of its own among the temporary ones, which is removed afterwards, with one command
//!   for all, and with no other package than Lyn's own;
//! - Cargo gets only what it needs of the environment, and the program nothing: no `.env`, no keys, no tokens;
//! - the system keeps both from other files and from the network, and the program from writing any and from starting
//!   another (`confine`). Where no system does, no demo is made;
//! - both have limits of time, output and memory, and everything that they started ends with them;
//! - one is made at a time.
//!
//! These are layers, and no container. So Studio asks before it runs what isn't of the default repository, and the browser
//! shows the page in a frame of its own origin (`HEADERS`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::{confine, demo_rules};
use crate::compiler::{cache_folder::matches, LynConfig};
use crate::crypto::sha256_hex;
use crate::native::run::{Builder, Limits};
use crate::runtime::{script_url, LYN_JS};

const BUILD: Limits = Limits { time: Duration::from_secs(240), bytes: 20_000_000, memory: 8 << 30 };
const RENDER: Limits = Limits { time: Duration::from_secs(10), bytes: 5_000_000, memory: 1 << 30 };
/// How many pages stay in the cache folder
const KEPT: usize = 20;
/// The program's name, which must be another than the app's: both are built in one folder
const PACKAGE: &str = "lyn-demo";

const PAGE: &str = "#[route(\"GET\", \"/\")]\npub fn LynStudioDemoPage() -> Node {\n    return (<Demo />);\n}\n";

/// Of whatever a demo answers. `sandbox` gives it an origin of its own, also when its address is opened outside the frame.
pub(crate) const HEADERS: [(&str, &str); 5] = [
    ("Cache-Control", "no-store"),
    ("Content-Security-Policy", "sandbox allow-scripts; frame-ancestors 'self'; form-action 'none'; base-uri 'none'"),
    ("Referrer-Policy", "no-referrer"),
    ("X-Content-Type-Options", "nosniff"),
    ("X-Frame-Options", "SAMEORIGIN"),
];

/// The folder of a run. While it is there, no other run of the project's demos begins.
struct Folder(PathBuf);

impl Folder {
    fn new(project: &Path) -> Result<Self, String> {
        // (always the same one for a project: Cargo keeps what it built for each folder)
        let dir = std::env::temp_dir().join(format!("lyn-demo-{}", &sha256_hex(project.to_string_lossy().as_bytes())[..16]));
        let make = || {
            #[cfg_attr(not(unix), allow(unused_mut))]
            let mut b = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(&dir)
        };
        // One that is left from a process that ended in the middle doesn't count for ever
        let left = |d: &Path| fs::symlink_metadata(d).and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|e| e > BUILD.time + RENDER.time * 2));
        if left(&dir) {
            let _ = fs::remove_dir_all(&dir);
        }
        match make() {
            Ok(()) => Ok(Self(dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err("Another demo is being made. Try again in a moment.".into()),
            Err(e) => Err(format!("There is no folder for the demo: {}", e)),
        }
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Why no demo runs here, if none does.
fn held(works: Result<(), String>) -> Result<(), String> {
    works.map_err(|why| format!("Demos don't run here: {}, and a demo is only run where the system keeps it from files and connections. Read its code, or install the component.", why))
}

/// The HTML of the example's component `Demo`.
pub(crate) fn page(project_dir: &Path, component: &str, example: &str, title: &str) -> Result<String, String> {
    let config = LynConfig::load(project_dir);
    let project = fs::canonicalize(project_dir).map_err(|e| format!("{}: {}", project_dir.display(), e))?;
    let cache = project.join(&config.cache);
    let key = &sha256_hex(format!("{}\0{}\0{}\0{}\0{}", env!("CARGO_PKG_VERSION"), component, example, title, cfg!(feature = "sqlite")).as_bytes())[..16];
    let kept = cache.join("studio-demos").join(format!("{}.html", key));
    if let Ok(html) = fs::read_to_string(&kept) {
        return Ok(html);
    }
    if !crate::ui::components_of("demo.lynrs", example).iter().any(|c| c == "Demo") {
        return Err("The demo has no component `Demo`".into());
    }
    held(confine::works())?;
    let dir = Folder::new(&project)?;
    let html = render(&dir.0, &cache.join("app/target"), component, example, title).map_err(|e| {
        // (what a program says of itself names its folder)
        let full = fs::canonicalize(&dir.0).unwrap_or_else(|_| dir.0.clone());
        [&full, &dir.0].iter().fold(e, |e, d| e.replace(&*d.to_string_lossy(), ""))
    })?;
    save(&kept, &html)?;
    forget_old(&cache.join("studio-demos"));
    Ok(html)
}

fn save(path: &Path, text: &str) -> Result<(), String> {
    path.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::write(path, text)).map_err(|e| format!("{}: {}", path.display(), e))
}

fn render(dir: &Path, target: &Path, component: &str, example: &str, title: &str) -> Result<String, String> {
    save(&dir.join("lyn.json"), &crate::Json::from_pairs([("name", crate::Json::from(title)), ("navigation", crate::Json::from("mpa"))]).to_json_string())?;
    save(&dir.join("ui/components/component.lynrs"), component)?;
    save(&dir.join("ui/components/demo.lynrs"), example)?;
    save(&dir.join("ui/pages/index.lynrs"), PAGE)?;
    let builder = Builder::new(dir, false)?.package(PACKAGE).target(target.to_path_buf()).alone(BUILD);
    let config = LynConfig::load(dir);
    let (made, _) = builder.write(&config).map_err(|e| format!("The demo doesn't build:\n{}", e))?;
    for code in &made.rust {
        demo_rules::check(code).map_err(|e| format!("This demo isn't run: {}. Read its code, or install the component.", e))?;
    }
    let exe = builder.build(&config).map_err(|e| format!("The demo doesn't build:\n{}", e))?;
    let html = builder.run(&exe, &["--render", "/"], RENDER).map_err(|e| format!("The demo doesn't work: {}", e))?;
    // The runtime comes with the page: its frame has another origin, and needs nothing of the app
    let linked = format!("<script src=\"{}\" data-lyn-runtime></script>", script_url("lyn.js"));
    let html = html.replacen(&linked, &format!("<script data-lyn-runtime>{}</script>", LYN_JS.replace("</script", "<\\/script")), 1);
    Ok(html.replacen("<body>", "<body style=\"margin:0;padding:16px;background:#f8fafc;font-family:ui-sans-serif,system-ui,sans-serif\">", 1))
}

/// Keeps the pages that were made last. Another one is made again when somebody looks at it.
fn forget_old(demos: &Path) {
    let made = |d: &fs::DirEntry| fs::metadata(d.path()).and_then(|m| m.modified()).ok();
    let mut all: Vec<_> = fs::read_dir(demos).into_iter().flatten().flatten().filter(|d| matches("#.html", &d.file_name().to_string_lossy())).filter_map(|d| Some((made(&d)?, d.path()))).collect();
    all.sort();
    for (_, old) in all.iter().rev().skip(KEPT) {
        let _ = fs::remove_file(old);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_latest_demos() {
        let dir = crate::temp::Temp::new("lyn_demos");
        for i in 0..KEPT + 3 {
            let page = dir.join(format!("{:016}.html", i));
            save(&page, "").unwrap();
            let then = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000 + i as u64);
            fs::File::options().write(true).open(page).unwrap().set_modified(then).unwrap();
        }
        forget_old(&dir);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), KEPT);
        assert!(!dir.join("0000000000000002.html").exists() && dir.join("0000000000000003.html").exists());
    }

    #[test]
    fn where_no_demo_runs() {
        assert_eq!(held(Ok(())), Ok(()));
        let why = held(Err("this Linux has no Landlock".into())).unwrap_err();
        assert!(why.starts_with("Demos don't run here: this Linux has no Landlock, and a demo is only run where"), "{why}");
    }

    /// One at a time, in a folder that nobody else can look into, and that is gone afterwards.
    #[test]
    fn the_folder_of_a_run() {
        let project = PathBuf::from(format!("/no/such/project {}", std::process::id()));
        let one = Folder::new(&project).unwrap();
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&one.0).unwrap().permissions()) & 0o777, 0o700);
        save(&one.0.join("a/b"), "x").unwrap();
        assert_eq!(Folder::new(&project).err().as_deref(), Some("Another demo is being made. Try again in a moment."));
        assert!(Folder::new(Path::new("/another")).is_ok(), "another project's");
        let at = one.0.clone();
        drop(one);
        assert!(!at.exists());
        // Left behind by a process that was ended: it counts for a while only
        std::mem::forget(Folder::new(&project).unwrap());
        assert!(Folder::new(&project).is_err());
        let long_ago = std::time::SystemTime::now() - Duration::from_secs(3600);
        fs::File::open(&at).unwrap().set_modified(long_ago).unwrap();
        drop(Folder::new(&project).unwrap());
        assert!(!at.exists());
    }
}
