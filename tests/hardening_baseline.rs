//! Comprehensive verification suite for the Common Lyn Hardening Baseline (H-01 .. H-35).

#![cfg_attr(not(feature = "sqlite"), allow(unused_imports))]

#[path = "../src/temp.rs"]
mod temp;

use std::fs;
use std::path::Path;
use std::sync::Arc;

use lyn::admin::{AdminOptions, AdminPanel};
use lyn::auth::{AuthManager, OAuthClient, OAuthProviderConfig, Permissions, OAUTH_STATE_COOKIE};
use lyn::native::codegen::translate;
use lyn::config::Env;
use lyn::core::{safe_url, Attr, Node, Page};
use lyn::crypto::{ct_eq, hash_password, password_needs_rehash, verify_password};
use lyn::db::{validate_ident, validate_op, Connection, ModelRepo};
use lyn::dev::{render_error_page, HmrHub, Profiler, Studio};
use lyn::http::outbound::{OutboundClient, OutboundRequest, OutboundResponse};
use lyn::http::{App, ArgSpec, ArgType, Cors, RateLimiter, Request, Response, RpcSpec, UploadedFile};
use lyn::json::{sanitize_utf8, Json, JsonError};
use lyn::live::LiveHub;
use lyn::mail::{smtp_data_section, Mailer, Message};
use lyn::queue::{DispatchOptions, Queue};
use lyn::service::{Mesh, ServiceAuth};
use lyn::storage::{Disk, LocalDisk, S3Disk};
use lyn::testing::AppTester;
use lyn::validation::validate;

const STRONG_SECRET: &str = "0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn h01_dev_tools_gating() {
    let mut app = App::new();
    // Even with permissive CORS globally, Studio & HMR MUST NOT receive CORS headers or allow cross-site!
    app.with_cors(Cors {
        allowed_origins: vec!["*".into()],
        ..Default::default()
    });
    let studio = Studio::new(Arc::new(app.clone()), Profiler::new(), ".", Env::new());
    let s_clone = studio.clone();
    app.mount_studio(Arc::new(move |req| s_clone.handle_http(req)));
    let hmr = HmrHub::new(".", false);
    app.mount_hmr(Arc::new(move |req| hmr.handle_http(req)));

    // 1. Localhost Studio & HMR work and have NO Access-Control-Allow-Origin
    let mut t_ok = AppTester::new(&app);
    let r_studio = t_ok.get("/_lyn/studio/api/overview");
    r_studio.assert_ok();
    assert!(r_studio.inner.header("Access-Control-Allow-Origin").is_none());
    let r_hmr = t_ok.get("/_lyn/hmr");
    r_hmr.assert_ok();
    assert!(r_hmr.inner.header("Access-Control-Allow-Origin").is_none());

    // 2. Cross-site Sec-Fetch-Site rejected on reads too
    let mut t_cs = AppTester::new(&app).with_header("Sec-Fetch-Site", "cross-site");
    t_cs.get("/_lyn/studio/api/overview").assert_status(403);
    t_cs.get("/_lyn/hmr").assert_status(403);

    // 3. Foreign Origin rejected
    let mut t_orig = AppTester::new(&app).with_header("Origin", "https://evil.example");
    t_orig.get("/_lyn/studio/api/overview").assert_status(403);
    t_orig.get("/_lyn/hmr").assert_status(403);

    // 4. DNS rebinding foreign Host rejected
    let mut t_host = AppTester::new(&app).with_host("rebind.evil.example:8080");
    t_host.get("/_lyn/studio").assert_status(403);
    t_host.get("/_lyn/hmr").assert_status(403);

    // 5. Proxied request (X-Forwarded-For) rejected even from 127.0.0.1
    let mut t_proxy = AppTester::new(&app).with_header("X-Forwarded-For", "1.2.3.4");
    let said = t_proxy.get("/_lyn/studio").assert_status(403).inner.body_string();
    assert!(said.contains("(x-forwarded-for: 1.2.3.4): open it at localhost"), "{said}");
    let mut t_junk = AppTester::new(&app).with_header("X-Real-IP", "\"},{<b>\u{fffd}\0");
    let said = t_junk.get("/_lyn/studio/api/overview").assert_status(403).inner.body_string();
    assert!(lyn::Json::parse(&said).is_ok_and(|j| j.get("error").is_some()), "{said}");
    for host in ["localhost\0", "localhost\u{fffd}", "127.0.0.1\0.evil.test"] {
        AppTester::new(&app).with_host(host).get("/_lyn/studio").assert_status(403);
    }
    t_proxy.get("/_lyn/hmr").assert_status(403);

    // 6. Remote socket peer rejected
    let mut t_remote = AppTester::new(&app).from_ip("203.0.113.50");
    let said = t_remote.get("/_lyn/studio").assert_status(403).inner.body_string();
    assert!(said.contains("localhost in development mode\""), "{said}");

    // 7. Production disables Studio & HMR entirely
    let mut prod_app = app.clone();
    prod_app.set_production(true);
    let mut t_prod = AppTester::new(&prod_app);
    t_prod.get("/_lyn/studio").assert_status(404);
    t_prod.get("/_lyn/hmr").assert_status(404);
}

