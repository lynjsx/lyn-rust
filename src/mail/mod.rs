//! Zero-dependency Mailer: `Message` (CR/LF/NUL header guard, MIME multipart + attachments,
//! `.lynrs` `Node` HTML rendering), `ArrayTransport` (`Mailer::fake()`), `LogTransport` (`0700`/`0600`),
//! hardened `SmtpTransport` (CR/LF normalization before dot-stuffing against SMTP smuggling, refuses
//! plaintext AUTH to non-loopback — H-28), and Resend/Postmark/Mailgun HTTP API drivers (`OutboundClient`, H-31).

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::core::Node;
use crate::crypto::{base64_encode, random_hex};
use crate::dates;
use crate::http::middleware::now_unix;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::security::{is_loopback_host, is_safe_header_value, percent_encode_segment};
use crate::json::Json;

#[derive(Debug, Clone)]
pub struct Attachment {
    pub filename: String,
    pub content_type: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Message {
    pub from: String,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub bcc: Vec<String>,
    pub reply_to: Option<String>,
    pub subject: String,
    pub text: Option<String>,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
}

impl Message {
    pub fn new(from: impl Into<String>, to: impl Into<String>, subject: impl Into<String>) -> Self {
        Self {
            from: from.into(),
            to: vec![to.into()],
            cc: Vec::new(),
            bcc: Vec::new(),
            reply_to: None,
            subject: subject.into(),
            text: None,
            html: None,
            attachments: Vec::new(),
        }
    }

    pub fn text(mut self, body: impl Into<String>) -> Self {
        self.text = Some(body.into());
        self
    }

    pub fn html(mut self, body: impl Into<String>) -> Self {
        self.html = Some(body.into());
        self
    }

    /// Renders a `.lynrs` `Node` tree directly into the email's HTML body.
    pub fn node(mut self, node: &Node) -> Self {
        self.html = Some(node.render());
        self
    }

    pub fn attach(mut self, filename: impl Into<String>, content_type: impl Into<String>, bytes: Vec<u8>) -> Self {
        self.attachments.push(Attachment {
            filename: filename.into(),
            content_type: content_type.into(),
            bytes,
        });
        self
    }

    /// Validates all header fields against CR, LF, and NUL injection (H-08 / H-28).
    pub fn validate(&self) -> Result<(), String> {
        if address(&self.from).is_none() {
            return Err(format!("Invalid 'From' address '{}'", self.from.escape_debug()));
        }
        if self.to.is_empty() {
            return Err("Message must have at least one recipient".to_string());
        }
        for addr in self.to.iter().chain(self.cc.iter()).chain(self.bcc.iter()) {
            if address(addr).is_none() {
                return Err(format!("Invalid recipient address '{}'", addr.escape_debug()));
            }
        }
        if let Some(rt) = &self.reply_to {
            if address(rt).is_none() {
                return Err(format!("Invalid Reply-To address '{}'", rt.escape_debug()));
            }
        }
        if !is_safe_header_value(&self.subject) {
            return Err("Subject contains forbidden CR/LF/NUL characters".to_string());
        }
        for att in &self.attachments {
            if !is_safe_header_value(&att.filename) || !is_safe_header_value(&att.content_type) {
                return Err("Attachment metadata contains forbidden control characters".to_string());
            }
        }
        Ok(())
    }

