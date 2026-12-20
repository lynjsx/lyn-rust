//! Debugging: the source maps of `lynrs serve`, its port, and the files for VS Code that `lynrs new` writes.

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use lyn::Json;

mod common;
use common::{free_port, Server};

const PAGE: &str = r#"pub fn save(name: &str) -> String { format!("Saved {name}") }

pub fn Index() -> Node {
    let mut count = state(0);
    let size = "S3CRET".len();
    let mut note = state("é");
    if count > 2 {
        note = "high";
    }
    let reset = || {
        count = 0;
    };
    return (<main>
        <button id="add" onClick={|| {
            count += 1;
            if count > 9 { count = 1; }
        }}>{count} {size} {note}</button>
        <button onClick={reset}>0</button>
        {count > 1 ? <b onClick={|| save("x")}>save</b> : <s/>}
    </main>);
}
"#;

fn lynrs(args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lynrs"));
    c.args(args).stdin(Stdio::null());
    for k in ["LYN_ENV", "APP_ENV", "APP_PORT"] {
        c.env_remove(k);
    }
    c
}

fn said(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

/// A new app, as `lynrs new` makes it. (What was built of it before stays.)
fn new_app(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    for e in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter(|e| e.file_name() != ".lyn-cache") {
        let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
    }
    assert!(lynrs(&["new", dir.to_str().unwrap(), "--minimal", "--force"]).output().unwrap().status.success());
    dir
}

/// What a source map says: for each line of the code, the line and column it comes from (from 0).
fn decode(mappings: &str) -> Vec<Option<(i64, i64)>> {
    let digits = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let (mut line, mut col) = (0, 0);
    let mut out = Vec::new();
    for l in mappings.split(';') {
        let (mut nums, mut v, mut shift) = (Vec::new(), 0i64, 0);
        for c in l.chars() {
            let d = digits.find(c).unwrap() as i64;
            v |= (d & 31) << shift;
            shift += 5;
            if d & 32 == 0 {
                nums.push(if v & 1 == 1 { -(v >> 1) } else { v >> 1 });
                (v, shift) = (0, 0);
            }
        }
        out.push(match nums[..] {
            [0, 0, l, c] => {
                (line, col) = (line + l, col + c);
                Some((line, col))
            }
            [] => None,
            _ => panic!("one segment for the start of a line, not {nums:?}"),
        });
    }
    out
}

#[test]
fn handlers_have_lines_of_their_own_in_the_source_map() {
    let dir = new_app("debug_app");
    std::fs::write(dir.join("ui/pages/index.lynrs"), PAGE).unwrap();
    let built = lynrs(&["build", "--debug", dir.to_str().unwrap()]).output().unwrap();
    assert!(built.status.success(), "{}", said(&built));
    let program = dir.join(".lyn-cache/app/debug/app").with_extension(std::env::consts::EXE_EXTENSION);
    let serve = |args: &[&str], env: &[(&str, &str)]| {
        let port = free_port();
        let mut c = Command::new(&program);
        c.current_dir(&dir).args(["--port", &port.to_string()]).args(args).stdout(Stdio::null()).stdin(Stdio::null());
        c.env_remove("LYN_ENV").env_remove("APP_ENV").envs(env.iter().copied());
        Server::wait_for(&mut c, port).unwrap()
    };
    let page = serve(&["--hot"], &[]).get("/").1;

    // Each component is a script with a name and a map
    let script = page.split("<script data-lyn-components>").find(|s| s.contains("register(")).unwrap().split("</script>").next().unwrap();
    assert!(script.contains("\n//# sourceURL=lyn:///ui/pages/index.lynrs.Index.js\n"), "{script}");
    let map = script.split("base64,").nth(1).unwrap().trim();
    let map = Json::parse(std::str::from_utf8(&lyn::crypto::base64_decode(map).unwrap()).unwrap()).unwrap();
    assert_eq!(map["sources"][0].as_str(), Some("file:///ui/pages/index.lynrs"));
    let lines = decode(map["mappings"].as_str().unwrap());
    let code: Vec<&str> = script.lines().collect();
    let source: Vec<&str> = PAGE.lines().collect();
    let of = |text: &str| -> Vec<&str> {
        let n = source.iter().position(|l| l.contains(text)).unwrap() as i64;
        lines.iter().zip(&code).filter(|(at, _)| at.is_some_and(|at| at.0 == n)).map(|(_, c)| *c).collect()
    };
    assert_eq!(of("count += 1;"), ["__s.count = (__s.count + 1); "]);
    assert_eq!(of("if count > 9"), ["if ((__s.count > 9)) { ", "__s.count = 1; } "]);
    assert_eq!(of("count = 0;"), ["__s.count = 0; "]);
    assert_eq!(of("save(\"x\")"), ["return (await __lyn.callServer(\"save\", [\"x\"])); "]);
    assert_eq!(of("note = \"high\";"), ["note = \"high\"; } "]);
    // (where the handlers are written, nothing that runs as the page loads stops a breakpoint)
    for text in ["let reset", "return (<main>", "onClick={reset}", "id=\"add\""] {
        assert_eq!(of(text), [""; 0], "{text}");
    }
    let at = lines.iter().flatten().find(|at| source[at.0 as usize].contains("count += 1")).unwrap();
    assert_eq!(at.1, 12);

    // The text of the file that goes with it is that of the handlers, at their places
    let text = map["sourcesContent"][0].as_str().unwrap();
    assert!(!text.contains("S3CRET") && !text.contains("Saved") && !page.contains("S3CRET"), "{text}");
    assert_eq!(text.lines().nth(14), Some("            count += 1;"));
    assert_eq!(text.lines().count(), source.len());

    // Without reloading, and in production, there is none of it
    let secret = "0123456789abcdef".repeat(4).replace("0123", "9f3c");
    for s in [serve(&[], &[]), serve(&["--hot"], &[("LYN_ENV", "production"), ("APP_SECRET", &secret)])] {
        let page = s.get("/").1;
        assert!(page.contains("register(\"Index\"") && !page.contains("sourceMappingURL") && !page.contains("sourceURL") && !page.contains('\u{2}'), "{page}");
    }
}

#[test]
fn serve_takes_a_port_once() {
    let dir = new_app("debug_port");
    let d = dir.to_str().unwrap();
    let port = free_port();
    let p = port.to_string();
    let log = dir.join("serve.txt");
    let mut first = lynrs(&["serve", d, "--reuse", "--port", &p]);
    // (nobody is there: it starts as without --reuse)
    let s = Server::wait_for(first.stdout(std::fs::File::create(&log).unwrap()), port).unwrap();
    for _ in 0..100 {
        if std::fs::read_to_string(&log).unwrap().contains(" on http") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    let started = std::fs::read_to_string(&log).unwrap();
    let again = lynrs(&["serve", d, "--reuse", "--port", &p]).output().unwrap();
    assert!(again.status.success(), "{}", said(&again));

    // VS Code waits for this text
    let tasks = Json::parse(&std::fs::read_to_string(dir.join(".vscode/tasks.json")).unwrap()).unwrap();
    let task = tasks["tasks"].as_array().unwrap().iter().find(|t| t["label"].as_str() == Some("lynrs serve")).unwrap().clone();
    let pattern = task["problemMatcher"]["background"]["endsPattern"].as_str().unwrap().replace("\\(", "<").replace("\\)", ">");
    let (before, after) = pattern.split_once("(already running )?").unwrap();
    let text = |middle: &str| format!("{before}{middle}{after}").replace('<', "(").replace('>', ")");
    assert!(started.contains(&text("")), "{started}");
    assert!(said(&again).contains(&text("already running ")), "{}", said(&again));
    let launch = Json::parse(&std::fs::read_to_string(dir.join(".vscode/launch.json")).unwrap()).unwrap();
    let ready = launch["configurations"][0]["serverReadyAction"]["pattern"].as_str().unwrap();
    let ready = ready.strip_suffix("(https?://\\S+)").unwrap().replace('\\', "");
    assert!(started.contains(&format!("{ready}http://127.0.0.1:{port}")), "{started}");

    // Any other server is in the way
    let other = new_app("debug_other");
    let stranger = TcpListener::bind("127.0.0.1:0").unwrap();
    let q = stranger.local_addr().unwrap().port().to_string();
    std::thread::spawn(move || {
        for s in stranger.incoming().flatten() {
            use std::io::Write;
            let _ = (&s).write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
        }
    });
    for args in [["serve", d, "--port", &p, "--host=127.0.0.1"], ["serve", other.to_str().unwrap(), "--port", &p, "--reuse"], ["serve", d, "--port", &q, "--reuse"]] {
        let o = lynrs(&args).output().unwrap();
        assert!(!o.status.success() && said(&o).contains("is already in use by another server: stop it, or choose another port with --port"), "{args:?}: {}", said(&o));
    }
    // (which project it is, but not where)
    let (_, head, _) = s.ask("GET", "/_lyn/hmr", &[], "");
    assert!(head.contains("X-Lyn-Project: ") && !head.contains("debug_port"), "{head}");
}

#[test]
fn new_apps_have_what_vs_code_needs() {
    let dir = new_app("debug_new");
    let read = |name: &str| Json::parse(&std::fs::read_to_string(dir.join(".vscode").join(name)).unwrap()).unwrap();
    let (launch, tasks) = (read("launch.json"), read("tasks.json"));
    assert_eq!(read("settings.json")["debug.allowBreakpointsEverywhere"].as_bool(), Some(true));
    let list = launch["configurations"].as_array().unwrap();
    let kind = |name: &str| list.iter().find(|c| c["name"].as_str() == Some(name)).and_then(|c| c["type"].as_str());
    for (name, t) in [("Lyn: full stack (server + browser)", "lldb"), ("Lyn: server only", "lldb"), ("Lyn: browser only", "chrome"), ("Lyn: browser for full stack", "chrome")] {
        assert_eq!(kind(name), Some(t), "{name}");
    }
    for c in list {
        if let Some(t) = c["preLaunchTask"].as_str() {
            let task = tasks["tasks"].as_array().unwrap().iter().find(|x| x["label"].as_str() == Some(t)).unwrap();
            assert!(task["command"].as_str().unwrap().starts_with(t));
        }
        if let Some(n) = c["serverReadyAction"]["name"].as_str() {
            assert_eq!(kind(n), Some("chrome"));
        }
    }
    // A project's own files stay
    std::fs::write(dir.join(".vscode/launch.json"), "{}").unwrap();
    assert!(lynrs(&["new", dir.to_str().unwrap(), "--force"]).output().unwrap().status.success());
    assert_eq!(std::fs::read_to_string(dir.join(".vscode/launch.json")).unwrap(), "{}");
}
