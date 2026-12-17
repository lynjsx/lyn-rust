# Mail

Write a mail as a component, and send it with a `Mailer` that you make once, in the [setup file](getting-started.md#the-setup-file):

```rust
// setup.rs
use std::sync::OnceLock;
use lyn::mail::Mailer;
use lyn::Setup;

static MAILER: OnceLock<Mailer> = OnceLock::new();

pub fn mailer() -> &'static Mailer {
    MAILER.get().expect("setup() makes the mailer")
}

pub fn setup(s: &mut Setup) -> Result<(), String> {
    let _ = MAILER.set(if s.production {
        Mailer::smtp("127.0.0.1", 25, None, None, false)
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

`send` waits until the server has taken the message. Do it in a [job](queue-and-schedule.md) when the visitor shouldn't wait.

## The message

| | |
| --- | --- |
| `Message::new(from, to, subject)` | Addresses alone: `ann@example.com`, not `Ann <ann@example.com>`, which SMTP servers refuse |
| `.node(&component)`, `.html("<p>...</p>")`, `.text("...")` | The body |
| `.attach("order.pdf", "application/pdf", bytes)` | A file |
| `mail.to`, `mail.cc`, `mail.bcc` | Lists of more addresses: `mail.cc.push("...".into())` |
| `mail.reply_to = Some("...".into())` | |

- Give either an HTML or a text body. With both, mail programs show one under the other.
- A line break in an address or the subject is an error, so what a visitor types can't add headers.
- Letters outside ASCII in the subject are sent as they are, which some servers refuse. Bodies can have any.

## Where mail goes

| | |
| --- | --- |
| `Mailer::log_to("storage/mail.log")` | Adds it to a file, which only the app's user can read. Bodies are in base64 there |
| `Mailer::smtp(host, port, user, password, require_tls)` | A mail server, **without encryption** |
| `Mailer::fake()` | A list, for [tests](testing.md#mail) |
| `Mailer::http_api(provider, key, endpoint, OutboundClient::new())` | Resend, Postmark or Mailgun, but only [through a proxy](#mail-services) |

### SMTP

There is no TLS in this version. `Mailer::smtp` therefore refuses a user name for another machine, and `require_tls: true` for every machine:
`SMTP STARTTLS/SMTPS certificate verification required; refusing plaintext AUTH/downgrade (H-28)`.

So hand mail to a mail server on the same machine, which takes it without a password and sends it on over TLS. Postfix, set up with your provider as its `relayhost`, does
that. It also adds the `Date` and `Message-ID` headers that Lyn leaves out, if you set `always_add_missing_headers = yes`, and breaks up
the single long line that a body is sent as.

### Mail services

The HTTP interfaces of Resend, Postmark and Mailgun need HTTPS, which the [client](endpoints.md#calling-other-services) can't speak. With a local proxy that does, give its address as
`endpoint`. Only sender, recipients, subject and bodies are sent; `cc`, `bcc`, `reply_to` and files are left out. An SMTP relay is the better way for now.

## Common mistakes

| What you see | Cause |
| --- | --- |
| `SMTP connect failed: Connection refused` | No mail server on that port |
| `Unexpected SMTP reply (expected 250): 501 ...` | An address with a name in it, or one the server doesn't accept |
| `Invalid recipient address 'ann'` | There must be an `@` |
