//! TLS against servers with certificates that are made here and thrown away: which are accepted, and that nothing is sent to
//! the others. On macOS all of it runs twice, with the system's TLS and with OpenSSL, if Homebrew has it.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lyn::auth::{OAuthClient, OAuthProviderConfig};
use lyn::cache::{Cache, RedisClient, RedisReply};
use lyn::http::outbound::{never_arrived, OutboundClient, OutboundRequest, OutboundResponse};
use lyn::http::Request;
use lyn::mail::{Mailer, Message};
use lyn::storage::{Disk, S3Disk};
use lyn::Json;

fn openssl(dir: &Path, args: &str) {
    let out = Command::new("openssl").current_dir(dir).args(args.split_whitespace()).stdin(Stdio::null()).output().expect("the tests need the openssl command");
    assert!(out.status.success(), "openssl {args}\n{}", String::from_utf8_lossy(&out.stderr));
}

/// Two authorities, of which the app trusts one, and what they have signed.
fn certificates(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir.join("new")).unwrap();
    let put = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
    put("index.txt", "");
    put("index.txt.attr", "unique_subject = no\n");
    put("ca.cnf", "[req]\ndistinguished_name=dn\nprompt=no\n[dn]\nCN=throwaway\n[v3_ca]\nbasicConstraints=critical,CA:true\nkeyUsage=critical,keyCertSign,cRLSign\nsubjectKeyIdentifier=hash\n\
        [ca]\ndefault_ca=c\n[c]\ndatabase=index.txt\nnew_certs_dir=new\nserial=serial\ndefault_md=sha256\npolicy=any\nunique_subject=no\n[any]\ncommonName=supplied\n");
    put("serial", "1000\n");
    let key = "-newkey rsa:2048 -nodes";
    for ca in ["ca", "stranger"] {
        openssl(dir, &format!("req -x509 {key} -keyout {ca}.key -out {ca}.pem -days 30 -subj /CN=lyn-test-{ca} -config ca.cnf -extensions v3_ca"));
    }
    let leaf = |name: &str, cn: &str, san: &str, usage: &str, ca: &str, from: &str, to: &str| {
        put(&format!("{name}.ext"), &format!("basicConstraints=critical,CA:false\nextendedKeyUsage={usage}\nsubjectAltName={san}\nauthorityKeyIdentifier=keyid\nsubjectKeyIdentifier=hash\n"));
        openssl(dir, &format!("req {key} -keyout {name}.key -out {name}.csr -subj /CN={cn} -config ca.cnf"));
        openssl(dir, &format!("ca -batch -notext -config ca.cnf -cert {ca}.pem -keyfile {ca}.key -in {name}.csr -out {name}.pem -extfile {name}.ext -startdate {from} -enddate {to}"));
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let day = |n: i64| {
        let (y, m, d) = lyn::dates::civil_from_days(now as i64 / 86400 + n);
        format!("{y}{m:02}{d:02}000000Z")
    };
    let (from, to) = (day(-1), day(20));
    leaf("good", "lyn-good", "DNS:localhost,IP:127.0.0.1", "serverAuth", "ca", &from, &to);
    // (its subject says localhost, which mustn't count)
    leaf("other", "localhost", "DNS:other.test,IP:127.0.0.9", "serverAuth", "ca", &from, &to);
    leaf("expired", "lyn-expired", "DNS:localhost", "serverAuth", "ca", &day(-40), &day(-10));
    leaf("unknown", "lyn-unknown", "DNS:localhost", "serverAuth", "stranger", &from, &to);
    leaf("client", "lyn-client", "DNS:localhost", "clientAuth", "ca", &from, &to);
    put("self.cnf", "[req]\ndistinguished_name=dn\nprompt=no\nx509_extensions=e\n[dn]\nCN=localhost\n[e]\nsubjectAltName=DNS:localhost\nextendedKeyUsage=serverAuth\n");
    openssl(dir, &format!("req -x509 {key} -keyout selfsigned.key -out selfsigned.pem -days 20 -config self.cnf"));
}

struct Servers {
    ports: Json,
    _child: Child,
}

