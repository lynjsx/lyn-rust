//! The bundled example apps, each built and run as an app of one's own.

use std::path::Path;

use lyn::{cli, Json};

mod common;
use common::Server;

#[test]
fn site() {
    let s = Server::start("examples/site", &[]);
    s.has("/", &["<meta name=\"lyn-navigation\" content=\"spa\">", "/site.css", "<title>Tea shop</title>", "Tea, and things to make it in."]);
    s.has("/site.css", &[".site.dark"]);

    let found = s.has("/products?sort=price&q=tea", &["Green tea", "$3.90", "<title>Products matching tea</title>", "/products?sort=price&amp;q=tea"]);
    assert!(found.find("Black tea") < found.find("Green tea") && !found.contains("Mug"), "{found}");
    let by_name = s.has("/products", &["Teapot"]);
    assert!(by_name.find("Black tea") < by_name.find("Mug"));
    s.has("/products?q=coffee", &["No products match"]);

    let (status, head, _) = s.ask("GET", "/products/tea", &[], "");
    assert_eq!(status, 302);
    assert!(head.contains("Location: /products/green-tea"));
    s.has("/products/green-tea", &["<title>Green tea</title>", "Add to cart", "$4.50"]);
    let (status, body) = s.get("/products/nonexistent");
    assert_eq!(status, 404);
    assert!(body.contains("Nothing here") && body.contains("/products/nonexistent"), "{body}");

    s.has("/about", &["About us", "<meta name=\"description\" content=\"Who sells the tea\">"]);
    assert!(s.get("/api/health").1.contains("Tea shop"));
    assert!(s.get("/api/catalog").1.contains("\"price\":3400"));
}

#[test]
fn taskboard() {
    let s = Server::start("examples/taskboard", &[]);
    let board = s.has("/", &["data-pe-comp=\"Board\"", "Compile .lynrs JSX to native Rust", "Recalc Velocity", "window.__lyn.register(\"Board\""]);
    assert!(!board.contains("permission=\""));
    let about = s.has("/about", &["About Rust TaskBoard"]);
    assert!(!about.contains("register("), "{about}");

    let all = s.call("create_task", r#"["Ship it","high"]"#);
    let id = all.as_array().unwrap().last().unwrap()["id"].as_i64().unwrap();
    s.has("/", &["Ship it"]);
    let moved = s.call("move_task", &format!(r#"[{id},"done"]"#));
    assert_eq!(moved.as_array().unwrap().last().unwrap()["col"].as_str(), Some("done"));
    for (f, args, status, says) in [
        ("create_task", r#"["  ","high"]"#.to_string(), 400, "needs a title"),
        ("create_task", r#"["x","asap"]"#.to_string(), 400, "No such priority"),
        ("move_task", format!(r#"[{id},"nowhere"]"#), 400, "No such column"),
        ("tasks", "[]".to_string(), 404, "Unknown server function"),
        ("tasks_csv_import", r#"["title\nx"]"#.to_string(), 404, "Unknown server function"),
    ] {
        let (got, body) = s.rpc(f, &args, &[]);
        assert!(got == status && body.contains(says), "{f}{args}: {got} {body}");
    }
    assert_eq!(s.call("delete_task", &format!("[{id}]")).as_array().unwrap().len(), 5);
    assert_eq!(s.call("compute_sprint_velocity", "[3]").as_i64(), Some(39));

    // Who isn't let in by the Admin Console is nobody here
    let stranger = &["Host: shop.example.com", "X-Forwarded-For: 203.0.113.9"];
    assert_eq!(s.rpc("delete_task", "[1]", stranger).0, 401);
    assert_eq!(s.ask("GET", "/", stranger, "").0, 401);

    let admin = &["X-Lyn-Admin: 1", "Content-Type: application/json"];
    let (status, _, schema) = s.ask("GET", "/_lyn/admin/api/schema", admin, "");
    assert!(status == 200 && schema.contains("tasks_csv_import"), "{schema}");
    let csv = r#"{"id":"tasks_csv_import","args":{"csv":"title,priority,col\nImported,high,todo\n,high,todo\nBad,asap,todo\n"}}"#;
    let (status, _, body) = s.ask("POST", "/_lyn/admin/api/invoke", admin, csv);
    assert_eq!((status, Json::parse(&body).unwrap()["data"]["imported"].as_i64()), (200, Some(1)), "{body}");
    s.has("/", &["Imported"]);

    assert!(s.get("/_lyn/studio/api/overview").1.contains("Lyn-Rust"));
}

#[test]
fn examples_have_no_problems() {
    for name in ["site", "taskboard"] {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples").join(name);
        let mut out = Vec::new();
        let code = cli::run(&["lynrs".into(), "check".into(), dir.to_string_lossy().into_owned()], &mut out);
        assert_eq!(code, 0, "{name}: {}", String::from_utf8_lossy(&out));
    }
}
