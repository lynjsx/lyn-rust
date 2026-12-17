//! What an app's server does around the app's own code (`tests/server_app`): proxies, cookies, guards, the Admin Console,
//! Studio, jobs, and the command that builds and runs it.



mod common;
use common::Server;

const APP: &str = "tests/server_app";
const JSON: &str = "Content-Type: application/json";

fn from(ip: &str) -> String {
    format!("X-Forwarded-For: {ip}")
}

/// Behind a proxy that the app trusts, each visitor has their own count of attempts to sign in to the Console.
#[test]
fn the_console_counts_attempts_by_visitor() {
    let attempt = |s: &Server, ip: &str| s.ask("POST", "/_lyn/admin/api/login", &["X-Lyn-Admin: 1", JSON, &from(ip)], r#"{"password":"guess"}"#).0;
    let s = Server::start(APP, &[("LYN_ADMIN_PASSWORD", "open sesame"), ("LYN_TRUSTED_PROXIES", "127.0.0.0/8")]);
    for _ in 0..10 {
        assert_eq!(attempt(&s, "203.0.113.1"), 401);
    }
    assert_eq!((attempt(&s, "203.0.113.1"), attempt(&s, "203.0.113.2")), (429, 401));
    // Nobody else's word is taken for it
    let s = Server::start(APP, &[("LYN_ADMIN_PASSWORD", "open sesame")]);
    for n in 0..10 {
        assert_eq!(attempt(&s, &format!("203.0.113.{n}")), 401);
    }
    assert_eq!(attempt(&s, "203.0.113.99"), 429);
}

#[test]
fn cookies_of_server_functions_are_secure_over_https() {
    let cookie = |env: &[(&str, &str)], more: &[&str]| {
        let mut h = vec![JSON, "X-Lyn-Rpc: 1"];
        h.extend(more);
        let (status, head, body) = Server::start(APP, env).ask("POST", "/_lyn/rpc", &h, r#"{"fn":"choose","args":["dark"]}"#);
        assert_eq!(status, 200, "{body}");
        head.lines().find(|l| l.starts_with("Set-Cookie: theme=dark")).unwrap().contains("; Secure")
    };
    let https = "X-Forwarded-Proto: https";
    assert!(!cookie(&[], &[]));
    assert!(!cookie(&[], &[https]), "anyone can say so");
    assert!(cookie(&[("LYN_TRUSTED_PROXIES", "127.0.0.1")], &[https]));
    assert!(cookie(&[("LYN_ENV", "production"), ("APP_SECRET", "0123456789abcdef0123456789abcdef")], &[]));
}
