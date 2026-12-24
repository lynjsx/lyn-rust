//! Zero-dependency Mailer: `Message` (CR/LF/NUL header guard, MIME multipart + attachments,
//! `.lynrs` `Node` HTML rendering), `ArrayTransport` (`Mailer::fake()`), `LogTransport` (`0700`/`0600`),
//! hardened `SmtpTransport` (CR/LF normalization before dot-stuffing against SMTP smuggling; TLS by STARTTLS or from the
//! first byte on port 465, with the certificate checked; no password without it, except to this machine — H-28),
//! Resend/Postmark/Mailgun HTTP API drivers (`OutboundClient`, H-31), and mail sent by the job queue (`send_later`).

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::core::Node;
use crate::crypto::{base64_decode, base64_encode, random_hex};
use crate::dates;
use crate::http::middleware::now_unix;
use crate::http::outbound::{is_private_way, OutboundClient, OutboundRequest};
use crate::http::security::{is_loopback_host, is_safe_header_value, percent_encode_segment};
use crate::json::Json;
use crate::net::{self, Stream};
use crate::queue::{DispatchOptions, Queue};
use crate::sync::Held;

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

    /// The message as a job of the queue has it.
    fn to_job(&self) -> Json {
        let list = |l: &[String]| Json::Array(l.iter().map(|s| Json::from(s.as_str())).collect());
        let maybe = |t: &Option<String>| t.as_deref().map_or(Json::Null, Json::from);
        let files = self.attachments.iter().map(|a| Json::from_pairs([("name", Json::from(a.filename.as_str())), ("type", Json::from(a.content_type.as_str())), ("data", Json::from(base64_encode(&a.bytes)))]));
        Json::from_pairs([
            ("from", Json::from(self.from.as_str())),
            ("to", list(&self.to)),
            ("cc", list(&self.cc)),
            ("bcc", list(&self.bcc)),
            ("reply_to", maybe(&self.reply_to)),
            ("subject", Json::from(self.subject.as_str())),
            ("text", maybe(&self.text)),
            ("html", maybe(&self.html)),
            ("attachments", Json::Array(files.collect())),
        ])
    }

    fn from_job(j: &Json) -> Result<Self, String> {
        let text = |j: &Json, k: &str| j.get(k).and_then(Json::as_str).map(str::to_string);
        let list = |k: &str| j.get(k).and_then(Json::as_array).unwrap_or(&[]).iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>();
        let mut attachments = Vec::new();
        for a in j.get("attachments").and_then(Json::as_array).unwrap_or(&[]) {
            let bytes = base64_decode(a.get("data").and_then(Json::as_str).unwrap_or(""))?;
            attachments.push(Attachment { filename: text(a, "name").unwrap_or_default(), content_type: text(a, "type").unwrap_or_default(), bytes });
        }
        Ok(Self {
            from: text(j, "from").ok_or("this job has no mail in it (it may have been sent already)")?,
            to: list("to"),
            cc: list("cc"),
            bcc: list("bcc"),
            reply_to: text(j, "reply_to"),
            subject: text(j, "subject").unwrap_or_default(),
            text: text(j, "text"),
            html: text(j, "html"),
            attachments,
        })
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

/// The headers at the top of a message, besides those that the message says itself.
fn own_headers(mime: &str) -> Vec<(String, String)> {
    let top = mime.split("\r\n\r\n").next().unwrap_or("").replace("\r\n ", " ");
    top.split("\r\n").filter_map(|l| l.split_once(": ")).filter(|(k, _)| !["From", "To", "Cc", "Reply-To", "Subject"].contains(k)).map(|(k, v)| (k.to_string(), v.trim().to_string())).collect()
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
        Some((name, at)) if name.is_ascii() => format!("{} <{}>", quoted(&unescaped(name)), at),
        Some((name, at)) => format!("{} <{}>", words(&unescaped(name)), at),
    }
}