    /// Encodes message into RFC 5322 / MIME wire format with base64 body encoding.
    pub fn to_mime(&self) -> Result<String, String> {
        self.validate()?;
        let random = || random_hex(16).map_err(|e| format!("no random numbers: {}", e));
        let all = |list: &[String]| list.iter().map(|a| address_header(a)).collect::<Vec<_>>().join(",\r\n ");
        let domain = address(&self.from).and_then(|a| a.1.rsplit('@').next()).unwrap_or("localhost");
        let mut out = format!("Date: {}\r\nMessage-ID: <{}@{}>\r\n", mail_date(now_unix() as i64), random()?, domain);
        out.push_str(&format!("From: {}\r\nTo: {}\r\n", address_header(&self.from), all(&self.to)));
        if !self.cc.is_empty() {
            out.push_str(&format!("Cc: {}\r\n", all(&self.cc)));
        }
        if let Some(rt) = &self.reply_to {
            out.push_str(&format!("Reply-To: {}\r\n", address_header(rt)));
        }
        out.push_str(&format!("Subject: {}\r\nMIME-Version: 1.0\r\n", words(&self.subject)));

        let part = |kind: &str, bytes: &[u8]| format!("Content-Type: {}\r\nContent-Transfer-Encoding: base64\r\n\r\n{}", kind, base64_lines(bytes));
        let plain = || part("text/plain; charset=utf-8", self.text.as_deref().unwrap_or("").as_bytes());
        let body = match &self.html {
            None => plain(),
            Some(h) => {
                let html = part("text/html; charset=utf-8", h.as_bytes());
                // (a mail program shows the last one it can)
                if self.text.is_some() { multipart("alternative", &random()?, &[plain(), html]) } else { html }
            }
        };
        if self.attachments.is_empty() {
            out.push_str(&body);
            return Ok(out);
        }
        let mut parts = vec![body];
        for att in &self.attachments {
            let name = att.filename.replace(['"', '\\'], "");
            let name = if name.is_ascii() { format!("filename=\"{}\"", name) } else { format!("filename*=UTF-8''{}", percent_encode_segment(&name)) };
            parts.push(format!(
                "Content-Type: {}\r\nContent-Disposition: attachment; {}\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                att.content_type, name, base64_lines(&att.bytes)
            ));
        }
        out.push_str(&multipart("mixed", &random()?, &parts));
        Ok(out)
    }
}

fn multipart(kind: &str, boundary: &str, parts: &[String]) -> String {
    let mut out = format!("Content-Type: multipart/{};\r\n boundary=\"{}\"\r\n\r\n", kind, boundary);
    for p in parts {
        out.push_str(&format!("--{}\r\n{}", boundary, p));
    }
    out + &format!("--{}--\r\n", boundary)
}

/// Base64 in lines of 76, as mail has it.
fn base64_lines(bytes: &[u8]) -> String {
    let all = base64_encode(bytes);
    let mut out = String::with_capacity(all.len() + all.len() / 38 + 2);
    for i in (0..all.len()).step_by(76) {
        out.push_str(&all[i..all.len().min(i + 76)]);
        out.push_str("\r\n");
    }
    if out.is_empty() { "\r\n".into() } else { out }
}

/// `Ann <ann@example.com>` or `ann@example.com`: the name, if any, and the address. None for anything else.
fn address(text: &str) -> Option<(&str, &str)> {
    let text = text.trim();
    let (name, at) = match text.strip_suffix('>') {
        Some(t) => t.rsplit_once('<')?,
        None => ("", text),
    };
    let name = name.trim();
    let name = name.strip_prefix('"').and_then(|n| n.strip_suffix('"')).unwrap_or(name);
    let (user, domain) = at.rsplit_once('@')?;
    let ok = !user.is_empty() && !domain.is_empty() && at.chars().all(|c| c.is_ascii_graphic() && !"<>,;:\"()[]\\".contains(c));
    (ok && is_safe_header_value(name)).then_some((name, at))
}

/// An address as a header has it: the name quoted, or encoded.
fn address_header(text: &str) -> String {
    match address(text) {
        None | Some(("", _)) => address(text).map_or(String::new(), |a| a.1.to_string()),
        Some((name, at)) if name.is_ascii() => format!("\"{}\" <{}>", name.replace('\\', "\\\\").replace('"', "\\\""), at),
        Some((name, at)) => format!("{} <{}>", words(name), at),
    }
}

/// Text for a header: letters outside ASCII in encoded words, which with the name of the header fit in a line.
fn words(text: &str) -> String {
    if text.is_ascii() && text.len() < 900 {
        return text.to_string();
    }
    let mut chunks = vec![String::new()];
    for c in text.chars() {
        if chunks[chunks.len() - 1].len() + c.len_utf8() > 39 {
            chunks.push(String::new());
        }
        chunks.last_mut().unwrap().push(c);
    }
    chunks.iter().map(|c| format!("=?UTF-8?B?{}?=", base64_encode(c.as_bytes()))).collect::<Vec<_>>().join("\r\n ")
}

/// `Thu, 01 Jan 1970 00:00:00 +0000`
fn mail_date(ts: i64) -> String {
    let (days, secs) = (ts.div_euclid(86_400), ts.rem_euclid(86_400));
    let (y, m, d) = dates::civil_from_days(days);
    format!("{}, {:02} {} {} {:02}:{:02}:{:02} +0000", dates::dow_short(dates::weekday_mon0(days)), d, dates::month_short(m), y, secs / 3600, secs / 60 % 60, secs % 60)
}

/// Normalizes EVERY bare CR, bare LF, or CRLF into CRLF BEFORE dot-stuffing to prevent SMTP smuggling (H-28).
pub fn smtp_data_section(raw_mime: &str) -> String {
    let mut normalized = String::with_capacity(raw_mime.len() + 32);
    let bytes = raw_mime.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            normalized.push_str("\r\n");
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
        } else if bytes[i] == b'\n' {
            normalized.push_str("\r\n");
            i += 1;
        } else {
            let ch = raw_mime[i..].chars().next().unwrap();
            normalized.push(ch);
            i += ch.len_utf8();
        }
    }
    let mut stuffed = String::with_capacity(normalized.len() + 16);
    for line in normalized.split("\r\n") {
        if line.starts_with('.') {
            stuffed.push('.');
        }
        stuffed.push_str(line);
        stuffed.push_str("\r\n");
    }
    stuffed.push_str(".\r\n");
    stuffed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MailApiProvider {
    Resend,
    Postmark,
    Mailgun,
}

