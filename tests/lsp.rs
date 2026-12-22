//! `lynrs lsp` as an editor starts it: frames on stdin and stdout, rustc's errors after Lyn's, and LYN_LSP_RUSTC=0.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use lyn::Json;

fn frame(body: &str) -> Vec<u8> {
    format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes()
}

/// Starts `lynrs lsp`, writes `messages` (then waits `before_exit`, then exits it) and gives what it wrote, message by message.
/// (and what it wrote in its log)
fn session(dir: &Path, env: &[(&str, &str)], messages: &[String], before_exit: Duration) -> (Vec<Json>, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lynrs"));
    cmd.arg("lsp").current_dir(dir).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).envs(env.iter().copied());
    let mut child = cmd.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let log = std::thread::spawn(move || {
        let mut all = String::new();
        let _ = stderr.read_to_string(&mut all);
        all
    });
    let (got, inbox) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut r = BufReader::new(stdout);
        loop {
            let mut len = None;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 {
                    return;
                }
                if line.trim().is_empty() {
                    break;
                }
                len = line.trim().strip_prefix("Content-Length:").and_then(|n| n.trim().parse::<usize>().ok()).or(len);
            }
            let mut body = vec![0; len.unwrap()];
            r.read_exact(&mut body).unwrap();
            let _ = got.send(Json::parse(&String::from_utf8_lossy(&body)).unwrap());
        }
    });
    for m in messages {
        stdin.write_all(&frame(m)).unwrap();
    }
    stdin.flush().unwrap();
    let mut all = Vec::new();
    let until = std::time::Instant::now() + before_exit;
    while let Some(left) = until.checked_duration_since(std::time::Instant::now()) {
        match inbox.recv_timeout(left) {
            Ok(m) => {
                let rustc = m["params"]["diagnostics"].as_array().is_some_and(|d| d.iter().any(|d| d["source"].as_str() == Some("rustc")));
                all.push(m);
                if rustc {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    stdin.write_all(&frame(r#"{"jsonrpc":"2.0","method":"exit"}"#)).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    reader.join().unwrap();
    all.extend(inbox.try_iter());
    (all, log.join().unwrap())
}

#[test]
fn the_language_server_on_its_pipes() {
    let dir = std::fs::canonicalize(std::env::temp_dir()).unwrap().join(format!("lyn lsp stdio {}", std::process::id()));
    std::fs::create_dir_all(dir.join("ui/pages")).unwrap();
    std::fs::write(dir.join("lyn.json"), "{}").unwrap();
    let page = "pub fn Index() -> Node {\n    let mut n = state(0);\n    let total = nosuchvar * 2;\n    return (<div><p>{total}</p><button onClick={|| n += 1}>add</button></div>);\n}\n";
    let file = dir.join("ui/pages/index.lynrs");
    std::fs::write(&file, page).unwrap();
    let uri = format!("file://{}", file.to_string_lossy().replace(' ', "%20"));
    let open = Json::from_pairs([
        ("jsonrpc", Json::from("2.0")),
        ("method", Json::from("textDocument/didOpen")),
        ("params", Json::from_pairs([("textDocument", Json::from_pairs([("uri", Json::from(uri.as_str())), ("text", Json::from(page))]))])),
    ])
    .to_json_string();
    let hello = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_string();
    let sources = |all: &[Json]| -> Vec<String> {
        all.iter().flat_map(|m| m["params"]["diagnostics"].as_array().map(<[Json]>::to_vec).unwrap_or_default()).map(|d| d["source"].as_str().unwrap_or("").to_string()).collect()
    };

    // Turned off: the answers and Lyn's diagnostics (none) only; a body that isn't JSON is passed over
    let (off, _) = session(&dir, &[("LYN_LSP_RUSTC", "0")], &[hello.clone(), "{not json".into(), open.clone(), r#"{"jsonrpc":"2.0","id":2,"method":"shutdown"}"#.into()], Duration::from_secs(3));
    assert_eq!(off[0]["result"]["serverInfo"]["name"].as_str(), Some("lynrs-lsp"));
    assert_eq!(off.len(), 3, "{:?}", off);
    assert_eq!(off[2]["id"].as_i64(), Some(2));
    assert!(sources(&off).is_empty());

    // Without Cargo: Lyn's diagnostics only, and the log says why, once
    let (none, log) = session(&dir, &[("CARGO", "/no/such/cargo")], &[hello.clone(), open.clone(), open.replace("nosuchvar", "nosuchva2")], Duration::from_secs(5));
    assert!(sources(&none).is_empty(), "{none:?}");
    assert_eq!(log.matches("[lynrs lsp] rustc does not check the files: could not run /no/such/cargo").count(), 1, "{log}");

    // On: rustc's error after Lyn's
    let (on, _) = session(&dir, &[], &[hello, open], Duration::from_secs(300));
    assert_eq!(sources(&on), ["rustc"], "{:?}", on);
    std::fs::remove_dir_all(&dir).unwrap();
}