fn servers() -> &'static Servers {
    static ALL: OnceLock<Servers> = OnceLock::new();
    ALL.get_or_init(|| {
        let system = std::env::var("SSL_CERT_FILE").ok().filter(|_| std::env::var("LYN_TLS_TEST").is_ok());
        let dir = match &system {
            Some(f) => Path::new(f).parent().unwrap().to_path_buf(),
            None => PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tls{}", std::env::var("LYN_TLS").unwrap_or_default())),
        };
        certificates(&dir);
        if system.is_none() {
            lyn::net::tls::trust(&std::fs::read_to_string(dir.join("ca.pem")).unwrap()).unwrap();
        }
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tls_server.mjs");
        let mut child = Command::new("node").arg(script).arg(&dir).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("the tests need node");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        Servers { ports: Json::parse(&line).expect("the servers' ports"), _child: child }
    })
}

fn port(name: &str) -> u16 {
    servers().ports.get(name).and_then(Json::as_i64).unwrap_or_else(|| panic!("no server {name}")) as u16
}

fn get(host: &str, name: &str, path: &str) -> Result<OutboundResponse, String> {
    OutboundClient::new().send(&OutboundRequest::new("GET", format!("https://{host}:{}{path}", port(name))).timeout_ms(3000))
}

#[test]
fn a_trusted_server_gets_the_request() {
    let r = get("localhost", "good", "/a?b=1").unwrap();
    assert_eq!((r.status, r.body_string().as_str()), (200, "GET /a?b=1 0"));
    assert_eq!(r.header("x-sni"), Some("localhost"));
    assert_eq!(r.header("x-host"), Some(format!("localhost:{}", port("good")).as_str()));
    // By its address, which the certificate has too. There is no SNI for addresses
    let r = get("127.0.0.1", "good", "/").unwrap();
    assert_eq!(r.header("x-sni"), Some("false"));
    assert_eq!(get("localhost", "tls12", "/").unwrap().header("x-tls"), Some("TLSv1.2"));
    if cfg!(not(target_os = "macos")) || std::env::var("LYN_TLS").is_ok() {
        assert_eq!(get("localhost", "good", "/").unwrap().header("x-tls"), Some("TLSv1.3"));
    }
    // Large bodies, both ways
    let r = OutboundClient::new().send(&OutboundRequest::new("POST", format!("https://localhost:{}/in", port("good"))).body(vec![7; 2_000_000])).unwrap();
    assert_eq!(r.body_string(), "POST /in 2000000");
    assert_eq!(get("localhost", "good", "/big").unwrap().body.len(), 3_000_000);
}

#[test]
fn other_certificates_are_refused() {
    for (server, host, why) in [
        ("other", "localhost", "isn't for 'localhost'"),
        ("other", "127.0.0.1", "isn't for '127.0.0.1'"),
        ("expired", "localhost", "has expired"),
        ("selfsigned", "localhost", "isn't from an authority"),
        ("unknown", "localhost", "isn't from an authority"),
        ("client", "localhost", "isn't accepted"),
    ] {
        let e = get(host, server, "/").err().unwrap_or_else(|| panic!("{server} was accepted for {host}"));
        assert!(e.contains(why), "{server}: {e}");
        assert!(never_arrived(&e), "{e}");
    }
}

#[test]
fn what_isnt_tls_is_refused() {
    let e = get("localhost", "plain", "/").unwrap_err();
    assert!(e.contains("handshake") && never_arrived(&e), "{e}");
    let e = get("localhost", "tls11", "/").unwrap_err();
    assert!(e.contains("handshake"), "{e}");
    // and plain HTTP to a TLS server isn't taken for an answer
    let r = OutboundClient::new().send(&OutboundRequest::new("GET", format!("http://localhost:{}/", port("good"))));
    assert!(r.is_err() || r.is_ok_and(|r| r.status == 400));
}

#[test]
fn a_handshake_ends_in_time() {
    for name in ["silent", "drip"] {
        let start = Instant::now();
        let e = OutboundClient::new().send(&OutboundRequest::new("GET", format!("https://localhost:{}/", port(name))).timeout_ms(700)).unwrap_err();
        assert!(e.contains("timed out"), "{name}: {e}");
        assert!(start.elapsed() < Duration::from_millis(2500), "{name} took {:?}", start.elapsed());
    }
}