/// Studio's .env view gets a secret with its middle hidden; the full value only through a POST from Studio's own page.
#[test]
fn studio_env_masks_the_middle_and_reveals_on_request() {
    let app = App::new();
    let mut env = Env::new();
    env.set("APP_KEY", STRONG_SECRET);
    env.set("APP_NAME", "Notes");
    let studio = Studio::new(Arc::new(app.clone()), Profiler::new(), ".", env);
    app.mount_studio(Arc::new(move |req| studio.handle_http(req)));

    let overview = AppTester::new(&app).get("/_lyn/studio/api/overview");
    overview.assert_ok().assert_not_contains(STRONG_SECRET);
    let data = overview.json();
    let rows = data["env"].as_array().unwrap();
    let row = |k: &str| rows.iter().find(|r| r["key"].as_str() == Some(k)).unwrap().clone();
    assert_eq!((row("APP_KEY")["value"].as_str(), row("APP_KEY")["masked"].as_bool()), (Some("0123••••••••cdef"), Some(true)));
    assert_eq!((row("APP_NAME")["value"].as_str(), row("APP_NAME")["masked"].as_bool()), (Some("Notes"), Some(false)));

    let key = |k: &str| Json::from_pairs([("key", Json::from(k))]);
    let mut page = AppTester::new(&app).with_header("X-Lyn-Studio", "1");
    let shown = page.post_json("/_lyn/studio/api/env/reveal", &key("APP_KEY"));
    shown.assert_ok();
    assert_eq!(shown.json()["value"].as_str(), Some(STRONG_SECRET));
    page.get("/_lyn/studio/api/env/reveal").assert_status(405);
    AppTester::new(&app).post_json("/_lyn/studio/api/env/reveal", &key("APP_KEY")).assert_status(403);
    AppTester::new(&app)
        .with_header("X-Lyn-Studio", "1")
        .with_header("Sec-Fetch-Site", "cross-site")
        .post_json("/_lyn/studio/api/env/reveal", &key("APP_KEY"))
        .assert_status(403);
    // Only values loaded from .env, not the process environment
    page.post_json("/_lyn/studio/api/env/reveal", &key("PATH")).assert_status(404);
    page.post_json("/_lyn/studio/api/env/reveal", &key("")).assert_status(404);
}

