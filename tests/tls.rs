//! TLS against servers with certificates that are made here and thrown away: which are accepted, and that nothing is sent to
//! the others. On macOS all of it runs twice, with the system's TLS and with OpenSSL, if Homebrew has it.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use lyn::http::outbound::{never_arrived, OutboundClient, OutboundRequest, OutboundResponse};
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