#[test]
fn an_answer_that_is_cut_off_is_an_error() {
    assert_eq!(get("localhost", "ended", "/").unwrap().body_string(), "half of it");
    let e = get("localhost", "cut", "/").unwrap_err();
    assert!(e.contains("cut off") || e.contains("eof"), "{e}");
}

#[test]
fn addresses_of_this_machine_are_refused_for_users() {
    for scheme in ["http", "https"] {
        let e = OutboundClient::new().public_only().send(&OutboundRequest::new("GET", format!("{scheme}://localhost:{}/", port("good")))).unwrap_err();
        assert!(e.contains("isn't a public address"), "{e}");
    }
}

#[test]
fn connections_may_be_used_from_many_threads() {
    let p = port("good");
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(move || {
                for _ in 0..8 {
                    let mut c = lyn::net::connect_tls("localhost", p, Duration::from_secs(5), false).unwrap();
                    std::thread::scope(|s| {
                        s.spawn(|| c.write_all(b"GET /t HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n").unwrap());
                    });
                    let mut all = String::new();
                    c.read_to_string(&mut all).unwrap();
                    assert!(all.ends_with("GET /t 0"), "{all}");
                }
            });
        }
    });
}

// --- what uses it ---------------------------------------------------------------------------------------------------------

fn said(name: &str) -> Vec<String> {
    let r = get("localhost", "log", &format!("/said?{name}")).unwrap();
    Json::parse(&r.body_string()).unwrap().as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_string()).collect()
}

/// `localhost` counts as this machine, where TLS isn't asked for: require_tls asks for it.
fn smtp(name: &str, login: bool, require_tls: bool) -> Result<(), String> {
    let login = |s: &str| login.then(|| s.to_string());
    let host = if name == "smtps" { "smtps://localhost" } else { "localhost" };
    Mailer::smtp(host, port(name), login("ann"), login("hunter2"), require_tls).send(&Message::new("a@lyn.test", "b@lyn.test", "Hi").text("there"))
}

#[test]
fn mail_goes_over_tls() {
    smtp("smtp", true, true).unwrap();
    let told = said("smtp");
    assert_eq!(told[..3], ["open EHLO localhost", "open STARTTLS", "tls EHLO localhost"]);
    assert!(told[3].starts_with("tls AUTH PLAIN ") && told.contains(&"tls mail".to_string()), "{told:?}");
    assert!(told[2..].iter().all(|l| l.starts_with("tls ")), "{told:?}");

    smtp("smtp-login", true, true).unwrap();
    assert!(said("smtp-login").contains(&"tls AUTH LOGIN".to_string()));
    smtp("smtps", true, false).unwrap();
    assert!(said("smtps").iter().all(|l| l.starts_with("tls ")) && said("smtps").contains(&"tls mail".to_string()));
}

#[test]
fn mail_isnt_sent_to_who_cant_prove_its_name() {
    let e = smtp("smtp-wrong", true, true).unwrap_err();
    assert!(e.contains("isn't for 'localhost'"), "{e}");
    assert_eq!(said("smtp-wrong"), ["open EHLO localhost", "open STARTTLS"]);
    let e = smtp("smtp-open", true, true).unwrap_err();
    assert!(e.contains("no TLS"), "{e}");
    assert_eq!(said("smtp-open"), ["open EHLO localhost"]);
    let e = smtp("smtp-inject", true, true).unwrap_err();
    assert!(e.contains("more than its answer"), "{e}");
    assert!(!said("smtp-inject").iter().any(|l| l.contains("AUTH")));
}