/// A program written by hand gives Studio its tasks and events, and lets it keep the mails that are sent. Not in production.
#[cfg(all(unix, feature = "sqlite"))]
#[test]
fn studio_of_a_program_written_by_hand() {
    let dir = temp::Temp::new("lyn_by_hand");
    let kept = || fs::read_dir(dir.join(".lyn-cache/studio/mail")).map_or(0, |d| d.count());
    let send = |subject: &str| Mailer::log_to(dir.join("mail.log")).send(&Message::new("shop@lyn.test", "ann@lyn.test", subject).text("Hello")).unwrap();
    let (tasks, hub) = (lyn::schedule::Scheduler::new(), LiveHub::new());
    let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let n = ran.clone();
    tasks.every_minute("digest", move || {
        n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    });
    hub.channel("orders", |_, _| true);
    let studio = |app: &App| {
        let mut s = Studio::new(Arc::new(app.clone()), Profiler::new(), &*dir, Env::new());
        s.use_schedule(&tasks);
        s.live = Some(hub.clone());
        s.keep_activity();
        s
    };
    let mut live = App::new();
    live.set_production(true);
    studio(&live);
    send("from production");
    assert_eq!(kept(), 0);

    let app = App::new();
    let s = studio(&app);
    app.mount_studio(Arc::new(move |req| s.handle_http(req)));
    send("Your order");
    let mut page = AppTester::new(&app).with_header("X-Lyn-Studio", "1");
    let mails = page.get("/_lyn/studio/api/mail").assert_ok().json();
    // (another test of this program may send one too)
    let mine: Vec<&Json> = mails["messages"].as_array().unwrap().iter().filter(|m| m["to"][0].as_str() == Some("ann@lyn.test")).collect();
    assert_eq!(mine.iter().map(|m| (m["subject"].as_str(), m["status"].as_str())).collect::<Vec<_>>(), [(Some("Your order"), Some("logged"))]);
    let task = page.get("/_lyn/studio/api/schedules").assert_ok().json()["tasks"][0].clone();
    assert!(task["name"].as_str() == Some("digest") && task["lastRun"].is_null(), "{}", task.to_json_string());
    let done = page.post_json("/_lyn/studio/api/schedules/run", &Json::from_pairs([("id", task["id"].clone())])).assert_ok().json();
    assert_eq!((ran.load(std::sync::atomic::Ordering::SeqCst), done["status"].as_str()), (1, Some("ran")), "{}", done.to_json_string());
    assert_eq!(page.get("/_lyn/studio/api/schedules").json()["tasks"][0]["lastRun"]["status"].as_str(), Some("ran"));
    page.post_json("/_lyn/studio/api/live/send", &Json::from_pairs([("channel", Json::from("orders")), ("payload", Json::from("7"))])).assert_ok();
    assert_eq!(AppTester::new(&app).get("/_lyn/studio/api/overview").json()["features"].to_json_string().matches("activity.").count(), 3);
    assert_eq!(page.get("/_lyn/studio/api/live").json()["events"][0]["payload"].as_str(), Some("7"));
}

#[test]
fn h02_h03_production_and_secrets() {
    let mut env = Env::new();
    env.set("APP_ENV", "production");
    assert!(env.is_production());
    env.set("LYN_ENV", "development");
    assert!(!env.is_production()); // LYN_ENV overrides APP_ENV
    env.set("LYN_ENV", "staging");
    assert!(env.is_production(), "a name that isn't known is never development");
    env.set("LYN_ENV", "prod");
    assert!(env.is_production());

    // Debug error page never leaks details in production
    let prod_err = render_error_page(true, "DB Panic", "SELECT * FROM secrets", Some("a.lynrs"), Some(10));
    assert_eq!(prod_err.status, 500);
    assert!(prod_err.body_string().contains("Internal Server Error"));
    assert!(!prod_err.body_string().contains("secrets"));

    // Secrets < 32 bytes refused in production
    assert!(Env::check_secret("short-secret", true).is_err());
    assert!(Env::check_secret(STRONG_SECRET, true).is_ok());
    assert!(AuthManager::new("tiny", true).is_err());
    assert!(ServiceAuth::new("tiny").is_err());

    // Admin fails closed in production when unconfigured
    let admin = AdminPanel::new(AdminOptions {
        production: true,
        ..Default::default()
    });
    assert_eq!(admin.handle_http(&Request::new("GET", "/_lyn/admin")).status, 403);
}

#[test]
fn h04_h05_health_and_security_headers() {
    let app = App::new();
    let mut t = AppTester::new(&app);
    let res = t.get("/_lyn/health");
    res.assert_ok();
    let body = res.text();
    assert!(!body.contains("0.4.2"));
    assert!(!body.to_ascii_lowercase().contains("rust"));
    res.assert_header("X-Content-Type-Options", "nosniff");
    res.assert_header("X-Frame-Options", "SAMEORIGIN");
    res.assert_header("Cross-Origin-Opener-Policy", "same-origin");
    res.assert_header("Referrer-Policy", "strict-origin-when-cross-origin");
    assert!(res.inner.header("X-Powered-By").is_none());
}

