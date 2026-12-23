//! What the Admin Console answers when something is missing, odd, or asked by somebody who may not. `tests/parity.rs` has
//! the usual answers, from an app that runs.

use super::*;
use crate::auth::AuthUser;
use crate::http::rpc::RpcError;

fn request(method: &str, path: &str, body: &str) -> Request {
    let mut r = Request::new(method, format!("/_lyn/admin{}", path));
    r.set_header("X-Lyn-Admin", "1");
    r.set_header("Host", "localhost:8080");
    r.body = body.as_bytes().to_vec();
    r
}

fn answer(p: &AdminPanel, r: &Request) -> (u16, Json) {
    let a = p.handle_http(r);
    (a.status, Json::parse(&a.body_string()).unwrap_or_else(|_| Json::from(a.body_string())))
}

fn get(p: &AdminPanel, what: &str) -> (u16, Json) {
    answer(p, &request("GET", &format!("/api/{}", what), ""))
}

fn post(p: &AdminPanel, what: &str, body: &str) -> (u16, Json) {
    answer(p, &request("POST", &format!("/api/{}", what), body))
}

fn as_user(method: &str, what: &str, body: &str, user: &str) -> Request {
    let mut r = request(method, &format!("/api/{}", what), body);
    r.user_id = Some(user.into());
    r
}

fn said(answer: &(u16, Json)) -> &str {
    answer.1["error"].as_str().unwrap_or_else(|| panic!("no error: {} {}", answer.0, answer.1.to_json_string()))
}

/// The Console of this computer in development.
fn console() -> AdminPanel {
    AdminPanel::new(AdminOptions::default())
}

fn accounts() -> AuthManager {
    let mut auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
    auth.password_rounds = 10_000;
    for (id, role) in [("ada", "admin"), ("bob", "clerk"), ("cleo", "clerk")] {
        auth.create_user_with_password(id, &format!("{}@example.com", id), id, "coffee and tea", vec![role.into()]).unwrap();
    }
    auth
}

// --- The pages ---------------------------------------------------------------------------------------------------------

#[test]
fn what_isnt_there_and_other_methods() {
    let p = console();
    let ask = |method: &str, path: &str| {
        let r = p.handle_http(&request(method, path, ""));
        (r.status, r.header("Allow").unwrap_or("").to_string())
    };
    for path in ["", "/", "/login"] {
        assert_eq!(ask("GET", path).0, 200, "{path}");
        assert_eq!(ask("HEAD", path).0, 200, "{path}");
        assert_eq!(ask("POST", path), (405, "GET, HEAD".into()), "{path}");
    }
    assert_eq!((ask("GET", "/nothing").0, ask("GET", "/api/nothing").0, ask("GET", "/api/").0, ask("GET", "/api/../schema").0), (404, 404, 404, 404));
    for (method, what, allowed) in [
        ("POST", "schema", "GET"), ("GET", "invoke", "POST"), ("POST", "docs", "GET"), ("GET", "login", "POST"), ("GET", "logout", "POST"), ("GET", "dev-login", "POST"),
        ("POST", "rbac", "GET"), ("DELETE", "rbac/inspect", "GET"), ("GET", "rbac/roles", "POST, DELETE"), ("PUT", "rbac/groups", "POST, DELETE"), ("PATCH", "rbac/permissions", "POST, DELETE"),
    ] {
        assert_eq!(ask(method, &format!("/api/{what}")), (405, allowed.into()), "{method} {what}");
    }
    // The page's own header, and no other site
    for (header, value) in [("X-Lyn-Admin", "0"), ("Sec-Fetch-Site", "cross-site"), ("Sec-Fetch-Site", "same-site"), ("Origin", "https://evil.example"), ("Origin", "null")] {
        for what in ["schema", "login", "dev-login", "logout"] {
            let mut r = request(if what == "schema" { "GET" } else { "POST" }, &format!("/api/{what}"), "{}");
            r.set_header(header, value);
            assert_eq!(p.handle_http(&r).status, 403, "{header}: {value} of {what}");
        }
    }
}

#[test]
fn whom_it_answers_in_development() {
    let p = console();
    let mut r = request("GET", "/api/schema", "");
    r.set_header("Host", "admin.example.com");
    let a = answer(&p, &r);
    assert!(a.0 == 403 && said(&a).contains("LYN_ADMIN_HOSTS=admin.example.com"), "{}", said(&a));
    let mut far = request("GET", "/api/schema", "");
    far.remote_addr = "192.0.2.7".into();
    let a = answer(&p, &far);
    assert!(a.0 == 403 && said(&a).contains("restricted to localhost"), "{}", said(&a));
    assert_eq!((p.identity(&far), p.identity(&request("GET", "", ""))), (None, Some("dev-local-admin".into())));
    p.set_hosts(vec!["Admin.example.com".into()]);
    assert_eq!(answer(&p, &r).0, 200, "a name that the app has given");
}