#[test]
fn redis_over_tls_and_without() {
    for (name, scheme) in [("rediss", "rediss"), ("redis", "redis")] {
        let r = RedisClient::new(format!("{scheme}://:hunter2@localhost:{}/0", port(name)));
        let big = "line\r\n".repeat(50_000);
        r.set("big", &big, Some(60)).unwrap();
        assert_eq!(r.get("big").unwrap().as_deref(), Some(big.as_str()));
        assert_eq!(r.get("nothing").unwrap(), None);
        assert!(r.call(&["NONSENSE"]).unwrap_err().contains("unknown command"));
        assert_eq!(r.call(&["KEYS", "*"]).unwrap(), RedisReply::List(vec![RedisReply::Text("big".into())]));
        assert_eq!(r.command(&["CONNECTIONS"]).unwrap(), "1", "the connection is kept, also after an error");
        let c = Cache::redis(r.clone());
        assert_eq!(c.remember("sum", 60, || Ok(3i64)).unwrap(), 3);
        assert_eq!(c.remember("sum", 60, || -> Result<i64, String> { panic!("it is there") }).unwrap(), 3);

        let (open, opened) = std::sync::mpsc::channel();
        let sub = r.clone();
        let t = std::thread::spawn(move || {
            let mut got = Vec::new();
            sub.subscribe("news", move || open.send(()).unwrap(), |m| { got.push(m.to_string()); got.len() < 2 }).unwrap();
            got
        });
        opened.recv().unwrap();
        r.publish("news", "one").unwrap();
        r.publish("news", "two").unwrap();
        assert_eq!(t.join().unwrap(), ["one", "two"]);

        // Two servers with one Redis
        let hubs = [0, 1].map(|_| { let h = lyn::live::LiveHub::new(); h.use_redis(r.clone()); h.channel("orders", |_, _| true); h });
        let (open, opened) = std::sync::mpsc::channel();
        let sub = r.clone();
        let t = std::thread::spawn(move || {
            let mut got = String::new();
            sub.subscribe("lyn:live:orders", move || open.send(()).unwrap(), |m| { got = m.to_string(); false }).unwrap();
            got
        });
        opened.recv().unwrap();
        let (one, two) = (hubs[0].publish("orders", lyn::Json::Int(5)), hubs[1].publish("orders", lyn::Json::Null));
        assert!(1 < one && one < two, "{one} {two}");
        assert_eq!(t.join().unwrap(), format!(r#"{{"seq":{one},"channel":"orders","payload":5}}"#));
        let ask = |since| hubs[0].handle_http(&lyn::Request::new("GET", format!("/_lyn/live?channels=orders&since={since}").as_str())).body_string();
        assert_eq!(ask(one), format!(r#"{{"cursor":{two},"events":[{{"seq":{two},"channel":"orders","payload":null}}]}}"#));
        assert_eq!(ask(two), format!(r#"{{"cursor":{two},"events":[]}}"#));

        let e = RedisClient::new(format!("{scheme}://:wrong@localhost:{}", port(name))).get("x").unwrap_err();
        assert!(e.contains("WRONGPASS") && !e.contains(":wrong@"), "{e}");
    }
    assert!(RedisClient::new(format!("rediss://localhost:{}", port("other"))).get("x").unwrap_err().contains("isn't for"));
}

/// Waiting for a server in vain doesn't break the connection: a subscription waits for long.
#[test]
fn a_connection_goes_on_after_a_timeout() {
    let mut c = lyn::net::connect_tls("localhost", port("smtps"), Duration::from_secs(5), false).unwrap();
    let mut buf = [0; 15];
    c.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"220 mail.test\r\n");
    c.set_timeout(Duration::from_millis(120));
    for _ in 0..2 {
        assert_eq!(c.read(&mut buf).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }
    c.write_all(b"NOOP\r\n").unwrap();
    c.set_timeout(Duration::from_secs(5));
    let mut buf = [0; 8];
    c.read_exact(&mut buf).unwrap();
    assert_eq!(&buf, b"250 ok\r\n");
}

#[test]
fn files_at_s3() {
    let s3 = S3Disk::new(format!("https://localhost:{}", port("s3")), "bucket", "eu-west-1", "key", "secret");
    let key = "photos/a b+c=ü&'(1)*.txt";
    assert!(!s3.exists(key) && s3.get(key).unwrap().is_none() && !s3.delete(key).unwrap());
    s3.put(key, b"hello").unwrap();
    s3.put("photos/z", b"").unwrap();
    s3.put("other", b"x").unwrap();
    assert!(s3.exists(key));
    assert_eq!(s3.get(key).unwrap().unwrap(), b"hello");
    assert_eq!(s3.list("photos/").unwrap(), [key, "photos/z"]);
    let link = s3.temporary_url(key, 60).unwrap();
    let r = OutboundClient::new().send(&OutboundRequest::new("GET", &link)).unwrap();
    assert_eq!((r.status, r.body_string().as_str()), (200, "hello"));
    assert_eq!(OutboundClient::new().send(&OutboundRequest::new("GET", link.replace("photos", "photo"))).unwrap().status, 403);
    assert!(s3.delete(key).unwrap() && !s3.exists(key));
    let mut wrong = s3.clone();
    wrong.secret_key = "other".into();
    assert!(wrong.put("x", b"").unwrap_err().contains("SignatureDoesNotMatch"));
    let mut sts = s3.clone();
    sts.session_token = Some("a/b+c=".into());
    sts.put("x", b"1").unwrap();
    assert_eq!(OutboundClient::new().send(&OutboundRequest::new("GET", sts.temporary_url("x", 60).unwrap())).unwrap().body, b"1");
}

#[test]
fn signing_in_with_oauth() {
    let oauth = OAuthClient::new("0123456789abcdef0123456789abcdef", true).unwrap();
    let at = format!("https://localhost:{}", port("oauth"));
    let mut p = OAuthProviderConfig::github("cid", "shh", "https://app.test/back");
    (p.auth_url, p.token_url, p.userinfo_url) = (format!("{at}/authorize"), format!("{at}/token"), format!("{at}/user"));
    let (url, cookie) = oauth.begin_authorize(&p).unwrap();
    let back = OutboundClient::new().send(&OutboundRequest::new("GET", url)).unwrap().header("location").unwrap().to_string();
    let mut req = Request::new("GET", back.strip_prefix("https://app.test").unwrap());
    req.set_header("Cookie", format!("lyn_oauth_state={cookie}"));
    let user = oauth.callback(&p, &req).unwrap();
    assert_eq!((user.id.as_str(), user.email.as_deref()), ("7", Some("ann@x.test")));
    assert!(oauth.callback(&p, &req).is_err(), "a state works once");
    assert!(oauth.callback(&p, &Request::new("GET", "/back?error=access_denied")).unwrap_err().contains("access_denied"));
    let mut open = p.clone();
    open.token_url = "http://provider.test/token".into();
    assert!(oauth.callback(&open, &req).unwrap_err().contains("https://"));
    assert!(!format!("{p:?}").contains("shh"));
}

/// These tests with OpenSSL, in a process of their own.
fn again(tests: &[&str], env: &[(&str, &str)]) {
    let mut c = Command::new(std::env::current_exe().unwrap());
    c.args(tests).env("LYN_TLS", "openssl").envs(env.iter().copied());
    let out = c.output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
}

fn no_openssl() -> bool {
    let there = cfg!(not(target_os = "macos")) || ["/opt/homebrew", "/usr/local"].iter().any(|d| Path::new(d).join("opt/openssl@3/lib/libssl.3.dylib").is_file());
    if !there {
        eprintln!("not run: there is no openssl@3 of Homebrew");
    }
    !there
}

#[test]
#[cfg(target_os = "macos")]
fn all_of_it_with_openssl() {
    if std::env::var("LYN_TLS").is_err() && !no_openssl() {
        again(&[], &[]);
    }
}

/// The authorities that OpenSSL finds by itself count, without `trust()`.
#[test]
fn the_systems_authorities_are_trusted() {
    if std::env::var("LYN_TLS_TEST").is_ok() || no_openssl() {
        return;
    }
    let ca = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("tls-system{}", std::env::var("LYN_TLS").unwrap_or_default())).join("ca.pem");
    again(&["a_trusted_server", "other_certificates"], &[("SSL_CERT_FILE", ca.to_str().unwrap()), ("LYN_TLS_TEST", "1")]);
}
