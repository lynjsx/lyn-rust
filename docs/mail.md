# Mail

Write a mail as a component, and send it with a `Mailer` that you make once, in the [setup file](getting-started.md#the-setup-file):

```rust
// app/boot.rs
use std::sync::OnceLock;
use lyn::mail::Mailer;
use lyn::Setup;

static MAILER: OnceLock<Mailer> = OnceLock::new();

pub fn mailer() -> &'static Mailer {
    MAILER.get().expect("setup() makes the mailer")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let _ = MAILER.set(if s.production {
        Mailer::smtp("mail.example.com", 587, s.env.get("MAIL_USER"), s.env.get("MAIL_PASSWORD"), true)
    } else {
        Mailer::log_to("storage/mail.log")
    });
    Ok(())
}
```

```rust
// ui/mail/welcome.lynrs
use crate::bootstrap::mailer;
use lyn::mail::Message;

pub fn WelcomeMail(name: &str, link: &str) -> Node {
    return (
        <div style="font-family: sans-serif">
            <h1>Welcome, {name}</h1>
            <p><a href={link}>Confirm your address</a></p>
        </div>
    );
}

pub fn send_welcome(email: &str, name: &str) -> Result<(), String> {
    let body = WelcomeMail(name, "https://shop.example.com/confirm");
    let mail = Message::new("shop@example.com", email, "Welcome to the shop").node(&body);
    mailer().send(&mail).map_err(|e| {
        eprintln!("mail: {e}");
        "We couldn't send you a mail. Is the address right?".to_string()
    })
}
```

```rust
// ui/pages/index.lynrs
pub fn Index() -> Node {
    let mut email = state("");
    let mut message = state("");
    return (
        <form onSubmit={|e| {
            e.prevent_default();
            message = match send_welcome(email, "Ann") { Ok(_) => "Look in your mail", Err(e) => e };
        }}>
            <input value={email} onInput={|e| email = e.target.value} />
            <button>Sign up</button>
            <p>{message}</p>
        </form>
    );
}
```

Mail programs don't run scripts and drop most stylesheets: write styles inline, and full addresses in links. A component for a mail has no state.

## Without waiting

```rust
// in setup()
use lyn::mail::{Mailer, Message};

s.open_db()?;
let queue = s.open_queue()?;
let mailer = Mailer::log_to("storage/mail.log").with_queue(&queue);
mailer.send_later(&Message::new("shop@example.com", "ann@example.com", "Your order").text("On its way"))?;
```

`send` waits until the server has taken the message; `send_later` makes a [job](queue-and-schedule.md) of it, which is tried five times. The message is in the database until it is sent, and is emptied then.

## The message

| | |
| --- | --- |
| `Message::new(from, to, subject)` | An address is `ann@example.com` or `Ann <ann@example.com>` |
| `.node(&component)`, `.html("<p>...</p>")`, `.text("...")` | The body. With HTML and text, the reader's mail program shows one of them |
| `.attach("order.pdf", "application/pdf", bytes)` | A file |
| `mail.to`, `mail.cc`, `mail.bcc` | Lists of more addresses: `mail.cc.push("...".into())` |
| `mail.reply_to = Some("...".into())` | |

- One address in each text, with ASCII letters only. A line break in an address or the subject is an error, so what a visitor types can't add headers.
- Names, subjects and bodies can have any letters.

## Where mail goes

| | |
| --- | --- |
| `Mailer::log_to("storage/mail.log")` | Adds it to a file, which only the app's user can read. Bodies are in base64 there |
| `Mailer::smtp(host, port, user, password, require_tls)` | A [mail server](#smtp) |
| `Mailer::resend(key)`, `Mailer::postmark(token)`, `Mailer::mailgun(domain, key)` | These services, over HTTPS |
| `Mailer::fake()` | A list, for [tests](testing.md#mail) |
| `Mailer::http_api(provider, key, endpoint, OutboundClient::new())` | The same services at another address, such as Mailgun in Europe. It must be `https://`, or on this computer |

### SMTP

```rust
// in setup()
use lyn::mail::Mailer;

let user = s.env.get("MAIL_USER");
let password = s.env.get("MAIL_PASSWORD");
let usual = Mailer::smtp("mail.example.com", 587, user.clone(), password.clone(), true);  // STARTTLS
let at_once = Mailer::smtp("mail.example.com", 465, user, password, true);               // TLS from the first byte
let here = Mailer::smtp("127.0.0.1", 25, None, None, false);                             // Postfix on this computer
```

Port 465, or a host written as `smtps://mail.example.com`, starts with TLS; others switch to it with `STARTTLS`. The certificate is checked as for [HTTPS](endpoints.md#calling-other-services).

| | |
| --- | --- |
| `require_tls: true` | No TLS, no mail |
| `require_tls: false` | Uses TLS when the server offers it, and then checks it just the same. Without a password, mail for a server without TLS goes in the open |
| A user and password | Never leave this computer without TLS, whatever `require_tls` says |

## Looking at mail

While you develop, [Studio](studio.md#activity) shows the last 50 mails as they went out, whatever they were sent with: to whom, the headers, the text, and the HTML as a mail program shows it. One that wasn't sent is there with the reason. Mail of
`Mailer::fake()` isn't.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `SMTP connect failed: Connection refused` | No mail server on that port |
| `... refusing plaintext AUTH/downgrade` | The server offers no `STARTTLS` on that port. Try 587 or 465 |
| `Unexpected SMTP reply (expected 250): 550 ...` | The server doesn't accept that address, or not from you |
| `Invalid recipient address 'ann'` | There must be an `@`, and only one address in each text |