#[test]
fn everything_is_off_in_production_until_somebody_is_named() {
    let p = AdminPanel::new(AdminOptions { production: true, ..Default::default() });
    for (method, path) in [("GET", ""), ("GET", "/login"), ("GET", "/api/schema"), ("POST", "/api/invoke"), ("POST", "/api/login"), ("POST", "/api/dev-login"), ("GET", "/api/rbac"), ("GET", "/api/docs"), ("GET", "/x")] {
        assert_eq!(p.handle_http(&request(method, path, "{}")).status, 403, "{method} {path}");
    }
    assert_eq!(p.identity(&request("GET", "", "")), None);
    // An empty password is none
    let p = AdminPanel::new(AdminOptions { production: true, admin_password: Some(String::new()), admin_password_hash: Some(String::new()), ..Default::default() });
    assert_eq!(post(&p, "login", r#"{"username":"admin","password":""}"#).0, 403);
}

// --- Signing in --------------------------------------------------------------------------------------------------------

fn cookie_of(r: &Response) -> String {
    r.header("Set-Cookie").and_then(|c| c.split(';').next()).unwrap_or("").to_string()
}

fn sign_in(p: &AdminPanel, name: &str, password: &str) -> (u16, String) {
    let body = Json::from_pairs([("email", Json::from(name)), ("password", Json::from(password))]).to_json_string();
    let r = p.handle_http(&request("POST", "/api/login", &body));
    (r.status, cookie_of(&r))
}

fn with_cookie(p: &AdminPanel, cookie: &str) -> u16 {
    let mut r = request("GET", "/api/schema", "");
    r.set_header("Cookie", cookie);
    p.handle_http(&r).status
}

#[test]
fn what_is_typed_can_be_anything() {
    let p = AdminPanel::new(AdminOptions { admin_password: Some("çafé \"🫖\"".into()), ..Default::default() });
    let (empty, text) = ("Email/username and password are required.", "\"email\" must be text");
    for (n, (body, status, why)) in [
        ("", 422, empty), ("{}", 422, empty), (r#"{"email":null,"password":null}"#, 422, empty), (r#"{"email":"admin"}"#, 422, empty), (r#"{"email":"  ","password":"x"}"#, 422, empty),
        ("{", 400, "Send a JSON object"), ("null", 400, "Send a JSON object"), ("[]", 400, "Send a JSON object"), ("7", 400, "Send a JSON object"),
        (r#"{"email":["admin"],"password":"x"}"#, 422, text), (r#"{"email":{"a":1}}"#, 422, text), (r#"{"email":true}"#, 422, text),
    ].into_iter().enumerate() {
        let p = if n == 0 { p.clone() } else { AdminPanel::new(p.opts.clone()) };
        let a = post(&p, "login", body);
        assert_eq!((a.0, said(&a)), (status, why), "{body}");
    }
    let p = AdminPanel::new(p.opts.clone());
    assert_eq!(sign_in(&p, "admin\0", "çafé \"🫖\"").0, 401);
    assert_eq!(sign_in(&p, &"a".repeat(100_000), "</script>").0, 401);
    assert_eq!(post(&p, "login", r#"{"email":1,"password":2}"#).0, 401, "a number is what was typed");
    let (status, cookie) = sign_in(&p, " Admin ", "çafé \"🫖\"");
    assert_eq!((status, with_cookie(&p, &cookie)), (200, 200));
    // Signing in again ends the session of before
    let mut r = request("POST", "/api/login", "{\"username\":\"admin\",\"password\":\"çafé \\\"🫖\\\"\"}");
    r.set_header("Cookie", cookie.as_str());
    let r = p.handle_http(&r);
    assert_eq!((r.status, with_cookie(&p, &cookie_of(&r)), with_cookie(&p, &cookie)), (200, 200, 401));
}

#[test]
fn a_session_must_be_the_one_that_was_given() {
    let p = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() });
    let (_, cookie) = sign_in(&p, "admin", "open sesame");
    let token = cookie.split_once('=').unwrap().1.to_string();
    let other = |t: &str| with_cookie(&p, &format!("{}={}", ADMIN_SESSION_COOKIE, t));
    let changed = format!("{}{}", if token.starts_with('0') { '1' } else { '0' }, &token[1..]);
    assert_eq!((other(&token), other(&changed), other(&token[1..]), other(""), other("%00"), other(&crate::crypto::sha256_hex(token.as_bytes()))), (200, 401, 401, 401, 401, 401));
    // The page is the one to sign in with, and an API call is told
    let mut page = request("GET", "", "");
    page.set_header("Cookie", format!("{}={}", ADMIN_SESSION_COOKIE, changed));
    let r = p.handle_http(&page);
    assert!(r.status == 200 && r.body_string().contains("devAccounts"), "{}", r.status);
    page.set_header("Accept", "application/json");
    assert_eq!(p.handle_http(&page).status, 401);
}

#[test]
fn the_hash_of_a_password_does_too() {
    let hash = crate::crypto::hash_password("open sesame", 10_000).unwrap();
    let p = AdminPanel::new(AdminOptions { production: true, admin_password_hash: Some(hash), ..Default::default() });
    let (status, cookie) = sign_in(&p, "admin", "open sesame");
    assert_eq!((status, with_cookie(&p, &cookie), sign_in(&p, "admin", "sesame").0), (200, 200, 401));
    let r = p.handle_http(&request("POST", "/api/login", r#"{"username":"admin","password":"open sesame"}"#));
    let set = r.header("Set-Cookie").unwrap().to_string();
    assert!(["HttpOnly", "Secure", "SameSite=Lax"].iter().all(|a| set.contains(a)), "{set}");
}

#[test]
fn the_apps_own_sign_in() {
    let p = console();
    assert_eq!(post(&p, "login", r#"{"email":"a","password":"b"}"#).0, 400, "there is nothing to sign in with");
    p.set_login(|name, password| (password == "pass").then(|| name.to_uppercase()));
    p.set_users(|| vec![ConsoleUser { id: "ADA".into(), name: "Ada Lovelace".into(), email: "ada@example.com".into() }]);
    assert_eq!(get(&p, "schema").0, 401, "from then on nobody gets in without");
    assert_eq!(sign_in(&p, "ada", "guess").0, 401);
    let user = |name: &str| post(&p, "login", &format!(r#"{{"email":"{name}","password":"pass"}}"#)).1["user"].to_json_string();
    assert_eq!(user("ada"), r#"{"id":"ADA","name":"Ada Lovelace","email":"ada@example.com","role":"admin"}"#);
    assert_eq!(user("bob"), r#"{"id":"BOB","name":"bob","email":"bob","role":"admin"}"#, "whom the app lets in, and doesn't list");
    let (_, cookie) = sign_in(&p, "ada", "pass");
    let mut r = request("GET", "", "");
    r.set_header("Cookie", cookie.as_str());
    assert_eq!((p.session_user(&r), p.identity(&r)), (Some("ADA".into()), Some("ada@example.com".into())));
    assert_eq!((p.session_user(&request("GET", "", "")), p.identity(&request("GET", "", ""))), (None, None));
}

#[test]
fn accounts_that_are_gone_or_have_another_role() {
    let auth = accounts();
    let p = console();
    p.attach_auth(auth.clone(), auth.permissions.clone());
    let (_, cookie) = sign_in(&p, "ada@example.com", "coffee and tea");
    assert_eq!(with_cookie(&p, &cookie), 200);
    // An ability: who has it gets in, and who loses it is told so at once
    p.set_ability("console.open");
    p.set_asks({ let auth = auth.clone(); move |r, a| r.user_id.as_ref().is_some_and(|u| auth.permissions.check(Some(u), a)) });
    let as_who = |cookie: &str| { let mut r = request("GET", "", ""); r.set_header("Cookie", cookie); (p.session_user(&r), p.identity(&r), p.handle_http(&r)) };
    let (user, identity, page) = as_who(&cookie);
    assert_eq!((with_cookie(&p, &cookie), user, identity, page.status), (403, None, None, 403), "an administrator, without the ability that the app names");
    assert!(page.body_string().contains("Signed-in account lacks the required &#39;console.open&#39; permission."), "{}", page.body_string());
    let a = post(&p, "login", r#"{"email":"bob@example.com","password":"coffee and tea"}"#);
    assert_eq!((a.0, said(&a)), (403, "Account does not have the required 'console.open' permission."));
    let role = auth.permissions.create_role("Console", "", "").unwrap();
    auth.permissions.set_role_permissions(role.id, vec!["console.*".into()]).unwrap();
    auth.permissions.assign_role_to_user("bob", role.id).unwrap();
    let (status, cookie) = sign_in(&p, "bob@example.com", "coffee and tea");
    assert_eq!((status, with_cookie(&p, &cookie)), (200, 200));
    assert_eq!(as_who(&cookie).0.as_deref(), Some("bob"));
    auth.permissions.set_role_permissions(role.id, vec![]).unwrap();
    assert_eq!((with_cookie(&p, &cookie), as_who(&cookie).0), (403, None));
    auth.permissions.set_role_permissions(role.id, vec!["console.open".into()]).unwrap();
    assert_eq!(with_cookie(&p, &cookie), 200, "they are still signed in");
    // Somebody of the app without it is told, not asked to sign in
    let a = p.handle_http(&{ let mut r = request("GET", "", ""); r.user_id = Some("cleo".into()); r });
    assert!(a.status == 403 && a.body_string().contains("console.open"), "{}", a.status);
}

/// An account that was removed: its session ends, also one that was picked with a click.
#[test]
fn an_account_that_was_removed() {
    use std::sync::Mutex;
    let there = Arc::new(Mutex::new(vec!["1".to_string(), "2".to_string()]));
    let p = console();
    let list = there.clone();
    p.set_users(move || list.lock().unwrap().iter().map(|id| ConsoleUser { id: id.clone(), name: String::new(), email: String::new() }).collect());
    let perms = Permissions::new();
    let role = perms.create_role("Owner", "", "").unwrap();
    perms.assign_role_to_user("1", role.id).unwrap();
    p.attach_permissions(perms.clone());
    let pick = |body: &str| { let r = p.handle_http(&request("POST", "/api/dev-login", body)); (r.status, cookie_of(&r)) };
    for (body, status) in [("", 422), ("[]", 400), (r#"{"id":null}"#, 422), (r#"{"id":"  "}"#, 422), (r#"{"id":{"a":1}}"#, 422), (r#"{"id":"1x"}"#, 403), (r#"{"id":"01"}"#, 403), (r#"{"id":"2"}"#, 403), (r#"{"id":"1'--"}"#, 403)] {
        assert_eq!(pick(body).0, status, "{body}");
    }
    let user = |cookie: &str| p.session_user(&{ let mut r = request("GET", "", ""); r.set_header("Cookie", cookie); r });
    let (status, cookie) = pick(r#"{"id":1}"#);
    assert_eq!((status, user(&cookie)), (200, Some("1".into())));
    there.lock().unwrap().remove(0);
    assert_eq!((user(&cookie), pick(r#"{"id":"1"}"#).0), (None, 403));
}

#[test]
fn a_guard_alone_decides() {
    let p = console();
    p.set_guard(|r| r.header("x-staff") == Some("yes"));
    let mut staff = request("GET", "", "");
    staff.set_header("X-Staff", "yes");
    staff.user_email = Some("eve@example.com".into());
    assert_eq!((p.handle_http(&staff).status, p.identity(&staff)), (200, Some("eve@example.com".into())));
    let r = p.handle_http(&request("GET", "", ""));
    assert!(r.status == 403 && r.body_string().contains("rejected by the configured admin guard"), "{}", r.status);
    assert_eq!(said(&get(&p, "schema")), "Forbidden");
    // (a session of before the guard was there is none now)
    let auth = accounts();
    let q = console();
    q.attach_auth(auth.clone(), auth.permissions.clone());
    let (_, cookie) = sign_in(&q, "ada@example.com", "coffee and tea");
    assert_eq!(with_cookie(&q, &cookie), 200);
    q.set_guard(|_| false);
    assert_eq!(with_cookie(&q, &cookie), 403);
}

/// Behind some proxies an address is a name or nothing: it is counted as it is.
#[test]
fn attempts_from_an_address_that_isnt_one() {
    let p = AdminPanel::new(AdminOptions { production: true, admin_password: Some("open sesame".into()), ..Default::default() });
    let from = |ip: &str| {
        let mut r = request("POST", "/api/login", r#"{"email":"admin","password":"guess"}"#);
        r.visitor_ip = ip.into();
        p.handle_http(&r).status
    };
    assert_eq!((0..11).map(|_| from("unix:/run/app.sock")).filter(|s| *s == 429).count(), 1);
    assert_eq!((from("::ffff:10.0.0.7"), from("[2001:db8::1]")), (401, 401), "others aren't held up");
}

/// Signing in with one click: at this computer only, by its own names, and only while nothing else says who may come in.
#[test]
fn one_click_is_for_the_developer_only() {
    let auth = accounts();
    let with = |opts: AdminOptions| {
        let p = AdminPanel::new(opts);
        p.attach_auth(auth.clone(), auth.permissions.clone());
        p
    };
    let to = |p: &AdminPanel, method: &str, path: &str, headers: &[(&str, &str)], cookie: &str| {
        let mut r = request(method, path, r#"{"id":"ada"}"#);
        headers.iter().for_each(|(name, value)| r.set_header(name, *value));
        if !cookie.is_empty() {
            r.set_header("Cookie", cookie);
        }
        p.handle_http(&r)
    };
    let here: [&[(&str, &str)]; 5] = [&[], &[("Host", "127.0.0.1:8080")], &[("Host", "[::1]:8080")], &[("Host", "app.localhost")], &[("Origin", "http://localhost:8080"), ("Sec-Fetch-Site", "same-origin")]];
    let away: [&[(&str, &str)]; 8] = [
        &[("Host", "abc.example-tunnel.dev"), ("X-Forwarded-For", "203.0.113.9"), ("Origin", "https://abc.example-tunnel.dev")],
        &[("X-Forwarded-For", "203.0.113.9")],
        &[("X-Forwarded-For", "127.0.0.1, 203.0.113.9")],
        &[("Forwarded", "for=127.0.0.1, for=\"[2001:db8::7]:4711\";proto=https")],
        &[("Fly-Client-IP", "203.0.113.9")],
        &[("Host", "abc.example-tunnel.dev")], // (a tunnel that says nothing of its visitor)
        &[("Host", "evil.test")],
        &[("Host", "192.168.1.5")],
    ];
    for hosts in [vec![], vec!["abc.example-tunnel.dev".to_string(), "evil.test".to_string(), "192.168.1.5".to_string()]] {
        let p = with(AdminOptions { allowed_hosts: hosts.clone(), ..Default::default() });
        for h in here {
            assert!(to(&p, "GET", "/login", h, "").body_string().contains("ada@example.com"), "{h:?}");
            let r = to(&p, "POST", "/api/dev-login", h, "");
            let cookie = cookie_of(&r);
            assert_eq!((r.status, to(&p, "GET", "/api/schema", h, &cookie).status), (200, 200), "{h:?}");
            // The cookie somewhere else: it says nothing there, and the session is over
            assert!(matches!(to(&p, "GET", "/api/schema", away[0], &cookie).status, 401 | 403));
        }
        for h in away {
            assert!(!to(&p, "GET", "/login", h, "").body_string().contains("ada@example.com"), "{hosts:?} {h:?}");
            let r = to(&p, "POST", "/api/dev-login", h, "");
            assert_eq!((r.status, cookie_of(&r)), (403, String::new()), "{hosts:?} {h:?}");
        }
        let mut far = request("POST", "/api/dev-login", r#"{"id":"ada"}"#);
        far.remote_addr = "192.168.1.20".into();
        assert_eq!(p.handle_http(&far).status, 403, "from the network");
    }
    // The developer at another name of this computer is told where it works. A tunnel's visitor isn't: it doesn't work for them
    let p = with(AdminOptions { allowed_hosts: vec!["my-app.test".into(), "abc.example-tunnel.dev".into()], ..Default::default() });
    let told = |p: &AdminPanel, h: &[(&str, &str)]| to(p, "GET", "/login", h, "").body_string().contains(r#""openAtLocalhost":true"#);
    assert_eq!((told(&p, &[("Host", "my-app.test:8080")]), told(&p, &[]), told(&p, away[0])), (true, false, false));
    let sealed = with(AdminOptions { allowed_hosts: vec!["my-app.test".into()], admin_password: Some("open sesame".into()), ..Default::default() });
    assert!(!told(&sealed, &[("Host", "my-app.test")]), "a password decides");
    let nobody = AdminPanel::new(AdminOptions { allowed_hosts: vec!["my-app.test".into()], ..Default::default() });
    assert!(!told(&nobody, &[("Host", "my-app.test")]), "no accounts");
    // Without a Host, as HTTP/1.0 has it, the connection decides
    let mut bare = request("POST", "/api/dev-login", r#"{"id":"ada"}"#);
    bare.headers.remove("host");
    assert_eq!(p.handle_http(&bare).status, 200);
    // Where a password or a rule of the app decides, a click doesn't, and what was picked before is over
    let hash = crate::crypto::hash_password("open sesame", 10_000).unwrap();
    let password = |p: Option<&str>, h: Option<&str>| AdminOptions { admin_password: p.map(str::to_string), admin_password_hash: h.map(str::to_string), ..Default::default() };
    let rules: [(&str, AdminPanel); 5] = [
        ("a password", with(password(Some("open sesame"), None))),
        ("a hash", with(password(None, Some(&hash)))),
        ("an ability", { let p = with(AdminOptions::default()); p.set_ability("console.open"); p.set_asks(|_, _| false); p }),
        ("a sign-in", { let p = with(AdminOptions::default()); p.set_login(|_, _| None); p }),
        ("a guard", { let p = with(AdminOptions::default()); p.set_guard(|_| false); p }),
    ];
    let plain = with(AdminOptions::default());
    for (what, p) in &rules {
        let picked = cookie_of(&to(&plain, "POST", "/api/dev-login", &[], ""));
        assert_eq!(to(&plain, "GET", "/api/schema", &[], &picked).status, 200);
        let p = AdminPanel { sessions: plain.sessions.clone(), ..p.clone() };
        assert!(matches!(to(&p, "GET", "/api/schema", &[], &picked).status, 401 | 403), "{what}: what was picked before");
        assert!(!to(&p, "GET", "/login", &[], "").body_string().contains("ada@example.com"), "{what}");
        assert_eq!(to(&p, "POST", "/api/dev-login", &[], "").status, 403, "{what}");
    }
    // Another password of the account ends it too, and one from before sessions said how they began
    let picked = cookie_of(&to(&plain, "POST", "/api/dev-login", &[], ""));
    auth.set_password("ada", "another one", None).unwrap();
    assert_eq!(to(&plain, "GET", "/api/schema", &[], &picked).status, 401);
    let picked = cookie_of(&to(&plain, "POST", "/api/dev-login", &[], ""));
    plain.sessions.forget_marks();
    assert_eq!(to(&plain, "GET", "/api/schema", &[], &picked).status, 401);
}

/// A password lets the Console be asked by other names on a server. While the app is developed, another site's page could
/// use one to reach this computer.
#[test]
fn a_password_keeps_the_check_of_names_in_development() {
    let p = |production: bool, hosts: &[&str]| AdminPanel::new(AdminOptions { production, admin_password: Some("open sesame".into()), allowed_hosts: hosts.iter().map(|h| h.to_string()).collect(), ..Default::default() });
    let sign_in = |p: &AdminPanel, host: &str| {
        let mut r = request("POST", "/api/login", r#"{"username":"admin","password":"open sesame"}"#);
        r.set_header("Host", host);
        r.set_header("Origin", format!("https://{host}"));
        r.set_header("X-Forwarded-For", "203.0.113.9");
        p.handle_http(&r).status
    };
    let tunnel = "abc.example-tunnel.dev";
    assert_eq!((sign_in(&p(false, &[]), tunnel), sign_in(&p(false, &["other.test"]), tunnel), sign_in(&p(false, &[tunnel]), tunnel)), (403, 403, 200));
    assert_eq!((sign_in(&p(false, &[]), "localhost:8080"), sign_in(&p(false, &[tunnel]), "localhost"), sign_in(&p(false, &[]), "192.168.1.5:8080")), (200, 200, 200), "the password counts from everywhere");
    assert_eq!((sign_in(&p(true, &[]), "shop.test"), sign_in(&p(true, &["shop.test"]), "shop.test"), sign_in(&p(true, &["shop.test"]), "localhost")), (200, 200, 403), "in production");
    // With a rule of the app, any name does in development too, unless some are given
    let q = console();
    q.set_guard(|_| true);
    let named = |host: &str| { let mut r = request("GET", "/api/schema", ""); r.set_header("Host", host); q.handle_http(&r).status };
    assert_eq!(named(tunnel), 200);
    q.set_hosts(vec!["shop.test".into()]);
    assert_eq!((named(tunnel), named("shop.test")), (403, 200));
}

/// The Console of an app that has nothing to sign in with is the developer's, like Studio.
#[test]
fn the_console_without_a_sign_in_stays_here() {
    let p = console();
    p.set_hosts(vec!["myapp.test".into(), "abc.example-tunnel.dev".into()]);
    let ask = |headers: &[(&str, &str)]| {
        let mut r = request("GET", "/api/schema", "");
        headers.iter().for_each(|(name, value)| r.set_header(name, *value));
        (p.handle_http(&r).status, p.identity(&r).is_some())
    };
    assert_eq!((ask(&[]), ask(&[("Host", "myapp.test")])), ((200, true), (200, true)), "a name of /etc/hosts still works");
    for h in [&[("X-Forwarded-For", "203.0.113.9")][..], &[("Host", "abc.example-tunnel.dev"), ("X-Forwarded-For", "203.0.113.9")], &[("X_Forwarded_For", "203.0.113.9")], &[("X-Client-IP", "203.0.113.9")], &[("Host", "evil.test")]] {
        assert_eq!(ask(h), (403, false), "{h:?}");
    }
}

/// Sessions of the app's database: another process has them too, and one that has ended is gone from there.
#[cfg(feature = "sqlite")]
#[test]
fn sessions_of_the_database() {
    use crate::db::Connection;
    let db = Connection::open_sqlite(":memory:", true).unwrap();
    let opts = AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() };
    let (one, two) = (AdminPanel::new(opts.clone()), AdminPanel::new(opts));
    one.use_database(&db);
    two.use_database(&db);
    assert_eq!(with_cookie(&two, "lyn_admin_session=x"), 401, "before there is a table");
    let (_, cookie) = sign_in(&one, "admin", "open sesame");
    assert_eq!((with_cookie(&one, &cookie), with_cookie(&two, &cookie)), (200, 200));
    let token = cookie.split_once('=').unwrap().1;
    let kept = db.query("SELECT id, data FROM _lyn_admin_sessions", &[]).unwrap();
    assert!(kept.len() == 1 && !format!("{:?}", kept).contains(token) && !format!("{:?}", kept).contains("sesame"), "neither the token nor the password is there");
    // Another password, or another name for it, ends what the old one opened
    for (password, name) in [("another one", None), ("open sesame", Some("root"))] {
        let other = AdminPanel::new(AdminOptions { admin_password: Some(password.into()), ..Default::default() });
        other.own.write().held().name = name.map(String::from);
        other.use_database(&db);
        assert_eq!(with_cookie(&other, &cookie), 401, "{password} {name:?}");
    }
    let (_, cookie) = sign_in(&one, "admin", "open sesame");
    // Its time is up
    db.exec("UPDATE _lyn_admin_sessions SET expires_at = 5").unwrap();
    assert_eq!((with_cookie(&two, &cookie), db.query("SELECT id FROM _lyn_admin_sessions", &[]).unwrap().len()), (401, 0));
    // What isn't a session of ours isn't one
    let (_, cookie) = sign_in(&one, "admin", "open sesame");
    db.exec(r#"UPDATE _lyn_admin_sessions SET data = '{"how":"magic"}'"#).unwrap();
    assert_eq!(with_cookie(&two, &cookie), 401);
    db.exec("UPDATE _lyn_admin_sessions SET data = 'junk'").unwrap();
    assert_eq!(with_cookie(&two, &cookie), 401);
    // Without the table it keeps them itself
    db.exec("DROP TABLE _lyn_admin_sessions; CREATE TABLE _lyn_admin_sessions (id TEXT)").unwrap();
    let (status, cookie) = sign_in(&one, "admin", "open sesame");
    assert_eq!((status, with_cookie(&one, &cookie), with_cookie(&two, &cookie)), (200, 200, 503), "the other can't tell");
}

/// A database that doesn't answer lets nobody in, says so, and signs nobody out.
#[cfg(feature = "sqlite")]
#[test]
fn accounts_that_cant_be_asked() {
    use crate::auth::AuthManager;
    use crate::db::Connection;
    let db = Connection::open_sqlite(":memory:", true).unwrap();
    let mut auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
    auth.password_rounds = 10_000;
    for (name, role) in [("ada", "admin"), ("bob", "member")] {
        auth.create_user_with_password(if name == "ada" { "1" } else { "2" }, &format!("{name}@example.com"), name, "coffee and tea", vec![role.into()]).unwrap();
    }
    let mut p = AdminPanel::new(AdminOptions::default());
    p.use_database(&db);
    p.attach_auth(auth.clone(), auth.permissions.clone());
    let (status, cookie) = sign_in(&p, "ada@example.com", "coffee and tea");
    assert_eq!((status, with_cookie(&p, &cookie)), (200, 200));
    let ada = r#"{"email":"ada@example.com","password":"coffee and tea"}"#;
    let page = |p: &AdminPanel, path: &str, cookie: &str| {
        let mut r = request("GET", path, "");
        r.set_header("Cookie", cookie);
        let r = p.handle_http(&r);
        (r.status, String::from_utf8(r.body).unwrap())
    };
    // (the table is there and can't be read: with no table at all there would be no accounts)
    db.exec("ALTER TABLE users RENAME COLUMN email TO away").unwrap();
    for production in [false, true] {
        p.opts.production = production;
        for (r, what) in [(post(&p, "login", ada), "login"), (get(&p, "schema"), "schema"), (get(&p, "rbac"), "rbac")] {
            assert_eq!((r.0, said(&r)), (503, CLOSED), "{what}, production: {production}");
        }
        assert_eq!((with_cookie(&p, &cookie), with_cookie(&p, "")), (503, 503));
        for (path, cookie) in [("", ""), ("", cookie.as_str()), ("/login", "")] {
            let (status, html) = page(&p, path, cookie);
            assert!(status == 403 && html.contains("accounts can&#039;t be read") | html.contains("accounts can&#39;t be read") | html.contains("accounts can't be read") && !html.contains("no such"), "{path}: {status} {html}");
        }
    }
    p.opts.production = false;
    let r = post(&p, "dev-login", r#"{"id":"1"}"#);
    assert_eq!((r.0, said(&r)), (503, CLOSED));
    // What needs no account goes on: a rule about the request, with an old session too, and a password
    let other = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() });
    other.use_database(&db);
    other.attach_auth(auth.clone(), auth.permissions.clone());
    other.register(AdminItem { ability: Some("teapots.fill".into()), ..AdminItem::new("fill", "action", |_, _| Ok(Json::Null)) });
    other.register(AdminItem::new("open", "action", |_, _| Ok(Json::Null)));
    other.set_guard(|r| r.header("x-boss").is_some());
    let boss = |method: &str, path: &str, body: &str| {
        let mut r = request(method, path, body);
        r.set_header("X-Boss", "1");
        r.set_header("Cookie", cookie.as_str());
        answer(&other, &r)
    };
    let (status, s) = boss("GET", "/api/schema", "");
    assert_eq!((status, s["items"].as_array().unwrap().len(), s["items"][0]["fn"].as_str()), (200, 1, Some("open")), "whoever needs a permission has none");
    assert_eq!((boss("POST", "/api/invoke", r#"{"id":"fill"}"#).0, boss("POST", "/api/invoke", r#"{"id":"open"}"#).0), (403, 200));
    let rule = AdminPanel::new(AdminOptions::default());
    rule.attach_auth(auth.clone(), auth.permissions.clone());
    rule.set_guard(|_| false);
    let (status, html) = page(&rule, "", "");
    assert!((status, get(&rule, "schema").0) == (403, 403) && html.contains("rejected by the configured admin guard"), "it is the rule that says no");
    assert_eq!((page(&other, "", "").0, page(&other, "/login", "").0, page(&other, "", &cookie).0, get(&other, "schema").0), (200, 200, 200, 401), "the sign-in page");
    let (status, with_password) = sign_in(&other, "admin", "open sesame");
    assert_eq!((status, with_cookie(&other, &with_password)), (200, 200));
    db.exec("ALTER TABLE users RENAME COLUMN away TO email").unwrap();
    assert_eq!(with_cookie(&p, &cookie), 200, "they are still signed in");
    // Without the table there are no accounts, and a session of one is nobody's
    db.exec("ALTER TABLE users RENAME TO away").unwrap();
    assert_eq!((post(&p, "login", ada).0, get(&p, "schema").0, post(&p, "dev-login", r#"{"id":"1"}"#).0), (401, 401, 403));
    assert_eq!(page(&p, "", "").0, 200);
    db.exec("ALTER TABLE away RENAME TO users").unwrap();
    let (_, cookie) = sign_in(&p, "ada@example.com", "coffee and tea");
    // An account that is gone, or no administrator's any more
    db.exec("UPDATE users SET roles = '[\"member\"]' WHERE id = 1").unwrap();
    assert_eq!(with_cookie(&p, &cookie), 401);
    db.exec("UPDATE users SET roles = '[\"admin\"]' WHERE id = 1").unwrap();
    assert_eq!(with_cookie(&p, &cookie), 401, "it has ended");
    let (_, cookie) = sign_in(&p, "ada@example.com", "coffee and tea");
    db.exec("DELETE FROM users WHERE id = 1").unwrap();
    assert_eq!(with_cookie(&p, &cookie), 401);
}

/// While the tables of roles can't be read, Access Control says so instead of showing what was so before.
#[cfg(feature = "sqlite")]
#[test]
fn roles_that_cant_be_read() {
    let db = crate::db::Connection::open_memory().unwrap();
    let perms = Permissions::new();
    perms.attach_db(db.clone()).unwrap();
    let role = perms.create_role("Buyers", "buyers", "").unwrap();
    perms.assign_role_to_user("1", role.id).unwrap();
    let p = AdminPanel::new(AdminOptions::default());
    p.attach_permissions(perms);
    let all = |p: &AdminPanel| [get(p, "rbac"), get(p, "rbac/inspect?userId=1"), post(p, "rbac/roles", r#"{"name":"Sellers"}"#)];
    assert_eq!(all(&p).map(|r| r.0), [200; 3]);
    // (a write to one of the tables, so that they are read again)
    db.exec("ALTER TABLE lyn_user_roles RENAME TO away; UPDATE lyn_roles SET name = 'Shoppers'").unwrap();
    for r in all(&p) {
        assert_eq!((r.0, said(&r)), (503, "Roles and permissions can't be read: the database can't be reached"));
    }
    db.exec("ALTER TABLE away RENAME TO lyn_user_roles").unwrap();
    let r = get(&p, "rbac");
    assert_eq!((r.0, r.1["roles"].as_array().unwrap().len()), (200, 2));
}

/// The database fails while somebody signs out, or looks at who may do what: that is said, and not that it went well.
#[cfg(feature = "sqlite")]
#[test]
fn a_database_that_fails_meanwhile() {
    use crate::db::Connection;
    let db = Connection::open_memory().unwrap();
    let auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
    let p = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() });
    p.use_database(&db);
    p.attach_auth(auth.clone(), auth.permissions.clone());
    let (_, cookie) = sign_in(&p, "admin", "open sesame");
    let ask = |method: &str, what: &str| {
        let mut r = request(method, &format!("/api/{what}"), "");
        r.set_header("Cookie", cookie.as_str());
        answer(&p, &r)
    };
    assert_eq!((ask("GET", "rbac").0, ask("GET", "rbac/inspect?userId=1").0), (200, 404));
    db.exec("CREATE TRIGGER stuck BEFORE DELETE ON _lyn_admin_sessions BEGIN SELECT RAISE(ABORT, 'the disk is full'); END").unwrap();
    let r = ask("POST", "logout");
    assert!(r.0 == 500 && said(&r).contains("the disk is full"), "{} {}", r.0, said(&r));
    assert_eq!(ask("GET", "schema").0, 200, "they are signed in, as they were told");
    db.exec("DROP TRIGGER stuck; ALTER TABLE users RENAME COLUMN email TO away").unwrap();
    for what in ["rbac", "rbac/inspect?userId=1"] {
        let r = ask("GET", what);
        assert_eq!((r.0, said(&r)), (503, CLOSED), "{what}");
    }
    db.exec("ALTER TABLE users RENAME COLUMN away TO email").unwrap();
    assert_eq!((ask("POST", "logout").0, ask("GET", "schema").0), (200, 401));
}

/// Whoever signed in from elsewhere works with the Console, and is told what is meant for them. What went wrong inside, only the
/// developer at this computer reads, without its passwords.
#[cfg(feature = "sqlite")]
#[test]
fn what_went_wrong_is_for_the_developer() {
    use crate::db::Connection;
    let db = Connection::open_memory().unwrap();
    let auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
    let p = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() });
    auth.permissions.attach_db(db.clone()).unwrap();
    p.attach_auth(auth.clone(), auth.permissions.clone());
    p.register(AdminItem::new("full", "action", |_, _| Err("It is full".into())));
    p.register_found(AdminItem::new("breaks", "action", |_, _| Ok(Json::Null)), ItemMore { found: "attribute", call: Some(Arc::new(|_, _| Err(RpcError::internal("no answer from redis://app:S3cr/et@1@cache.test")))), ..Default::default() });
    let role = auth.permissions.create_role("Clerk", "", "").unwrap();
    let (_, cookie) = sign_in(&p, "admin", "open sesame");
    db.exec("CREATE TRIGGER stuck BEFORE DELETE ON lyn_roles BEGIN SELECT RAISE(ABORT, 'the disk is full'); END").unwrap();
    for (peer, forwarded, developer) in [("127.0.0.1", "", true), ("127.0.0.1", "127.0.0.1", true), ("192.0.2.7", "", false), ("127.0.0.1", "192.0.2.7", false)] {
        let ask = |method: &str, what: &str, body: &str| {
            let mut r = request(method, &format!("/api/{what}"), body);
            r.remote_addr = peer.into();
            r.set_header("Cookie", cookie.as_str());
            if !forwarded.is_empty() {
                r.set_header("X-Forwarded-For", forwarded);
            }
            answer(&p, &r)
        };
        assert_eq!(said(&ask("POST", "invoke", r#"{"id":"full"}"#)), "It is full");
        for (method, what, body, why) in [
            ("POST", "invoke", r#"{"id":"admin_rpc:breaks"}"#.to_string(), "no answer from redis://••••••••@cache.test"),
            ("DELETE", "rbac/roles", format!(r#"{{"id":{}}}"#, role.id), "the disk is full"),
        ] {
            let r = ask(method, what, &body);
            assert_eq!((r.0, said(&r)), (500, if developer { why } else { "Internal Server Error" }), "{method} {what} from {peer} {forwarded}");
        }
    }
}

/// The sign-in page lists 50 administrators at most, and no other one can be picked.
#[test]
fn as_many_accounts_as_the_page_has() {
    use crate::auth::AuthUser;
    let mut auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
    auth.password_rounds = 1000;
    for i in 0..60 {
        auth.add_user(AuthUser { id: format!("{i:03}"), email: format!("a{i}@example.com"), name: format!("Ann {i}"), password_hash: "x".into(), roles: vec![if i % 6 == 5 { "member" } else { "admin" }.into()] });
    }
    for i in 60..70 {
        auth.add_user(AuthUser { id: format!("{i:03}"), email: format!("a{i}@example.com"), name: format!("Ann {i}"), password_hash: "x".into(), roles: vec!["admin".into()] });
    }
    let p = AdminPanel::new(AdminOptions::default());
    p.attach_auth(auth.clone(), auth.permissions.clone());
    let all = p.administrators().unwrap();
    assert_eq!(all.len(), 50);
    let pick = |id: &str| post(&p, "dev-login", &format!(r#"{{"id":"{id}"}}"#)).0;
    assert_eq!(all.iter().filter(|a| pick(&a.id) == 200).count(), 50);
    let others: Vec<String> = (0..70).map(|i| format!("{i:03}")).filter(|id| all.iter().all(|a| a.id != *id)).collect();
    assert!(others.len() == 20 && others.iter().all(|id| pick(id) == 403));
}

/// An administrator is found behind more than a thousand customers too, wherever the app has its accounts and their roles.
#[test]
fn administrators_behind_a_thousand_customers() {
    use crate::auth::AuthUser;
    let ids = |p: &AdminPanel| p.administrators().unwrap().into_iter().map(|a| a.id).collect::<Vec<_>>();
    let user = |n: usize, role: &str| AuthUser { id: n.to_string(), email: format!("a{n}@example.com"), name: format!("Ann {n}"), password_hash: "x".into(), roles: if role.is_empty() { vec![] } else { vec![role.into()] } };
    let customers = 10_000..11_050;
    let with_roles = |auth: &AuthManager| {
        let p = AdminPanel::new(AdminOptions::default());
        p.attach_auth(auth.clone(), auth.permissions.clone());
        assert!(ids(&p).is_empty());
        auth.add_user(user(20_001, "Owner"));
        auth.add_user(user(20_002, "shop_owner"));
        auth.add_user(user(20_003, ""));
        auth.add_user(user(20_004, ""));
        let role = auth.permissions.create_role("Everything", "", "").unwrap();
        auth.permissions.set_role_permissions(role.id, vec!["*".into()]).unwrap();
        for id in ["20003", "20001", "gone"] {
            auth.permissions.assign_role_to_user(id, role.id).unwrap();
        }
        assert_eq!(ids(&p), ["20001", "20003"]);
        assert_eq!((post(&p, "dev-login", r#"{"id":"20003"}"#).0, post(&p, "dev-login", r#"{"id":"20002"}"#).0), (200, 403));
        // One of the first thousand comes first, and nobody twice
        auth.add_user(user(10_005, "admin"));
        assert_eq!(ids(&p), ["10005", "20001", "20003"]);
    };
    let auth = AuthManager::new("0123456789abcdef0123456789abcdef", false).unwrap();
    customers.clone().for_each(|n| auth.add_user(user(n, "")));
    with_roles(&auth);
    #[cfg(feature = "sqlite")]
    {
        use crate::db::Connection;
        let db = Connection::open_memory().unwrap();
        let auth = AuthManager::with_database("0123456789abcdef0123456789abcdef", false, &db).unwrap();
        db.exec("WITH RECURSIVE n(i) AS (SELECT 10000 UNION ALL SELECT i + 1 FROM n WHERE i < 11049) INSERT INTO users (id, email, name, password_hash) SELECT i, 'a' || i || '@example.com', 'Ann', 'x' FROM n").unwrap();
        with_roles(&auth);
        // A table of the app's own, without its sign-in
        let db = Connection::open_memory().unwrap();
        db.exec("CREATE TABLE users (id INTEGER, email TEXT); WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 1100) INSERT INTO users SELECT i, 'a' || i || '@example.com' FROM n").unwrap();
        let p = AdminPanel::new(AdminOptions::default());
        p.set_people(People { db: Some(db.clone()), ..Default::default() });
        assert!(ids(&p).is_empty(), "no column for roles");
        db.exec("ALTER TABLE users ADD COLUMN role TEXT; UPDATE users SET role = 'Super_Admin' WHERE id = 1090; UPDATE users SET role = 'superXadmin' WHERE id = 1091").unwrap();
        assert_eq!(ids(&p), ["1090"]);
        let people = p.people.read().held().clone();
        assert_eq!((people.by_email("A1095@Example.com").unwrap().map(|u| u.id), people.by_email("a%@example.com").unwrap()), (Some("1095".into()), None));
    }
    let p = AdminPanel::new(AdminOptions::default());
    p.set_users(|| (0..1100).map(|n| ConsoleUser { id: n.to_string(), name: String::new(), email: String::new() }).collect());
    let permissions = p.permissions.read().held().clone();
    p.attach_permissions(permissions.clone());
    permissions.assign_role_to_user("1099", permissions.create_role("Admin", "", "").unwrap().id).unwrap();
    assert_eq!(ids(&p), ["1099"]);
}

/// A rule of the app that panics lets nobody in, and is no error of the whole Console.
#[test]
fn a_rule_that_panics() {
    let p = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ..Default::default() });
    p.set_guard(|r| r.header("x-boss").map(|b| b.parse::<u32>().unwrap() == 1).unwrap_or(false));
    let ask = |boss: &str, path: &str| {
        let mut r = request("GET", path, "");
        r.set_header("X-Boss", boss);
        p.handle_http(&r).status
    };
    assert_eq!((ask("1", "/api/schema"), ask("many", "/api/schema"), ask("many", "")), (200, 401, 200), "they may still sign in");
    let mut p = AdminPanel::new(AdminOptions::default());
    p.set_guard(|_| panic!("the rule"));
    let r = p.handle_http(&request("GET", "", ""));
    assert!(r.status == 403 && String::from_utf8_lossy(&r.body).contains("rejected by the configured admin guard"));
    assert_eq!(get(&p, "schema").0, 403);
    // The other questions that the app answers
    p = AdminPanel::new(AdminOptions::default());
    p.set_ability("console.open");
    p.set_asks(|_, _| panic!("who may"));
    p.set_who(|_| panic!("who asks"));
    assert_eq!(get(&p, "schema").0, 401);
    p.set_login(|_, _| panic!("the sign-in"));
    let r = post(&p, "login", r#"{"email":"ann","password":"x"}"#);
    assert_eq!((r.0, said(&r)), (500, "The app's own sign-in failed. The app's terminal or log has the details."));
}

// --- What it shows and runs --------------------------------------------------------------------------------------------

#[test]
fn an_item_of_every_kind() {
    let p = console();
    let (_, empty) = get(&p, "schema");
    assert_eq!((empty["items"].to_json_string(), empty["groups"].to_json_string(), empty["counts"]["total"].as_i64()), ("[]".into(), "[]".into(), Some(0)));
    for kind in ["table", "stats", "chart", "detail", "log", "form", "action", "import", "card"] {
        p.register(AdminItem { group: "Big </script> 🫖".into(), ..AdminItem::new(format!("the_{kind}"), kind, |_, _| Ok(Json::Null)) });
    }
    p.register(AdminItem { group: "big </SCRIPT> 🫖".into(), title: "  ".into(), submit_label: "Go".into(), order: 1, ..AdminItem::new("first-one", "action", |_, _| Ok(Json::Null)) });
    let (_, s) = get(&p, "schema");
    assert_eq!((s["groups"].as_array().unwrap().len(), s["groups"][0]["slug"].as_str(), s["items"][0]["title"].as_str()), (1, Some("big-script"), Some("First One")));
    let label = |kind: &str| s["items"].as_array().unwrap().iter().find(|i| i["id"].as_str() == Some(&format!("registered:the_{kind}"))).unwrap()["submitLabel"].as_str().unwrap().to_string();
    let labels: Vec<String> = ["table", "log", "stats", "chart", "detail", "form", "action", "import"].map(label).into();
    assert_eq!(labels, ["Load", "Load", "Fetch", "Fetch", "Fetch", "Submit", "Run Action", "Import CSV"]);
    p.register(AdminItem { panel_type: AdminPanelType::Custom, ..AdminItem::new("own_kind", "action", |_, _| Ok(Json::Null)) });
    let (_, all) = get(&p, "schema");
    let own = all["items"].as_array().unwrap().iter().find(|i| i["fn"].as_str() == Some("own_kind")).unwrap();
    assert_eq!((own["type"].as_str(), own["submitLabel"].as_str(), own["groupSlug"].as_str()), (Some("custom"), Some("Execute"), Some("general")));
    p.register_group(AdminGroupMeta { name: "Elsewhere".into(), icon: "x".into(), order: 1, description: String::new() });
    assert_eq!((p.groups().into_iter().collect::<Vec<_>>(), get(&p, "schema").1["groups"].as_array().unwrap().len()), (vec!["Elsewhere".to_string()], 2), "a group with nothing in it isn't shown");
}

/// Every tab has an address of its own, also when two names give the same one, or that of a tab that the page has itself.
#[test]
fn tabs_have_their_own_address() {
    let p = console();
    for (n, group) in ["R&D", "R D", "r-d", "R&d", "Docs", "RBAC", "Overview", "茶", "🫖", ""].iter().enumerate() {
        p.register(AdminItem { group: group.to_string(), order: n as i32, ..AdminItem::new(format!("of_{n}"), "action", |_, _| Ok(Json::Null)) });
    }
    let (_, s) = get(&p, "schema");
    let slugs: Vec<&str> = s["groups"].as_array().unwrap().iter().map(|g| g["slug"].as_str().unwrap()).collect();
    assert_eq!(slugs, ["r-d", "r-d-2", "r-d-3", "docs-2", "rbac-2", "overview-2", "general", "general-2", "general-3"]);
    let of = |n: usize| s["items"].as_array().unwrap().iter().find(|i| i["fn"].as_str() == Some(&format!("of_{n}"))).unwrap()["groupSlug"].as_str().unwrap();
    assert_eq!((0..10).map(of).collect::<Vec<_>>(), ["r-d", "r-d-2", "r-d-3", "r-d", "docs-2", "rbac-2", "overview-2", "general", "general-2", "general-3"]);
}

#[test]
fn fields_of_every_kind() {
    let p = console();
    p.register(AdminItem::new("add", "table", |_, args| Ok(args.clone())));
    p.set_params("add", vec![
        AdminParam { name: "ids", value: "array", input: "json", default: Some("[1,2]"), ..AdminParam::NEW },
        AdminParam { name: "n", value: "int", input: "number", default: Some("9007199254740993"), min: Some("-1.5"), max: Some("many"), ..AdminParam::NEW },
        AdminParam { name: "rate", value: "float", input: "number", default: Some("half"), required: false, ..AdminParam::NEW },
        AdminParam { name: "note", default: Some("7"), step: Some("2"), ..AdminParam::NEW },
        AdminParam { name: "size", input: "select", options: &["small", "very_big"], labels: &["", "Huge"], ..AdminParam::NEW },
        AdminParam { name: "sheet", input: "file", source: "file", csv: true, ..AdminParam::NEW },
        AdminParam { name: "rows", value: "array", input: "file", source: "file", csv: true, ..AdminParam::NEW },
    ]);
    let (_, s) = get(&p, "schema");
    let f = |i: usize, k: &str| s["items"][0]["params"][i][k].to_json_string();
    assert_eq!((f(0, "default"), f(1, "default"), f(2, "default"), f(3, "default"), f(4, "default")), ("[1,2]".into(), "\"9007199254740993\"".into(), "\"half\"".into(), "\"7\"".into(), "null".into()));
    assert_eq!((f(1, "min"), f(1, "max"), f(1, "step"), f(2, "step"), f(3, "step"), f(0, "step")), ("-1.5".into(), "\"many\"".into(), "\"1\"".into(), "\"any\"".into(), "\"2\"".into(), "null".into()));
    assert_eq!(f(4, "options"), r#"[{"value":"small","label":"Small"},{"value":"very_big","label":"Huge"}]"#);
    assert_eq!((f(5, "name"), f(6, "name")), ("\"csv\"".into(), "\"rows\"".into()));
    assert_eq!(s["items"][0]["autoLoad"].as_bool(), Some(false), "it can't be asked before its form is filled");
    // The function gets the file by the name it knows it by
    let (_, a) = post(&p, "invoke", r#"{"id":"add","args":{"csv":"a,b"}}"#);
    assert_eq!(a["result"].to_json_string(), r#"{"csv":"a,b","sheet":"a,b"}"#);
    let (_, a) = post(&p, "invoke", r#"{"id":"add","args":{"csv":"a,b","sheet":"mine"}}"#);
    assert_eq!(a["result"]["sheet"].as_str(), Some("mine"));
}

#[test]
fn invoke_with_a_body_of_any_kind() {
    let p = console();
    p.register(AdminItem::new("echo", "action", |_, args| Ok(args.clone())));
    for (body, status) in [("", 400), ("{", 400), ("null", 400), ("[]", 400), ("\"echo\"", 400), ("{}", 400), (r#"{"id":7}"#, 404), (r#"{"id":["echo"]}"#, 422), (r#"{"id":"  "}"#, 400), (r#"{"id":"echo\u0000"}"#, 404), (r#"{"id":"</script>🫖"}"#, 404)] {
        let a = post(&p, "invoke", body);
        assert_eq!(a.0, status, "{body}: {}", a.1.to_json_string());
        assert!(!said(&a).is_empty());
    }
    // Arguments are an object; NUL and every letter come back as they were, and a number that JavaScript would round as text
    for args in ["null", "[]", "{}"] {
        assert_eq!(post(&p, "invoke", &format!(r#"{{"id":"echo","args":{args}}}"#)).1["result"].to_json_string(), "{}", "{args}");
    }
    for args in ["[1]", "7", "\"x\"", "true"] {
        let a = post(&p, "invoke", &format!(r#"{{"id":"echo","args":{args}}}"#));
        assert_eq!((a.0, said(&a)), (422, "\"args\" must be an object"), "{args}");
    }
    assert_eq!(post(&p, "invoke", r#"{"id":"echo","args":{"big":9007199254740993,"most":9007199254740992}}"#).1["result"].to_json_string(), r#"{"big":"9007199254740993","most":9007199254740992}"#);
    let odd = r#"{"id":"9007199254740993","text":"é🫖\"'\n\u0000","tag":"</script>"}"#;
    let (status, a) = post(&p, "invoke", &format!(r#"{{"id":"registered:echo","args":{odd}}}"#));
    assert_eq!((status, &a["result"]), (200, &Json::parse(odd).unwrap()));
}

#[test]
fn answers_and_errors_of_a_function() {
    let mut p = console();
    let found = |name: &str, run: fn() -> Result<AdminAnswer, RpcError>| (AdminItem::new(name, "action", |_, _| Ok(Json::Null)), ItemMore { found: "attribute", call: Some(Arc::new(move |_: &Request, _: &Json| run())), ..Default::default() });
    let runs: [(&str, fn() -> Result<AdminAnswer, RpcError>); 6] = [
        ("page", || Ok(AdminAnswer::Response(Response::text(200, "plain words")))),
        ("refuses", || Ok(AdminAnswer::Response(Response::json_raw(409, r#"{"error":"Taken","left":2}"#)))),
        ("words", || Ok(AdminAnswer::Response(Response::text(503, "closed")))),
        ("fields", || Err(RpcError { data: Some(Json::from_pairs([("title", Json::from("Too long"))])), ..RpcError::new(422, "Look again") })),
        ("data", || Err(RpcError { data: Some(Json::from(vec!["a".to_string()])), ..RpcError::new(409, "No") })),
        ("breaks", || Err(RpcError { user_facing: false, ..RpcError::new(500, "the secret of the server") })),
    ];
    for (name, run) in runs {
        let (item, more) = found(name, run);
        p.register_found(item, more);
    }
    p.register(AdminItem::new("own", "action", |_, _| Err("It is full".into())));
    let said_by = |p: &AdminPanel, id: &str| {
        let (status, j) = post(p, "invoke", &format!(r#"{{"id":"{id}"}}"#));
        assert!(j["durationMs"].as_f64().is_some() && j["status"].as_i64() == Some(status as i64), "{}", j.to_json_string());
        let rest: Vec<(String, Json)> = j.as_object().unwrap().iter().filter(|(k, _)| k != "durationMs" && k != "status").cloned().collect();
        (status, Json::Object(rest).to_json_string())
    };
    assert_eq!(said_by(&p, "admin_rpc:page"), (200, r#"{"ok":true,"result":"plain words"}"#.into()));
    assert_eq!(said_by(&p, "admin_rpc:refuses"), (409, r#"{"ok":false,"result":{"error":"Taken","left":2},"error":"Taken"}"#.into()));
    assert_eq!(said_by(&p, "words"), (503, r#"{"ok":false,"result":"closed"}"#.into()));
    assert_eq!(said_by(&p, "fields"), (422, r#"{"ok":false,"error":"Look again","errors":{"title":["Too long"]}}"#.into()));
    assert_eq!(said_by(&p, "data"), (409, r#"{"ok":false,"error":"No","data":["a"]}"#.into()));
    assert_eq!(said_by(&p, "own"), (422, r#"{"ok":false,"error":"It is full"}"#.into()));
    assert!(said_by(&p, "breaks").1.contains("the secret of the server"), "a developer sees it");
    p.opts.production = true;
    p.set_guard(|_| true);
    assert_eq!(said_by(&p, "breaks"), (500, r#"{"ok":false,"error":"Internal Server Error"}"#.into()));
}

#[test]
fn an_item_with_an_ability() {
    let p = console();
    p.register(AdminItem { ability: Some("orders.edit".into()), ..AdminItem::new("edit", "action", |_, _| Ok(Json::Null)) });
    // Shown to a developer, but nobody has an ability that nothing knows of
    assert_eq!(get(&p, "schema").1["items"][0]["ability"].as_str(), Some("orders.edit"));
    assert_eq!(post(&p, "invoke", r#"{"id":"edit"}"#).0, 403);
    // The app's accounts have it by a role, whoever asks
    let auth = accounts();
    let role = auth.permissions.create_role("Clerk", "", "").unwrap();
    auth.permissions.set_role_permissions(role.id, vec!["orders.*".into(), "console".into()]).unwrap();
    auth.permissions.assign_role_to_user("bob", role.id).unwrap();
    p.attach_auth(auth.clone(), auth.permissions.clone());
    p.set_ability("console");
    let run = |user: &str| answer(&p, &as_user("POST", "invoke", r#"{"id":"edit"}"#, user)).0;
    assert_eq!((run("bob"), run("cleo"), run("nobody")), (200, 403, 403));
}

// --- Access Control ----------------------------------------------------------------------------------------------------

#[test]
fn access_control_with_a_body_of_any_kind() {
    let p = console();
    for what in ["rbac/roles", "rbac/groups", "rbac/permissions"] {
        for body in ["{", "null", "[]", "7", "\"x\""] {
            let a = post(&p, what, body);
            assert_eq!((a.0, said(&a)), (400, "Send a JSON object"), "{what} {body}");
        }
    }
    for (what, body, error) in [
        ("rbac/roles", "", "A role needs a name"),
        ("rbac/roles", r#"{"name":"  "}"#, "A role needs a name"),
        ("rbac/roles", r#"{"name":null}"#, "A role needs a name"),
        ("rbac/roles", r#"{"name":["a"]}"#, "\"name\" must be text"),
        ("rbac/roles", r#"{"name":"a","permissions":"all"}"#, "\"permissions\" must be a list"),
        ("rbac/roles", r#"{"name":"a","permissions":[["x"]]}"#, "\"permissions\" must hold only texts"),
        ("rbac/roles", r#"{"name":"a","id":"7x"}"#, "\"id\" must be a whole number"),
        ("rbac/groups", r#"{"name":"a","roleIds":["x"]}"#, "\"roleIds\" must be a whole number"),
        ("rbac/groups", r#"{"name":"a","roleIds":[0]}"#, "\"roleIds\" must hold ids"),
        ("rbac/groups", r#"{"name":"a","memberIds":{"a":1}}"#, "\"memberIds\" must be a list"),
        ("rbac/groups", "{}", "A group needs a name"),
        ("rbac/permissions", "{}", "Invalid permission key ''"),
        ("rbac/permissions", r#"{"key":"tea break"}"#, "Invalid permission key 'tea break'"),
        ("rbac/permissions", r#"{"key":".tea"}"#, "Invalid permission key"),
        ("rbac/permissions", r#"{"key":"té"}"#, "Invalid permission key"),
        ("rbac/permissions", r#"{"key":"tea\u0000"}"#, "Invalid permission key"),
        ("rbac/permissions", r#"{"key":["a"]}"#, "\"key\" must be text"),
    ] {
        let a = post(&p, what, body);
        assert!(a.0 == 422 && said(&a).starts_with(error), "{what} {body}: {} {}", a.0, said(&a));
    }
    let long = "k".repeat(190);
    assert_eq!((post(&p, "rbac/permissions", &format!(r#"{{"key":"{long}"}}"#)).0, post(&p, "rbac/permissions", &format!(r#"{{"key":"{}"}}"#, &long[1..])).0), (422, 200));
    // Which one to change
    let delete = |path: &str, body: &str| answer(&p, &request("DELETE", &format!("/api/{path}"), body));
    for (path, body, status) in [
        ("rbac/roles", "", 400), ("rbac/groups", "", 400), ("rbac/permissions", "", 400), ("rbac/roles?id=", "", 400), ("rbac/permissions?key=%20", "", 400), ("rbac/roles", r#"{"id":null}"#, 400), ("rbac/roles", r#"{"id":0}"#, 400),
        ("rbac/roles?id=x", "", 422), ("rbac/groups?id=-1", "", 422), ("rbac/roles", r#"{"id":"x"}"#, 422), ("rbac/roles", r#"{"id":1.5}"#, 422),
    ] {
        assert_eq!(delete(path, body).0, status, "{path} {body}");
    }
    for path in ["rbac/roles?id=99", "rbac/groups?id=99", "rbac/permissions?key=nothing.there"] {
        let a = delete(path, "");
        assert_eq!((a.0, a.1["deleted"].as_bool()), (200, Some(false)), "{path}");
    }
    assert_eq!((post(&p, "rbac/roles", r#"{"id":99,"name":"Nobody"}"#).0, post(&p, "rbac/groups", r#"{"id":99,"name":"Nobody"}"#).0), (422, 422), "one that isn't there can't be changed");
}

#[test]
fn roles_and_groups_of_any_name() {
    let p = console();
    let name = r#"\"É🫖</script>\n'; DROP TABLE lyn_roles; --"#;
    let (status, a) = post(&p, "rbac/roles", &format!(r#"{{"name":"{name}","description":"\u0000","permissions":[" tea.pour ","",7]}}"#));
    assert_eq!(status, 200, "{}", a.to_json_string());
    let id = a["role"]["id"].as_i64().unwrap();
    assert!(a["role"]["name"].as_str().unwrap().contains("É🫖</script>") && !a["role"]["slug"].as_str().unwrap().is_empty(), "{}", a.to_json_string());
    // Twice the same name: two roles, or the reason why not, and never half of one
    let twice = post(&p, "rbac/roles", &format!(r#"{{"name":"{name}"}}"#));
    let roles = get(&p, "rbac").1["roles"].as_array().unwrap().len();
    assert_eq!(roles, if twice.0 == 200 { 2 } else { 1 }, "{} {}", twice.0, twice.1.to_json_string());
    // Ids as text, roles that aren't there, members that nobody knows
    let (status, g) = post(&p, "rbac/groups", &format!(r#"{{"name":"Tea","roleIds":["{id}"],"memberIds":["9007199254740993","🫖",""]}}"#));
    assert_eq!((status, g["group"]["roleIds"].to_json_string(), g["group"]["memberIds"].to_json_string()), (200, format!("[{id}]"), r#"["9007199254740993","🫖"]"#.into()));
    let (_, all) = get(&p, "rbac");
    assert_eq!((all["users"].as_array().unwrap().len(), all["dbAvailable"].as_bool()), (2, Some(false)));
    let (_, who) = get(&p, "rbac/inspect?userId=9007199254740993&check=tea.pour");
    assert_eq!((who["check"].to_json_string().as_str(), who["roles"][0]["sources"].to_json_string().as_str()), (r#"{"key":"tea.pour","allowed":true}"#, r#"["group: Tea"]"#), "{}", who.to_json_string());
    assert_eq!((get(&p, "rbac/inspect").0, get(&p, "rbac/inspect?userId=%20").0), (400, 400));
    // Somebody the app doesn't know, and who was given nothing
    let nobody = get(&p, "rbac/inspect?userId=nobody&check=tea.pour");
    assert_eq!((nobody.0, said(&nobody), nobody.1["ok"].as_bool()), (404, "No user has the id nobody", Some(false)));
    assert_eq!((get(&p, "rbac/inspect?userId=007").0, get(&p, "rbac/inspect?userId=99999999999999999999").0, get(&p, "rbac/inspect?userId=9007199254740992").0), (404, 404, 404), "an id is text: none of these is another one");
}

#[test]
fn where_a_permission_comes_from() {
    let p = console();
    let perms = Permissions::new();
    perms.define("orders.refund", "Refund", "Orders", "", "app/boot.rs");
    perms.define("orders.see", "", "", "", "app/boot.rs");
    p.attach_permissions(perms.clone());
    p.set_permission_sources(vec![PermissionSource { key: "orders.see", kind: "function_attr", tag: "#[can]", component: "list", file: "ui/a.lynrs", line: 3 }, PermissionSource { key: "tea:pour", kind: "jsx_tag", tag: "Can", component: "Tea", file: "ui/b.lynrs", line: 9 }, PermissionSource { key: "*", kind: "jsx_flow", tag: "is_allowed()", component: "Tea", file: "ui/b.lynrs", line: 11 }, PermissionSource { key: "solo", kind: "jsx_flow", tag: "is_allowed()", component: "Tea", file: "ui/b.lynrs", line: 12 }]);
    post(&p, "rbac/permissions", r#"{"key":"Mine.Own"}"#);
    let (_, all) = get(&p, "rbac");
    let of = |key: &str| all["permissions"].as_array().unwrap().iter().find(|o| o["key"].as_str() == Some(key)).unwrap_or_else(|| panic!("no {key}")).clone();
    let summary = |key: &str| { let o = of(key); (o["label"].as_str().unwrap().to_string(), o["category"].as_str().unwrap().to_string(), o["isCustom"].as_bool().unwrap(), o["sources"][0]["kind"].as_str().unwrap().to_string()) };
    assert_eq!(summary("orders.refund"), ("Refund".into(), "Orders".into(), false, "defined".into()));
    assert_eq!(summary("orders.see"), ("Orders — See".into(), "Orders".into(), false, "function_attr".into()));
    assert_eq!(summary("tea:pour"), ("Tea — Pour".into(), "Tea".into(), false, "jsx_tag".into()));
    assert_eq!(summary("*"), ("Full Access (All Permissions)".into(), "System".into(), false, "jsx_flow".into()));
    assert_eq!(summary("solo"), ("Solo".into(), "General".into(), false, "jsx_flow".into()));
    assert_eq!(summary("mine.own"), ("Mine — Own".into(), "Mine".into(), true, "custom".into()));
    // The code's can't be made or taken away here
    let a = post(&p, "rbac/permissions", r#"{"key":"orders.refund","label":"Mine"}"#);
    assert_eq!((a.0, said(&a)), (422, "'orders.refund' is a permission of the app's code already"));
    let gone = |key: &str| answer(&p, &request("DELETE", &format!("/api/rbac/permissions?key={key}"), "")).1["deleted"].as_bool();
    assert_eq!((gone("orders.refund"), gone("mine.own"), gone("mine.own")), (Some(false), Some(true), Some(false)));
    // A role that somebody has without a group
    let role = perms.create_role("Clerk", "", "").unwrap();
    perms.assign_role_to_user("bob", role.id).unwrap();
    assert_eq!(get(&p, "rbac/inspect?userId=bob").1["roles"][0]["sources"].to_json_string(), r#"["direct assignment"]"#);
}

/// Whoever isn't an administrator hands out only what they hold themselves.
#[test]
fn who_may_hand_out_what() {
    let auth = accounts();
    let perms = auth.permissions.clone();
    let p = console();
    p.attach_auth(auth.clone(), perms.clone());
    p.set_ability("console");
    let office = perms.create_role("Office", "", "").unwrap();
    perms.set_role_permissions(office.id, vec!["console".into(), "orders.*".into()]).unwrap();
    perms.assign_role_to_user("bob", office.id).unwrap();
    perms.assign_role_to_user("ada", office.id).unwrap();
    let ask = |method: &str, what: &str, body: &str, user: &str| answer(&p, &as_user(method, what, body, user));
    let a = ask("GET", "rbac", "", "bob");
    assert!(a.0 == 403 && said(&a).contains("'admin.rbac'"), "let in, and not to this");
    assert_eq!(ask("GET", "rbac", "", "ada").0, 200, "an administrator");
    perms.set_role_permissions(office.id, vec!["console".into(), "orders.*".into(), "admin.rbac".into()]).unwrap();
    let role = |permissions: &str| ask("POST", "rbac/roles", &format!(r#"{{"name":"New","permissions":{permissions}}}"#), "bob");
    assert_eq!((role(r#"["orders.see"]"#).0, role(r#"["*"]"#).0, role(r#"["orders.see","tea.pour"]"#).0), (200, 403, 403));
    let all = perms.create_role("All", "", "").unwrap();
    perms.set_role_permissions(all.id, vec!["*".into()]).unwrap();
    let group = perms.create_user_group("Bosses", "", "").unwrap();
    perms.set_group_roles(group.id, &[all.id]).unwrap();
    for (method, what, body) in [
        ("POST", "rbac/groups", format!(r#"{{"name":"Mine","roleIds":[{}],"memberIds":["bob"]}}"#, all.id)),
        ("POST", "rbac/groups", format!(r#"{{"id":{},"name":"Bosses","roleIds":[],"memberIds":["bob"]}}"#, group.id)),
        ("DELETE", "rbac/groups", format!(r#"{{"id":{}}}"#, group.id)),
        ("DELETE", "rbac/roles", format!(r#"{{"id":{}}}"#, all.id)),
        ("POST", "rbac/roles", format!(r#"{{"id":{},"name":"All","permissions":[]}}"#, all.id)),
        ("POST", "rbac/permissions", r#"{"key":"tea.pour"}"#.into()),
        ("DELETE", "rbac/permissions", r#"{"key":"tea.pour"}"#.into()),
    ] {
        let a = ask(method, what, &body, "bob");
        assert!(a.0 == 403 && said(&a).starts_with("This needs the"), "{method} {what} {body}: {}", a.1.to_json_string());
    }
    assert_eq!((perms.user_groups().len(), perms.roles().iter().any(|r| r.id == all.id)), (1, true));
    // A person that the app's own rule calls `admin`, whatever its accounts say
    p.set_asks(|r, a| r.user_id.as_deref() == Some("cleo") && matches!(a, "console" | "admin"));
    assert_eq!(ask("POST", "rbac/permissions", r#"{"key":"tea.pour"}"#, "cleo").0, 200);
}

#[test]
fn access_control_of_a_password_and_of_a_guard() {
    // LYN_ADMIN_PASSWORD beside an ability: whoever has it may do everything
    let p = AdminPanel::new(AdminOptions { admin_password: Some("open sesame".into()), ability: Some("console".into()), ..Default::default() });
    let (_, cookie) = sign_in(&p, "admin", "open sesame");
    let mut r = request("GET", "/api/rbac", "");
    r.set_header("Cookie", cookie);
    assert_eq!(p.handle_http(&r).status, 200);
    // Nobody the Console can name, let in by an ability alone, may not
    let p = AdminPanel::new(AdminOptions { ability: Some("console".into()), ..Default::default() });
    p.set_asks(|_, a| a == "console");
    assert_eq!((get(&p, "schema").0, get(&p, "rbac").0), (200, 403));
    // A guard that doesn't say who it is decides itself; when it does, that user needs the permission
    let p = console();
    p.set_guard(|_| true);
    assert_eq!(get(&p, "rbac").0, 200);
    p.set_who(|r| r.header("x-user").map(str::to_string));
    let mut r = request("GET", "/api/rbac", "");
    r.set_header("X-User", "eve");
    assert_eq!((p.handle_http(&r).status, get(&p, "rbac").0), (403, 200));
}

/// A user of the app without a password can't be signed in as.
#[test]
fn an_account_without_a_password() {
    let auth = accounts();
    auth.add_user(AuthUser { password_hash: String::new(), ..auth.find_user("ada").unwrap() });
    let p = console();
    p.attach_auth(auth.clone(), auth.permissions.clone());
    assert_eq!((sign_in(&p, "ada@example.com", "").0, sign_in(&p, "ada@example.com", "anything").0), (422, 401));
}

// --- CSV ---------------------------------------------------------------------------------------------------------------

#[test]
fn csv_of_any_program() {
    let rows = |t: &str| parse_csv_rfc4180(t);
    let row = |cells: &[&str]| cells.iter().map(|c| c.to_string()).collect::<Vec<_>>();
    assert_eq!(rows(""), Vec::<Vec<String>>::new());
    for end in ["\n", "\r\n", "\r"] {
        assert_eq!(rows(&["a,b", "", "1,", "\"x\"\"y\",\"two\nlines\"", ""].join(end)), vec![row(&["a", "b"]), row(&["1", ""]), row(&["x\"y", "two\nlines"])], "{end:?}");
    }
    assert_eq!(rows("é,🫖,</script>\n5\" nail,\"open"), vec![row(&["é", "🫖", "</script>"]), row(&["5\" nail", "open"])]);
}