fn quoted(name: &str) -> String {
    format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A name without the backslashes that a quoted one has: `Ann \"A\" Lee`.
fn unescaped(name: &str) -> String {
    let (mut out, mut chars) = (String::with_capacity(name.len()), name.chars());
    while let Some(c) = chars.next() {
        out.push(if c == '\\' { chars.next().unwrap_or(c) } else { c });
    }
    out
}

/// An address for a mail service. They read a comma as the start of the next one, so a name with signs of its own is quoted:
/// whoever types a name can't add somebody.
fn single(t: &str) -> String {
    match address(t) {
        Some((name, at)) if name.contains([',', ';', ':', '<', '>', '@', '(', ')', '[', ']', '\\', '"']) => format!("{} <{}>", quoted(&unescaped(name)), at),
        _ => t.to_string(),
    }
}

fn listed(all: &[String]) -> String {
    all.iter().map(|t| single(t)).collect::<Vec<_>>().join(", ")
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
    queue: Option<Queue>,
}

/// The job that `send_later` makes.
const MAIL_JOB: &str = "lyn.mail";

impl Mailer {
    pub fn fake() -> (Self, Arc<Mutex<Vec<Message>>>) {
        let store = Arc::new(Mutex::new(Vec::new()));
        (Self::of(MailTransport::Array(Arc::clone(&store))), store)
    }

    fn of(transport: MailTransport) -> Self {
        Self { transport, queue: None }
    }

    /// Lets the job queue send what `send_later` is given. `lynrs queue:work` does it.
    pub fn with_queue(mut self, queue: &Queue) -> Self {
        let sender = self.clone();
        queue.register(MAIL_JOB, move |job, mail| {
            sender.send(&Message::from_job(mail)?)?;
            // (a mail can have a link to sign in with: it doesn't stay in the database)
            job.forget_payload();
            Ok(Json::Null)
        });
        self.queue = Some(queue.clone());
        self
    }

    /// Leaves a message to the queue, and gives the job's id. One that can't be sent is tried again, five times in all.
    pub fn send_later(&self, msg: &Message) -> Result<i64, String> {
        msg.validate()?;
        let queue = self.queue.as_ref().ok_or("send_later needs a queue: make the mailer with .with_queue(&queue)")?;
        queue.dispatch(MAIL_JOB, msg.to_job(), DispatchOptions { max_attempts: 5, ..Default::default() })
    }

    pub fn log_to(path: impl Into<PathBuf>) -> Self {
        Self::of(MailTransport::Log(path.into()))
    }

    /// A mail server. With port 465, or `smtps://` before the host, TLS is there from the first byte; otherwise it starts when the server offers it
    /// (STARTTLS), and its certificate has to be right. `require_tls` refuses a server that doesn't offer it, and so does a
    /// user name, as a password is only sent in the open to this machine.
    pub fn smtp(host: impl Into<String>, port: u16, username: Option<String>, password: Option<String>, require_tls: bool) -> Self {
        Self::of(MailTransport::Smtp { host: host.into(), port, username, password, require_tls })
    }

    pub fn resend(api_key: impl Into<String>) -> Self {
        Self::http_api(MailApiProvider::Resend, api_key, "https://api.resend.com/emails", OutboundClient::new())
    }

    pub fn postmark(server_token: impl Into<String>) -> Self {
        Self::http_api(MailApiProvider::Postmark, server_token, "https://api.postmarkapp.com/email", OutboundClient::new())
    }

    /// `domain` is the one Mailgun sends for. (A domain in the EU: `http_api` with `https://api.eu.mailgun.net/v3/...`)
    pub fn mailgun(domain: &str, api_key: impl Into<String>) -> Self {
        let url = format!("https://api.mailgun.net/v3/{}/messages", percent_encode_segment(domain));
        Self::http_api(MailApiProvider::Mailgun, api_key, url, OutboundClient::new())
    }

    pub fn http_api(provider: MailApiProvider, api_key: impl Into<String>, endpoint: impl Into<String>, outbound: OutboundClient) -> Self {
        Self::of(MailTransport::HttpApi { provider, api_key: api_key.into(), endpoint: endpoint.into(), outbound })
    }

    /// The body of the request to a mail service, and its type.
    fn api_body(provider: MailApiProvider, msg: &Message) -> Result<(String, Vec<u8>), String> {
        let list = |l: &[String]| Json::Array(l.iter().map(|s| Json::from(single(s))).collect());
        let mut all: Vec<(&str, Json)> = Vec::new();
        let text = |s: &String| Json::from(s.as_str());
        match provider {
            MailApiProvider::Resend => {
                all.extend([("from", Json::from(single(&msg.from))), ("to", list(&msg.to)), ("subject", text(&msg.subject))]);
                all.extend([("cc", &msg.cc), ("bcc", &msg.bcc)].into_iter().filter(|l| !l.1.is_empty()).map(|(k, l)| (k, list(l))));
                all.extend(msg.reply_to.iter().map(|a| ("reply_to", Json::from(single(a)))));
                all.extend([("html", &msg.html), ("text", &msg.text)].into_iter().filter_map(|(k, v)| Some((k, text(v.as_ref()?)))));
                if !msg.attachments.is_empty() {
                    let files = msg.attachments.iter().map(|a| {
                        Json::from_pairs([("filename", text(&a.filename)), ("content", Json::from(base64_encode(&a.bytes))), ("content_type", text(&a.content_type))])
                    });
                    all.push(("attachments", Json::Array(files.collect())));
                }
            }
            MailApiProvider::Postmark => {
                all.extend([("From", Json::from(single(&msg.from))), ("To", Json::from(listed(&msg.to))), ("Subject", text(&msg.subject))]);
                all.extend([("Cc", &msg.cc), ("Bcc", &msg.bcc)].into_iter().filter(|l| !l.1.is_empty()).map(|(k, l)| (k, Json::from(listed(l)))));
                all.extend(msg.reply_to.iter().map(|a| ("ReplyTo", Json::from(single(a)))));
                all.extend([("HtmlBody", &msg.html), ("TextBody", &msg.text)].into_iter().filter_map(|(k, v)| Some((k, text(v.as_ref()?)))));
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
                for (name, values) in [("from", std::slice::from_ref(&msg.from)), ("to", &msg.to), ("cc", &msg.cc), ("bcc", &msg.bcc), ("h:Reply-To", msg.reply_to.as_slice())] {
                    values.iter().for_each(|v| part(name, String::new(), single(v).as_bytes()));
                }
                for (name, v) in [("subject", Some(&msg.subject)), ("text", msg.text.as_ref()), ("html", msg.html.as_ref())] {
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
        let at = std::time::SystemTime::now();
        let mut headers = Vec::new();
        let done = self.hand_over(msg, &mut headers);
        let name = match &self.transport {
            MailTransport::Array(_) => return done, // (a test's)
            MailTransport::Log(_) => "log",
            MailTransport::Smtp { .. } => "smtp",
            MailTransport::HttpApi { provider: MailApiProvider::Resend, .. } => "resend",
            MailTransport::HttpApi { provider: MailApiProvider::Postmark, .. } => "postmark",
            MailTransport::HttpApi { provider: MailApiProvider::Mailgun, .. } => "mailgun",
        };
        // (for Studio, in development: it changes nothing here)
        if let Some(store) = crate::dev::activity::keeping() {
            let status = if done.is_err() { "failed" } else if name == "log" { "logged" } else { "sent" };
            store.add_mail(msg, name, status, at, done.as_ref().err().map(String::as_str), &headers);
        }
        done
    }

    /// Gives a message to the transport. `headers`: those of the message as it goes out, where it is made here.
    fn hand_over(&self, msg: &Message, headers: &mut Vec<(String, String)>) -> Result<(), String> {
        match &self.transport {
            MailTransport::Array(store) => {
                store.lock().held().push(msg.clone());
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
                let mime = msg.to_mime().inspect(|m| *headers = own_headers(m))?;
                let mut how = OpenOptions::new();
                how.create(true).append(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
                let mut f = how.open(path).map_err(|e| e.to_string())?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
                }
                // (in one piece: another process may write one at the same time)
                f.write_all(format!("=== MAIL ===\n{}\n", mime).as_bytes()).map_err(|e| e.to_string())
            }
            MailTransport::Smtp {
                host,
                port,
                username,
                password,
                require_tls,
            } => {
                let login = match (username.as_deref(), password.as_deref()) {
                    (Some(u), p) => Some((u, p.unwrap_or(""))),
                    _ => None,
                };
                send_smtp(host, *port, login, *require_tls, msg, headers)
            }
            MailTransport::HttpApi {
                provider,
                api_key,
                endpoint,
                outbound,
            } => {
                if !is_private_way(endpoint) {
                    return Err("The address of a mail service has to start with https://, as it gets your key".into());
                }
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

const SMTP_CONNECT: Duration = Duration::from_secs(10);
/// (a server may look at a whole message before it takes it)
const SMTP_WAIT: Duration = Duration::from_secs(60);

fn send_smtp(host: &str, port: u16, login: Option<(&str, &str)>, require_tls: bool, msg: &Message, headers: &mut Vec<(String, String)>) -> Result<(), String> {
    let data = smtp_data_section(&msg.to_mime().inspect(|m| *headers = own_headers(m))?);
    let (host, from_the_start) = match host.strip_prefix("smtps://") {
        Some(h) => (h, true),
        None => (host, port == 465),
    };
    let here = is_loopback_host(host);
    let connected = if from_the_start { net::connect_tls(host, port, SMTP_CONNECT, false) } else { net::connect(host, port, SMTP_CONNECT, false) };
    let mut smtp = Smtp(BufReader::new(connected.map_err(|e| format!("SMTP: {}", e))?));
    smtp.expect("220")?;
    let mut can = smtp.hello()?;
    // To this machine TLS is only for who asks for it: nobody is in between, and its certificate is rarely for "localhost"
    if !smtp.0.get_ref().is_tls() && can.iter().any(|c| c == "STARTTLS") && (require_tls || !here) {
        smtp.say("STARTTLS", "220")?;
        smtp = smtp.start_tls(host)?;
        can = smtp.hello()?; // (what it said before TLS doesn't count)
    }
    if !smtp.0.get_ref().is_tls() && (require_tls || (login.is_some() && !here)) {
        return Err(format!("SMTP: {}:{} offers no TLS (STARTTLS), and without it {} (H-28)", host, port, if login.is_some() { "no password is sent" } else { "nothing is sent, as require_tls is true" }));
    }
    smtp.0.get_mut().set_timeout(SMTP_WAIT);
    if let Some((user, password)) = login {
        let ways: Vec<&str> = can.iter().filter_map(|c| c.strip_prefix("AUTH ")).flat_map(str::split_whitespace).collect();
        if ways.contains(&"LOGIN") && !ways.contains(&"PLAIN") {
            smtp.say("AUTH LOGIN", "334")?;
            smtp.say(&base64_encode(user.as_bytes()), "334")?;
            smtp.say(&base64_encode(password.as_bytes()), "235")?;
        } else {
            smtp.say(&format!("AUTH PLAIN {}", base64_encode(format!("\0{}\0{}", user, password).as_bytes())), "235")?;
        }
    }
    smtp.say(&format!("MAIL FROM:<{}>", bare(&msg.from)), "250")?;
    for rcpt in msg.to.iter().chain(msg.cc.iter()).chain(msg.bcc.iter()) {
        smtp.say(&format!("RCPT TO:<{}>", bare(rcpt)), "25")?;
    }
    smtp.say("DATA", "354")?;
    smtp.0.get_mut().write_all(data.as_bytes()).map_err(|e| format!("SMTP: {}", e))?;
    smtp.expect("250")?;
    let _ = smtp.0.get_mut().write_all(b"QUIT\r\n");
    Ok(())
}

struct Smtp(BufReader<Stream>);

impl Smtp {
    /// What the server can do: `["STARTTLS", "AUTH PLAIN LOGIN", ...]`, in capitals.
    fn hello(&mut self) -> Result<Vec<String>, String> {
        let lines = self.say("EHLO localhost", "250")?;
        Ok(lines.iter().skip(1).map(|l| l.to_ascii_uppercase()).collect())
    }

    fn start_tls(self, host: &str) -> Result<Self, String> {
        // Something that came with the answer to STARTTLS was sent by whoever is in between, to be taken for the server's
        if !self.0.buffer().is_empty() {
            return Err("SMTP: the server sent more than its answer to STARTTLS".into());
        }
        Ok(Self(BufReader::new(self.0.into_inner().start_tls(host).map_err(|e| format!("SMTP: {}", e))?)))
    }

    /// Sends a line, and gives the lines of the answer. An error doesn't have what was sent, which can be a password.
    fn say(&mut self, line: &str, code: &str) -> Result<Vec<String>, String> {
        self.0.get_mut().write_all(format!("{}\r\n", line).as_bytes()).map_err(|e| format!("SMTP: {}", e))?;
        self.expect(code)
    }

    fn expect(&mut self, code: &str) -> Result<Vec<String>, String> {
        let mut lines = Vec::new();
        loop {
            let mut line = Vec::new();
            (&mut self.0).take(4096).read_until(b'\n', &mut line).map_err(|e| format!("SMTP: {}", e))?;
            if line.last() != Some(&b'\n') || lines.len() > 100 {
                return Err("SMTP: the server ended the connection, or said too much".into());
            }
            let line = String::from_utf8_lossy(&line).trim_end().to_string();
            if !line.starts_with(code) {
                return Err(format!("Unexpected SMTP reply (expected {}): {}", code, line));
            }
            lines.push(line.get(4..).unwrap_or("").to_string());
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok(lines);
            }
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

        let ok = Message::new("a@lyn.test", "b@lyn.test", "Hello").text("World");
        let open = Mailer::http_api(MailApiProvider::Resend, "key", "http://mail.example.com/", OutboundClient::with_mock(|_| panic!("the key was sent in the open")));
        assert!(open.send(&ok).unwrap_err().contains("https://"));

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
    fn the_queue_sends_mail_later() {
        let queue = Queue::memory();
        let (mailer, sent) = Mailer::fake();
        assert!(mailer.send_later(&Message::new("a@lyn.test", "b@lyn.test", "Hi")).is_err());
        let mailer = mailer.with_queue(&queue);
        assert!(mailer.send_later(&Message::new("a@lyn.test", "nobody", "Hi")).is_err(), "it is checked at once");
        let mut m = Message::new("Shop <a@lyn.test>", "b@lyn.test", "Grüße").html("<b>link</b>").attach("a.bin", "application/pdf", vec![0, 255, 10]);
        (m.cc, m.bcc, m.reply_to) = (vec!["c@lyn.test".into()], vec!["d@lyn.test".into()], Some("e@lyn.test".into()));
        let id = mailer.send_later(&m).unwrap();
        assert!(sent.lock().unwrap().is_empty());
        assert_eq!(queue.work("default", 9), 1);
        let got = sent.lock().unwrap()[0].clone();
        assert_eq!(format!("{got:?}"), format!("{m:?}"));
        let job = queue.find(id).unwrap();
        assert_eq!((job.status.as_str(), job.payload.to_json_string().as_str()), ("completed", "null"));
    }

    /// A name as somebody typed it, or with the quotes and backslashes of a mail's own: one address stays one.
    #[test]
    fn names_with_signs_of_their_own() {
        for (given, header) in [
            ("ann@lyn.test", "ann@lyn.test"),
            ("Ann <ann@lyn.test>", "\"Ann\" <ann@lyn.test>"),
            ("Lee, Ann <ann@lyn.test>", "\"Lee, Ann\" <ann@lyn.test>"),
            (r#""Lee, Ann" <ann@lyn.test>"#, "\"Lee, Ann\" <ann@lyn.test>"),
            (r#""Ann \"A\" Lee" <ann@lyn.test>"#, r#""Ann \"A\" Lee" <ann@lyn.test>"#),
            (r#"Ann \\ Lee <ann@lyn.test>"#, r#""Ann \\ Lee" <ann@lyn.test>"#),
            (r#""Jo <x@y.test>" <ann@lyn.test>"#, r#""Jo <x@y.test>" <ann@lyn.test>"#),
            (r#"Jo <x@y.test>, Bo <ann@lyn.test>"#, r#""Jo <x@y.test>, Bo" <ann@lyn.test>"#),
        ] {
            let m = Message::new("a@lyn.test", given, "Hi").text("x");
            let mime = m.to_mime().unwrap();
            assert!(mime.contains(&format!("\r\nTo: {header}\r\n")), "{given}: {mime}");
        }
        // In one text of all addresses a comma of a name would make two of it
        let all: Vec<String> = ["ann@lyn.test", "Lee, Ann <ann@lyn.test>", r#""Bo; \"B\"" <bo@lyn.test>"#, "Zoë <zoe@lyn.test>", "Cy (home) <cy@lyn.test>"].map(String::from).into();
        assert_eq!(listed(&all), r#"ann@lyn.test, "Lee, Ann" <ann@lyn.test>, "Bo; \"B\"" <bo@lyn.test>, Zoë <zoe@lyn.test>, "Cy (home)" <cy@lyn.test>"#);
        assert_eq!((listed(&[]), unescaped("a\\"), unescaped("\\\\\\\"")), (String::new(), "a\\".into(), "\\\"".into()));
        // The services read a comma as the start of the next address: a name that somebody typed adds nobody
        let odd = |at: &str| format!("spy@evil.test, Ann <{at}@lyn.test>");
        let mut m = Message::new(odd("a"), odd("b"), "Hi").text("words");
        (m.cc, m.bcc, m.reply_to) = (vec![odd("c"), "Zoë <z@lyn.test>".into()], vec![odd("d")], Some(odd("e")));
        for p in [MailApiProvider::Resend, MailApiProvider::Postmark, MailApiProvider::Mailgun] {
            let body = String::from_utf8(Mailer::api_body(p, &m).unwrap().1).unwrap().replace(r#"\""#, r#"""#);
            assert!(["a", "b", "c", "d", "e"].iter().all(|who| body.contains(&format!(r#""spy@evil.test, Ann" <{who}@lyn.test>"#))) && body.contains("Zoë <z@lyn.test>"), "{p:?}: {body}");
            assert_eq!(body.matches("spy@evil.test").count(), 5, "{p:?}");
        }
        // What Studio shows of the head: not what it has already, and a folded line in one piece
        let mut m = Message::new("a@lyn.test", "b@lyn.test", "x".repeat(200)).text("Subject: no header\r\nX: y");
        m.reply_to = Some("c@lyn.test".into());
        let head = own_headers(&m.to_mime().unwrap());
        let names: Vec<&str> = head.iter().map(|h| h.0.as_str()).collect();
        assert!(names.contains(&"Date") && names.contains(&"Message-ID") && names.contains(&"Content-Type"), "{names:?}");
        assert!(!["From", "To", "Reply-To", "Subject", "X"].iter().any(|n| names.contains(n)) && head.iter().all(|h| !h.1.contains(['\r', '\n'])), "{head:?}");
        assert_eq!(own_headers("A: b\r\n c\r\nTo: x\r\n\r\nE: f"), [("A".to_string(), "b c".to_string())]);
    }

    /// Mails that are sent at the same time, by threads or by processes, are one after the other in the log.
    #[test]
    fn mails_at_once_in_the_log() {
        let dir = crate::temp::Temp::new("lyn_mail_log");
        let log = Mailer::log_to(dir.join("mail.log"));
        std::thread::scope(|s| {
            for who in ["ann", "bo", "cy", "di"] {
                let log = &log;
                s.spawn(move || (0..50).for_each(|_| log.hand_over(&Message::new("shop@lyn.test", format!("{who}@lyn.test"), "Tea").text("Hello"), &mut Vec::new()).unwrap()));
            }
        });
        let text = fs::read_to_string(dir.join("mail.log")).unwrap();
        let mails: Vec<&str> = text.split("=== MAIL ===\n").collect();
        assert_eq!((mails.len(), mails[0]), (201, ""));
        for m in &mails[1..] {
            assert!(m.starts_with("Date: ") && m.matches("\r\nTo: ").count() == 1 && m.ends_with("\r\nSGVsbG8=\r\n\n"), "{m:?}");
        }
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