#[derive(Clone)]
pub enum MailTransport {
    Array(Arc<Mutex<Vec<Message>>>),
    Log(PathBuf),
    Smtp {
        host: String,
        port: u16,
        username: Option<String>,
        password: Option<String>,
        require_tls: bool,
    },
    HttpApi {
        provider: MailApiProvider,
        api_key: String,
        endpoint: String,
        outbound: OutboundClient,
    },
}

#[derive(Clone)]
pub struct Mailer {
    transport: MailTransport,
}

impl Mailer {
    pub fn fake() -> (Self, Arc<Mutex<Vec<Message>>>) {
        let store = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                transport: MailTransport::Array(Arc::clone(&store)),
            },
            store,
        )
    }

    pub fn log_to(path: impl Into<PathBuf>) -> Self {
        Self {
            transport: MailTransport::Log(path.into()),
        }
    }

    pub fn smtp(host: impl Into<String>, port: u16, username: Option<String>, password: Option<String>, require_tls: bool) -> Self {
        Self {
            transport: MailTransport::Smtp {
                host: host.into(),
                port,
                username,
                password,
                require_tls,
            },
        }
    }

    pub fn http_api(provider: MailApiProvider, api_key: impl Into<String>, endpoint: impl Into<String>, outbound: OutboundClient) -> Self {
        Self {
            transport: MailTransport::HttpApi {
                provider,
                api_key: api_key.into(),
                endpoint: endpoint.into(),
                outbound,
            },
        }
    }

    /// The body of the request to a mail service, and its type.
    fn api_body(provider: MailApiProvider, msg: &Message) -> Result<(String, Vec<u8>), String> {
        let list = |l: &[String]| Json::Array(l.iter().map(|s| Json::from(s.as_str())).collect());
        let mut all: Vec<(&str, Json)> = Vec::new();
        let text = |s: &String| Json::from(s.as_str());
        match provider {
            MailApiProvider::Resend => {
                all.extend([("from", text(&msg.from)), ("to", list(&msg.to)), ("subject", text(&msg.subject))]);
                all.extend([("cc", &msg.cc), ("bcc", &msg.bcc)].into_iter().filter(|l| !l.1.is_empty()).map(|(k, l)| (k, list(l))));
                all.extend([("reply_to", &msg.reply_to), ("html", &msg.html), ("text", &msg.text)].into_iter().filter_map(|(k, v)| Some((k, text(v.as_ref()?)))));
                if !msg.attachments.is_empty() {
                    let files = msg.attachments.iter().map(|a| {
                        Json::from_pairs([("filename", text(&a.filename)), ("content", Json::from(base64_encode(&a.bytes))), ("content_type", text(&a.content_type))])
                    });
                    all.push(("attachments", Json::Array(files.collect())));
                }
            }
            MailApiProvider::Postmark => {
                all.extend([("From", text(&msg.from)), ("To", Json::from(msg.to.join(", "))), ("Subject", text(&msg.subject))]);
                all.extend([("Cc", &msg.cc), ("Bcc", &msg.bcc)].into_iter().filter(|l| !l.1.is_empty()).map(|(k, l)| (k, Json::from(l.join(", ")))));
                all.extend([("ReplyTo", &msg.reply_to), ("HtmlBody", &msg.html), ("TextBody", &msg.text)].into_iter().filter_map(|(k, v)| Some((k, text(v.as_ref()?)))));
                if !msg.attachments.is_empty() {
                    let files = msg.attachments.iter().map(|a| {
                        Json::from_pairs([("Name", text(&a.filename)), ("Content", Json::from(base64_encode(&a.bytes))), ("ContentType", text(&a.content_type))])
                    });
                    all.push(("Attachments", Json::Array(files.collect())));
                }
            }
            // (a form, not JSON)
            MailApiProvider::Mailgun => {
                let boundary = random_hex(16).map_err(|e| format!("no random numbers: {}", e))?;
                let mut body = Vec::new();
                let mut part = |name: &str, more: String, bytes: &[u8]| {
                    body.extend_from_slice(format!("--{}\r\nContent-Disposition: form-data; name=\"{}\"{}\r\n\r\n", boundary, name, more).as_bytes());
                    body.extend_from_slice(bytes);
                    body.extend_from_slice(b"\r\n");
                };
                for (name, values) in [("from", std::slice::from_ref(&msg.from)), ("to", &msg.to), ("cc", &msg.cc), ("bcc", &msg.bcc), ("subject", std::slice::from_ref(&msg.subject))] {
                    values.iter().for_each(|v| part(name, String::new(), v.as_bytes()));
                }
                for (name, v) in [("h:Reply-To", &msg.reply_to), ("text", &msg.text), ("html", &msg.html)] {
                    v.iter().for_each(|v| part(name, String::new(), v.as_bytes()));
                }
                for a in &msg.attachments {
                    part("attachment", format!("; filename=\"{}\"\r\nContent-Type: {}", a.filename.replace(['"', '\\'], ""), a.content_type), &a.bytes);
                }
                body.extend_from_slice(format!("--{}--\r\n", boundary).as_bytes());
                return Ok((format!("multipart/form-data; boundary={}", boundary), body));
            }
        }
        Ok(("application/json".into(), Json::from_pairs(all).to_json_string().into_bytes()))
    }

    pub fn send(&self, msg: &Message) -> Result<(), String> {
        msg.validate()?;
        match &self.transport {
            MailTransport::Array(store) => {
                store.lock().unwrap().push(msg.clone());
                Ok(())
            }
            MailTransport::Log(path) => {
                // H-30: Mail log created 0600 inside 0700 folder (contains reset links in dev)
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
                    }
                }
                let mime = msg.to_mime()?;
                let mut f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(path)
                    .map_err(|e| e.to_string())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                }
                writeln!(f, "=== MAIL ===\n{}", mime).map_err(|e| e.to_string())
            }
            MailTransport::Smtp {
                host,
                port,
                username,
                password,
                require_tls,
            } => {
                // H-28: Never send AUTH credentials over plaintext to non-loopback hosts or silently downgrade STARTTLS!
                if *require_tls || (username.is_some() && !is_loopback_host(host)) {
                    return Err(
                        "SMTP STARTTLS/SMTPS certificate verification required; refusing plaintext AUTH/downgrade (H-28)"
                            .to_string(),
                    );
                }
                send_smtp_loopback(host, *port, username.as_deref(), password.as_deref(), msg)
            }
            MailTransport::HttpApi {
                provider,
                api_key,
                endpoint,
                outbound,
            } => {
                let (kind, body) = Self::api_body(*provider, msg)?;
                let mut req = OutboundRequest::new("POST", endpoint).header("Content-Type", kind).body(body);
                match provider {
                    MailApiProvider::Resend => {
                        req = req.header("Authorization", format!("Bearer {}", api_key));
                    }
                    MailApiProvider::Postmark => {
                        req = req.header("X-Postmark-Server-Token", api_key);
                    }
                    MailApiProvider::Mailgun => {
                        let basic = base64_encode(format!("api:{}", api_key).as_bytes());
                        req = req.header("Authorization", format!("Basic {}", basic));
                    }
                }
                let res = outbound.send(&req)?;
                if res.status >= 200 && res.status < 300 {
                    Ok(())
                } else {
                    Err(format!("Mail HTTP API failed with status {}", res.status))
                }
            }
        }
    }
}

