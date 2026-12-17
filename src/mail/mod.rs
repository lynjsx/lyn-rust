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
use crate::crypto::base64_encode;
use crate::http::outbound::{OutboundClient, OutboundRequest};
use crate::http::security::{is_loopback_host, is_safe_header_value};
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
        if !is_safe_header_value(&self.from) || self.from.trim().is_empty() {
            return Err("Invalid 'From' address or forbidden CR/LF/NUL characters".to_string());
        }
        if self.to.is_empty() {
            return Err("Message must have at least one recipient".to_string());
        }
        for addr in self.to.iter().chain(self.cc.iter()).chain(self.bcc.iter()) {
            if !is_safe_header_value(addr) || !addr.contains('@') {
                return Err(format!("Invalid recipient address '{}'", addr));
            }
        }
        if let Some(rt) = &self.reply_to {
            if !is_safe_header_value(rt) {
                return Err("Invalid Reply-To header".to_string());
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
        let mut out = String::new();
        out.push_str(&format!("From: {}\r\n", self.from));
        out.push_str(&format!("To: {}\r\n", self.to.join(", ")));
        if !self.cc.is_empty() {
            out.push_str(&format!("Cc: {}\r\n", self.cc.join(", ")));
        }
        if let Some(rt) = &self.reply_to {
            out.push_str(&format!("Reply-To: {}\r\n", rt));
        }
        out.push_str(&format!("Subject: {}\r\n", self.subject));
        out.push_str("MIME-Version: 1.0\r\n");

        if self.attachments.is_empty() && self.html.is_none() {
            out.push_str("Content-Type: text/plain; charset=utf-8\r\n");
            out.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
            out.push_str(&base64_encode(self.text.as_deref().unwrap_or("").as_bytes()));
            out.push_str("\r\n");
            return Ok(out);
        }

        let boundary = "lyn_mime_boundary_01";
        out.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{}\"\r\n\r\n",
            boundary
        ));
        if let Some(t) = &self.text {
            out.push_str(&format!(
                "--{}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
                boundary,
                base64_encode(t.as_bytes())
            ));
        }
        if let Some(h) = &self.html {
            out.push_str(&format!(
                "--{}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
                boundary,
                base64_encode(h.as_bytes())
            ));
        }
        for att in &self.attachments {
            let safe_fn = att.filename.replace('"', "");
            out.push_str(&format!(
                "--{}\r\nContent-Type: {}\r\nContent-Disposition: attachment; filename=\"{}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}\r\n",
                boundary,
                att.content_type,
                safe_fn,
                base64_encode(&att.bytes)
            ));
        }
        out.push_str(&format!("--{}--\r\n", boundary));
        Ok(out)
    }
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

    pub fn build_api_payload(provider: MailApiProvider, msg: &Message) -> Json {
        let mut obj = Json::object();
        match provider {
            MailApiProvider::Resend => {
                obj.insert("from", Json::from(msg.from.as_str()));
                obj.insert("to", Json::Array(msg.to.iter().map(|s| Json::from(s.as_str())).collect()));
                obj.insert("subject", Json::from(msg.subject.as_str()));
                if let Some(h) = &msg.html {
                    obj.insert("html", Json::from(h.as_str()));
                }
                if let Some(t) = &msg.text {
                    obj.insert("text", Json::from(t.as_str()));
                }
            }
            MailApiProvider::Postmark => {
                obj.insert("From", Json::from(msg.from.as_str()));
                obj.insert("To", Json::from(msg.to.join(",")));
                obj.insert("Subject", Json::from(msg.subject.as_str()));
                if let Some(h) = &msg.html {
                    obj.insert("HtmlBody", Json::from(h.as_str()));
                }
                if let Some(t) = &msg.text {
                    obj.insert("TextBody", Json::from(t.as_str()));
                }
            }
            MailApiProvider::Mailgun => {
                obj.insert("from", Json::from(msg.from.as_str()));
                obj.insert("to", Json::from(msg.to.join(",")));
                obj.insert("subject", Json::from(msg.subject.as_str()));
                if let Some(h) = &msg.html {
                    obj.insert("html", Json::from(h.as_str()));
                }
                if let Some(t) = &msg.text {
                    obj.insert("text", Json::from(t.as_str()));
                }
            }
        }
        obj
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
                let payload = Self::build_api_payload(*provider, msg);
                let mut req = OutboundRequest::new("POST", endpoint)
                    .header("Content-Type", "application/json")
                    .body(payload.to_json_string().into_bytes());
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
    smtp_cmd(&mut stream, &mut reader, &format!("MAIL FROM:<{}>\r\n", msg.from), "250")?;
    for rcpt in msg.to.iter().chain(msg.cc.iter()).chain(msg.bcc.iter()) {
        smtp_cmd(&mut stream, &mut reader, &format!("RCPT TO:<{}>\r\n", rcpt), "250")?;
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
}