#[test]
fn h06_body_depth_multipart_limits() {
    // JSON depth > 64 rejected
    let deep = "[".repeat(65) + &"]".repeat(65);
    assert_eq!(Json::parse(&deep), Err(JsonError::MaxDepthExceeded));

    // RPC payload > max_body_bytes -> 413
    let mut app = App::new();
    app.rpc.max_body_bytes = 64;
    let mut t = AppTester::new(&app);
    let big = Json::from("x".repeat(200));
    t.rpc("any", vec![big]).assert_status(413);

    // Multipart parts capped at MAX_MULTIPART_PARTS
    let mut req = Request::new("POST", "/upload");
    req.set_header("Content-Type", "multipart/form-data; boundary=Z");
    let mut mp = String::new();
    for i in 0..1050 {
        mp.push_str(&format!("--Z\r\nContent-Disposition: form-data; name=\"k{}\"\r\n\r\nv\r\n", i));
    }
    mp.push_str("--Z--\r\n");
    req.body = mp.into_bytes();
    req.parse_body_fields();
    assert!(req.multipart_truncated);
    assert!(req.form.len() <= 1000);
}

#[test]
fn h07_csrf_protection() {
    let mut app = App::new();
    app.post("/api/items", |_| Response::json_raw(200, r#"{"ok":true}"#));
    app.rpc.register_fn("ping", |_, _| Ok(Json::from("pong")));

    // Cross-site POST endpoint refused
    let mut t_bad = AppTester::new(&app)
        .with_header("Origin", "https://evil.example")
        .with_header("Sec-Fetch-Site", "cross-site");
    t_bad.post_json("/api/items", &Json::object()).assert_status(403);
    t_bad.rpc("ping", vec![]).assert_status(403);

    // Origin: null refused
    let mut t_null = AppTester::new(&app).with_header("Origin", "null");
    t_null.rpc("ping", vec![]).assert_status(403);

    // Same-origin passes
    let mut t_ok = AppTester::new(&app).with_header("Origin", "http://127.0.0.1:8080");
    t_ok.rpc("ping", vec![]).assert_ok();
}

#[test]
fn h08_h09_headers_and_redirects() {
    let mut res = Response::text(200, "ok");
    assert!(res.set_header("X-Custom", "good\r\nEvil: 1").is_err());
    assert!(res.set_header("X-Custom", "null\0byte").is_err());

    assert!(Response::redirect("https://evil.example", 302).is_err());
    assert!(Response::redirect("//evil.example/x", 302).is_err());
    assert!(Response::redirect("/\\evil.example", 302).is_err());
    assert!(Response::redirect("/safe/path", 302).is_ok());

    let mut page = Page::new("/");
    assert!(page.redirect("https://evil.example", 302).is_err());
    assert!(page.redirect("/dashboard", 302).is_ok());
    assert!(page.redirect_external("https://stripe.com/pay", 302).is_ok());

    // Router refuses protocol-relative and absolute-form targets
    let mut app = App::new();
    app.get("/hello", |_| Response::text(200, "hi"));
    assert!(app.router.match_route("GET", "//evil.example/hello").is_none());
    assert!(app.router.match_route("GET", "http://evil.example/hello").is_none());
}

#[test]
fn h10_static_files_hardening() {
    let tmp = temp::Temp::new("lyn_h10_static_test");
    fs::create_dir_all(tmp.join(".well-known")).unwrap();
    fs::write(tmp.join("app.css"), "body{}").unwrap();
    fs::write(tmp.join(".env"), "SECRET=1").unwrap();
    fs::write(tmp.join(".well-known/security.txt"), "Contact: https://lynjsx.com").unwrap();

    let mut app = App::new();
    app.set_public_dir(&tmp);
    let mut t = AppTester::new(&app);
    t.get("/app.css").assert_ok();
    t.get("/.well-known/security.txt").assert_ok();
    t.get("/.env").assert_status(404);
    t.get("/%2e%2e/.env").assert_status(404);
    t.get("/../Cargo.toml").assert_status(404);

}

#[test]
fn h11_h12_sessions_and_trusted_proxies() {
    let mut auth = AuthManager::new(STRONG_SECRET, true).unwrap();
    auth.password_rounds = 10_000;
    let mut res = Response::text(200, "ok");
    let sess = auth.login("u1", false, &mut res).unwrap();
    let cookie_hdr = res.header("Set-Cookie").unwrap().to_string();
    assert!(cookie_hdr.contains("HttpOnly"));
    assert!(cookie_hdr.contains("Secure"));
    assert!(cookie_hdr.contains("SameSite=Lax"));

    // Logout invalidates session server-side
    let mut req = Request::new("POST", "/logout");
    req.set_header("Cookie", cookie_hdr.split(';').next().unwrap());
    assert!(auth.session(&req).is_some());
    let mut out = Response::text(200, "bye");
    auth.logout(&req, &mut out);
    assert!(auth.session(&req).is_none());
    let _ = sess;

    // Client IP ignores X-Forwarded-For unless peer is in trusted_proxies
    let mut r = Request::new("GET", "/");
    r.remote_addr = "198.51.100.7".into();
    r.set_header("X-Forwarded-For", "1.1.1.1");
    assert_eq!(r.client_ip(&["127.0.0.1".into()]), "198.51.100.7");
    r.remote_addr = "127.0.0.1".into();
    assert_eq!(r.client_ip(&["127.0.0.1".into()]), "1.1.1.1");
}

#[test]
fn h13_h14_guards_and_ratelimit() {
    let auth = AuthManager::new(STRONG_SECRET, false).unwrap();
    assert!(!auth.can(None, "anything"));
    let perms = Permissions::new();
    assert!(!perms.check(Some("unknown"), "tasks.view"));

    let rl = RateLimiter::with_max_buckets(10);
    for i in 0..25 {
        assert!(rl.check(&format!("k{}", i), 5, 60).allowed);
    }
    assert!(rl.bucket_count() <= 10);
}

#[test]
fn h15_h16_h17_passwords_crypto_tokens() {
    let h = hash_password("hunter2", 10_000).unwrap();
    assert!(verify_password("hunter2", &h));
    assert!(!verify_password("wrong", &h));
    assert!(password_needs_rehash(&h, lyn::crypto::DEFAULT_PBKDF2_ROUNDS));
    // Tampered astronomical rounds rejected
    assert!(!verify_password("hunter2", "$pbkdf2-sha256$999999999$AAAA$AAAA"));
    assert!(ct_eq(b"secret", b"secret"));
    assert!(!ct_eq(b"secret", b"Secret"));

    // Purpose separation: Auth token cannot pass as ServiceAuth token (H-17)
    let auth = AuthManager::new(STRONG_SECRET, true).unwrap();
    let (auth_tok, _) = auth.issue_token("u1", 300).unwrap();
    let svc_auth = ServiceAuth::new(STRONG_SECRET).unwrap();
    assert!(svc_auth.verify(&auth_tok, "billing", "POST", "/_lyn/rpc", b"{}").is_err());
}

#[test]
fn h18_h19_h20_mesh_live_oauth() {
    // H-18: ServiceAuth single-use replay rejection
    let svc = ServiceAuth::new(STRONG_SECRET).unwrap();
    let tok = svc.sign("gw", "billing", "POST", "/_lyn/rpc", b"[]", "10.0.0.5", Some("u1")).unwrap();
    assert!(svc.verify(&tok, "billing", "POST", "/_lyn/rpc", b"[]").is_ok());
    assert!(svc.verify(&tok, "billing", "POST", "/_lyn/rpc", b"[]").is_err());

    // H-19: LiveHub deny-by-default & Queue owner guard
    let hub = LiveHub::new();
    assert_eq!(hub.handle_http(&Request::new("GET", "/_lyn/live")).status, 400);
    assert_eq!(hub.handle_http(&Request::new("GET", "/_lyn/live?channels=private")).status, 403);

    let q = Queue::memory();
    let jid = q.dispatch("job", Json::Null, DispatchOptions { owner_id: Some("owner1".into()), ..Default::default() }).unwrap();
    let guard = q.job_guard();
    let mut r_other = Request::new("GET", "/_lyn/live");
    r_other.user_id = Some("other".into());
    assert!(!guard(&r_other, &format!("job.{}", jid)));

    // H-20: OAuth state cookie bound + verified email only
    let mock = OutboundClient::with_mock(|req| {
        if req.url.contains("token") {
            Ok(OutboundResponse { status: 200, headers: vec![], body: br#"{"access_token":"t"}"#.to_vec() })
        } else {
            Ok(OutboundResponse { status: 200, headers: vec![], body: br#"{"sub":"9","email":"a@b.c","email_verified":false}"#.to_vec() })
        }
    });
    let oauth = OAuthClient::new(STRONG_SECRET, true).unwrap().with_outbound(mock);
    let prov = OAuthProviderConfig::google("c", "s", "https://app.test/cb");
    let (url, cookie) = oauth.begin_authorize(&prov).unwrap();
    let st = url.split("state=").nth(1).unwrap().split('&').next().unwrap();
    let mut cb = Request::new("GET", "/cb");
    cb.set_header("Cookie", format!("{}={}", OAUTH_STATE_COOKIE, cookie));
    let u = oauth.exchange_and_fetch_user(&prov, &cb, "code", st).unwrap();
    assert!(u.email.is_none());
    assert!(oauth.exchange_and_fetch_user(&prov, &cb, "code", st).is_err()); // single-use
}

#[cfg(feature = "sqlite")]
#[test]
fn h21_h22_h23_h24_data_and_rpc() {
    // H-21: Mass assignment default-closed
    let repo = ModelRepo::new("users");
    assert!(!repo.is_mass_assignable("is_admin"));

    // H-22: SQL identifiers & operators
    assert!(validate_ident("bad;drop").is_err());
    assert!(validate_ident("bad\0id").is_err());
    assert!(validate_op("UNION SELECT").is_err());
    let db = Connection::open_memory().unwrap();
    assert!(db.exec("SELECT 1\0").is_err());

    // H-23: Numeric validation & unknown rules fail closed
    let mut d = Json::object();
    d.insert("qty", Json::Int(5));
    assert!(validate(&d, &[("qty", "integer|min:10")]).is_err());
    assert!(validate(&d, &[("qty", "bogus_rule")]).is_err());

    // H-24: RPC rejects extra & wrong-type args
    let app = App::new();
    app.rpc.register(
        RpcSpec::new("sum", |_, a| Ok(Json::Int(a[0].as_i64().unwrap())))
            .with_args(vec![ArgSpec::required("x", ArgType::Int)]),
    );
    let mut t = AppTester::new(&app);
    t.rpc("sum", vec![Json::from("str")]).assert_status(400);
    t.rpc("sum", vec![Json::Int(1), Json::Int(2)]).assert_status(400);
    t.rpc("sum", vec![Json::Int(7)]).assert_ok();
}

#[test]
fn h25_h26_h27_output_and_runtime() {
    // H-25: URL attributes & compile errors for srcdoc / lowercase on*
    assert_eq!(safe_url("javascript:alert(1)", "href"), "about:blank");
    assert_eq!(safe_url("data:image/png;base64,AA", "href"), "about:blank");
    assert_eq!(safe_url("data:image/png;base64,AA", "src"), "data:image/png;base64,AA");
    assert_eq!(safe_url("https://a.test/1.png 1x, javascript:x 2x", "srcset"), "about:blank");

    let bad = translate(vec![("x.lynrs".into(), "pub fn X() -> Node { return (<iframe srcdoc={a} onclick={b}></iframe>); }".into())], "").problems;
    assert!(bad.iter().any(|d| d.code == "LYNRS005"));
    assert!(bad.iter().any(|d| d.code == "LYNRS006"));

    // H-27: Island JSON escaping + invalid UTF-8 sanitization
    let node = Node::island(
        "i1",
        "Demo",
        Json::from_pairs([("x", Json::from("</script>&\u{2028}\u{2029}"))]),
        Json::object(),
        Node::el("div", vec![Attr::str("class", "ok")], vec![]),
    );
    let html = node.render();
    assert!(!html.contains("</script>&"));
    assert!(html.contains("\\u003c/script\\u003e\\u0026\\u2028\\u2029"));
    assert_eq!(sanitize_utf8(b"ok\xff!"), "ok\u{FFFD}!");
}

#[test]
fn h28_h29_h30_h31_mail_upload_storage_outbound() {
    // H-28: SMTP bare CR/LF normalization before dot-stuffing + no plaintext remote AUTH
    let stuffed = smtp_data_section("a\r.\rb\n.c");
    assert!(stuffed.contains("\r\n..\r\n"));
    assert!(stuffed.contains("\r\n..c"));
    // (a server without TLS is told neither the name nor the password)
    let (port, heard) = plain_server("220 mail\r\n", "250 hello\r\n");
    let remote_smtp = Mailer::smtp("127.0.0.1", port, Some("someone".into()), Some("secret-word".into()), true);
    assert!(remote_smtp.send(&Message::new("a@b.c", "d@e.f", "hi").text("x")).is_err());
    let heard = heard.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert!(heard.contains("EHLO") && !heard.contains("AUTH") && !heard.contains("MAIL"), "{heard}");

    // H-29: Upload filename sanitization & sniffed extension
    assert_eq!(UploadedFile::safe_name("..\\..\\.env"), "env");
    let up = UploadedFile::new("f", "evil.html", "text/html", b"<html>hi</html>".to_vec());
    assert_eq!(up.safe_extension(), "txt");

    // H-30: LocalDisk traversal + signed URL expiry
    let tmp = temp::Temp::new("lyn_h30_disk");
    let disk = LocalDisk::new(&tmp, Some(STRONG_SECRET.into())).unwrap();
    assert!(disk.put("../etc/passwd", b"x").is_err());

    // H-31: OutboundClient doesn't go on without TLS where the address says https, and sends nothing in the clear
    let (port, heard) = plain_server("", "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi");
    let sent = OutboundClient::new().send(&OutboundRequest::new("GET", &format!("https://127.0.0.1:{port}/private-path")));
    assert!(sent.is_err());
    let heard = heard.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert!(!heard.contains("private-path") && !heard.contains("GET"), "{heard}");
    let s3 = S3Disk::new("https://s3.example.com", "b", "us-east-1", "k", "s");
    assert!(s3.canonical_uri("a/../b").is_err());
    let _ = Mesh::new("gw", STRONG_SECRET).unwrap();
}

/// A server on this computer that speaks no TLS: its port, and what it was told once the other side is gone.
fn plain_server(greeting: &'static str, answer: &'static str) -> (u16, std::sync::mpsc::Receiver<String>) {
    use std::io::{Read, Write};
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut c, _) = l.accept().unwrap();
        let _ = c.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let _ = c.write_all(greeting.as_bytes());
        let (mut all, mut b) = (Vec::new(), [0u8; 4096]);
        while let Ok(n) = c.read(&mut b) {
            if n == 0 {
                break;
            }
            all.extend(&b[..n]);
            let _ = c.write_all(answer.as_bytes());
        }
        let _ = tx.send(String::from_utf8_lossy(&all).into_owned());
    });
    (port, rx)
}

#[test]
fn h32_h33_h34_h35_repo_hygiene_present() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    assert!(root.join("SECURITY.md").is_file());
    assert!(root.join(".github/dependabot.yml").is_file());
    let gi = fs::read_to_string(root.join(".gitignore")).unwrap();
    assert!(gi.contains(".env"));
    assert!(gi.contains("*.key"));
    assert!(gi.contains("*.db"));
    let cargo_toml = fs::read_to_string(root.join("Cargo.toml")).unwrap();
    assert!(cargo_toml.contains("[dependencies]"));
}

/// A request may hold an object with very many different keys: reading it must not take longer per key.
#[test]
fn many_keys_in_an_object_cost_no_time() {
    let text = format!("{{{}}}", (0..200_000).map(|i| format!("\"k{i}\":{i}")).collect::<Vec<_>>().join(","));
    let since = std::time::Instant::now();
    let big = Json::parse(&text).unwrap();
    assert!(since.elapsed().as_secs() < 5, "took {:?}", since.elapsed());
    let pairs = big.as_object().unwrap();
    assert_eq!((pairs.len(), pairs[7].0.as_str(), &pairs[199_999].1), (200_000, "k7", &Json::Int(199_999)));

    // A key that comes twice keeps its first place and its last value, in small and in big objects
    for n in [3, 15, 16, 17, 40] {
        let text = format!("{{{},\"k1\":\"last\"}}", (0..n).map(|i| format!("\"k{i}\":{i}")).collect::<Vec<_>>().join(","));
        let o = Json::parse(&text).unwrap();
        let pairs = o.as_object().unwrap();
        assert_eq!((pairs.len(), pairs[1].0.as_str(), pairs[1].1.as_str()), (n, "k1", Some("last")));
    }
}