/// An address without its name.
fn bare(text: &str) -> &str {
    address(text).map_or(text, |a| a.1)
}

fn send_smtp_loopback(
    host: &str,
    port: u16,
    username: Option<&str>,
    password: Option<&str>,
    msg: &Message,
) -> Result<(), String> {
    let mut stream = TcpStream::connect((host, port)).map_err(|e| format!("SMTP connect failed: {}", e))?;
    let timeout = Duration::from_secs(10);
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let mut reader = BufReader::new(stream.try_clone().map_err(|e| e.to_string())?);

    expect_smtp(&mut reader, "220")?;
    smtp_cmd(&mut stream, &mut reader, "EHLO localhost\r\n", "250")?;
    if let (Some(u), Some(p)) = (username, password) {
        let auth_b64 = base64_encode(format!("\0{}\0{}", u, p).as_bytes());
        smtp_cmd(&mut stream, &mut reader, &format!("AUTH PLAIN {}\r\n", auth_b64), "235")?;
    }
    smtp_cmd(&mut stream, &mut reader, &format!("MAIL FROM:<{}>\r\n", bare(&msg.from)), "250")?;
    for rcpt in msg.to.iter().chain(msg.cc.iter()).chain(msg.bcc.iter()) {
        smtp_cmd(&mut stream, &mut reader, &format!("RCPT TO:<{}>\r\n", bare(rcpt)), "250")?;
    }
    smtp_cmd(&mut stream, &mut reader, "DATA\r\n", "354")?;
    let data = smtp_data_section(&msg.to_mime()?);
    stream.write_all(data.as_bytes()).map_err(|e| e.to_string())?;
    let _ = stream.flush();
    expect_smtp(&mut reader, "250")?;
    let _ = stream.write_all(b"QUIT\r\n");
    Ok(())
}

fn smtp_cmd<R: BufRead>(stream: &mut TcpStream, reader: &mut R, cmd: &str, expected: &str) -> Result<(), String> {
    stream.write_all(cmd.as_bytes()).map_err(|e| e.to_string())?;
    let _ = stream.flush();
    expect_smtp(reader, expected)
}

fn expect_smtp<R: BufRead>(reader: &mut R, code: &str) -> Result<(), String> {
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).map_err(|e| e.to_string())?;
        if !line.starts_with(code) {
            return Err(format!("Unexpected SMTP reply (expected {}): {}", code, line.trim()));
        }
        if line.len() < 4 || line.as_bytes()[3] == b' ' {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smtp_smuggling_and_header_injection_are_blocked() {
        let bad = Message::new("from@lyn.test", "to@lyn.test", "Hi\r\nBcc: evil@attacker.test");
        assert!(bad.validate().is_err());

        // Bare CR and bare LF normalized before dot-stuffing (H-28)
        let data = smtp_data_section("line1\r.\rline2\n.hidden\r\n");
        assert!(data.contains("\r\n..\r\n"));
        assert!(data.contains("\r\n..hidden\r\n"));
        assert!(!data.contains("\r.\r"));

        // Plaintext AUTH to remote SMTP refused (H-28)
        let remote = Mailer::smtp("smtp.example.com", 587, Some("user".into()), Some("pass".into()), false);
        let ok = Message::new("a@lyn.test", "b@lyn.test", "Hello").text("World");
        assert!(remote.send(&ok).is_err());

        // Fake mailer records sent messages
        let (fake, sent) = Mailer::fake();
        fake.send(&ok).unwrap();
        assert_eq!(sent.lock().unwrap().len(), 1);
    }

    #[test]
    fn mail_is_written_as_the_standards_have_it() {
        let mut m = Message::new("Tea \"Shop\" <shop@lyn.test>", "Zoë <zoe@lyn.test>", "Grüße aus der Teestube, und noch viel mehr, das nicht in eine Zeile passt").text("plain").html("<p>rich</p>");
        m.to.push("bob@lyn.test".into());
        m.reply_to = Some("help@lyn.test".into());
        let mime = m.to_mime().unwrap();
        assert!(mime.lines().all(|l| l.len() <= 78), "{mime}");
        assert!(mime.contains("From: \"Tea \\\"Shop\\\"\" <shop@lyn.test>\r\nTo: =?UTF-8?B?Wm/Dqw==?= <zoe@lyn.test>,\r\n bob@lyn.test\r\nReply-To: help@lyn.test\r\nSubject: =?UTF-8?B?"), "{mime}");
        assert!(mime.starts_with("Date: ") && mime.contains("+0000\r\nMessage-ID: <") && mime.contains("@lyn.test>\r\n"), "{mime}");
        assert!(mime.contains("multipart/alternative") && !mime.contains("multipart/mixed"));
        assert!(mime.find("text/plain").unwrap() < mime.find("text/html").unwrap());
        let long = Message::new("a@lyn.test", "b@lyn.test", "Hi").text("x".repeat(500)).attach("café.pdf", "application/pdf", vec![0; 300]).to_mime().unwrap();
        assert!(long.lines().all(|l| l.len() <= 78) && long.contains("multipart/mixed") && long.contains("filename*=UTF-8''caf%C3%A9.pdf"), "{long}");
        assert_eq!(mail_date(1_797_537_598), "Thu, 17 Dec 2026 19:59:58 +0000");
        for bad in ["ann", "ann@", "a b@lyn.test", "a@lyn.test, b@lyn.test", "Ann <a@lyn.test> x", "<a@lyn.test>\r\nBcc: x@y", "a@lyn.test> SIZE=1 <b@lyn.test"] {
            assert!(Message::new("a@lyn.test", bad, "Hi").validate().is_err(), "{bad}");
        }
    }

    /// A mail server that takes one message, and says what it was told.
    #[test]
    fn the_mail_server_gets_addresses_without_names() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let told = std::thread::spawn(move || {
            let (mut s, _) = server.accept().unwrap();
            let mut r = BufReader::new(s.try_clone().unwrap());
            s.write_all(b"220 hello\r\n").unwrap();
            let (mut said, mut data) = (String::new(), false);
            loop {
                let mut l = String::new();
                if r.read_line(&mut l).unwrap() == 0 || l.starts_with("QUIT") { return said; }
                said.push_str(&l);
                data = if data { l != ".\r\n" } else { l.starts_with("DATA") };
                if !data || l.starts_with("DATA") { s.write_all(if data { b"354 go on\r\n" } else { b"250 ok\r\n" }).unwrap(); }
            }
        });
        let mut m = Message::new("Shop <shop@lyn.test>", "Ann <ann@lyn.test>", "Hi").text("body");
        m.bcc.push("boss@lyn.test".into());
        Mailer::smtp("127.0.0.1", port, None, None, false).send(&m).unwrap();
        let told = told.join().unwrap();
        assert!(told.contains("MAIL FROM:<shop@lyn.test>\r\nRCPT TO:<ann@lyn.test>\r\nRCPT TO:<boss@lyn.test>\r\nDATA\r\n"), "{told}");
        assert!(told.matches("boss@").count() == 1, "nobody sees who else got it");
    }

    #[test]
    fn mail_services_get_the_whole_message() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        for p in [MailApiProvider::Resend, MailApiProvider::Postmark, MailApiProvider::Mailgun] {
            let s = sent.clone();
            let client = OutboundClient::with_mock(move |r| {
                s.lock().unwrap().push(format!("{:?} {}", r.headers, String::from_utf8_lossy(&r.body)));
                Ok(crate::http::outbound::OutboundResponse { status: 200, headers: vec![], body: vec![] })
            });
            let mut m = Message::new("a@lyn.test", "b@lyn.test", "Hi").text("words").attach("a.txt", "text/plain", b"file".to_vec());
            (m.cc, m.bcc, m.reply_to) = (vec!["c@lyn.test".into()], vec!["d@lyn.test".into()], Some("e@lyn.test".into()));
            Mailer::http_api(p, "key", "http://127.0.0.1/send", client).send(&m).unwrap();
        }
        let sent = sent.lock().unwrap();
        assert!(sent[0].contains(r#""cc":["c@lyn.test"],"bcc":["d@lyn.test"],"reply_to":"e@lyn.test","text":"words","attachments":[{"filename":"a.txt","content":"ZmlsZQ==","content_type":"text/plain"}]"#), "{}", sent[0]);
        assert!(sent[1].contains(r#""Cc":"c@lyn.test","Bcc":"d@lyn.test","ReplyTo":"e@lyn.test","TextBody":"words","Attachments":[{"Name":"a.txt","Content":"ZmlsZQ==","ContentType":"text/plain"}]"#), "{}", sent[1]);
        assert!(sent[2].contains("multipart/form-data") && sent[2].contains("name=\"h:Reply-To\"\r\n\r\ne@lyn.test\r\n") && sent[2].contains("name=\"attachment\"; filename=\"a.txt\"\r\nContent-Type: text/plain\r\n\r\nfile\r\n"), "{}", sent[2]);
    }
}
