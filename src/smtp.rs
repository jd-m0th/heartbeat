//! SMTP outgoing-mail support for Heartbeat.
//!
//! Ported (SMTP-only) from the previous heartbeat prototype that lived under
//! `/home/josedz/goose/heartbeat` and stored BOTH IMAP (receiving) and SMTP
//! (sending) credentials. This project only needs the sending side: to notify
//! by email when a scheduled task completes, IMAP is not required.
//!
//! # The "secrets" pattern (encrypted at rest)
//!
//! Passwords are kept OUT of `SmtpConfig` and out of the plaintext config
//! file. At rest they live in `config/smtp_secrets.enc`, encrypted with
//! AES-256-GCM under a random 256-bit master key stored in
//! `config/smtp_master.key` (generated on first use, file mode 0600, never
//! logged). The config id is used as AAD, so a sealed password cannot be
//! moved between accounts:
//!
//!   * `config/smtp_configs.json` stays secret-free (mode 0600),
//!   * passwords are never logged and never included in error messages,
//!   * never returned by any HTTP endpoint (list responses only expose a
//!     boolean `has_password` flag),
//!   * passed to the wire only base64-encoded inside the SMTP `AUTH LOGIN`
//!     exchange.
//!
//! Consequence: saved accounts AND their passwords survive restarts, so
//! scheduled/automated sends (e.g. the heartbeat notification hook) work
//! unattended. Threat model: this protects the password at rest (backups,
//! file copies, disk reads) but NOT against an attacker who can read the
//! whole config directory as the same user — set `HEARTBEAT_SMTP_KEY_FILE`
//! to keep the master key in a separate location if needed.
//!
//! # Future hook
//!
//! `send_smtp_email()` is the reusable entry point for the planned feature
//! "send an email with a stored credential after a scheduled task completes":
//! the schedulers (`execute_schedule` / `schedule_scheduler_loop` in
//! `main.rs`) can call it with the config id + secret of a stored account.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use aes_gcm::{aead::{Aead, KeyInit}, Aes256Gcm, Nonce};

/// An SMTP outgoing-mail server configuration.
///
/// Configs are only stored after a successful connect + EHLO + (optional)
/// STARTTLS + AUTH LOGIN verification (see `verify_smtp_connection`). The
/// password is deliberately **not** part of this struct: it lives in
/// `SmtpStore::secrets`, is never serialized, never logged and never returned
/// by any HTTP endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmtpConfig {
    pub id: String,
    pub label: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub tls: bool,
    pub status: String,
    pub server_greeting: String,
    pub verified_at: u64,
    pub created_at: u64,
}

/// Store for SMTP configs (persisted, secret-free) plus their passwords
/// (persisted AES-256-GCM-encrypted next to the config file; see module
/// docs). Wrap in a `Mutex` and share via actix `web::Data`.
pub struct SmtpStore {
    configs: Vec<SmtpConfig>,
    /// id -> password. Decrypted at load time, encrypted on every change.
    secrets: HashMap<String, String>,
    /// Where the secret-free config metadata is persisted.
    path: PathBuf,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn now_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

/// Validate an SMTP config id coming from a URL path: must be `smtp_` followed
/// by 1..=30 digits (ids are generated from epoch nanos). Rejects anything
/// else before it is used for lookups.
pub fn valid_smtp_id(id: &str) -> bool {
    let rest = match id.strip_prefix("smtp_") {
        Some(r) => r,
        None => return false,
    };
    !rest.is_empty() && rest.len() <= 30 && rest.chars().all(|c| c.is_ascii_digit())
}

/// Validate SMTP configuration fields before any network activity.
///
/// Rejects empty labels/hosts/usernames/passwords, hostnames containing
/// whitespace or control characters, and out-of-range ports. Runs before
/// verification so malformed input never reaches the network.
pub fn validate_smtp_input(
    label: &str,
    host: &str,
    port: u16,
    username: &str,
    password: &str,
) -> Result<(), String> {
    if label.trim().is_empty() {
        return Err("label must not be empty".to_string());
    }
    if host.trim().is_empty() || host.len() > 253 {
        return Err("host must be a non-empty hostname or IP (max 253 chars)".to_string());
    }
    if host.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("host must not contain whitespace or control characters".to_string());
    }
    if port == 0 {
        return Err("port must be between 1 and 65535".to_string());
    }
    if label.len() > 100 {
        return Err("label too long (max 100 chars)".to_string());
    }
    if username.trim().is_empty() {
        return Err("username must not be empty".to_string());
    }
    // Audit 2026-12-14 (F1): the username reaches the SMTP wire twice — as
    // `MAIL FROM:<username>` and as the raw `From:` header — so CR/LF or
    // angle brackets there would allow SMTP command / header injection.
    // (AUTH LOGIN is safe: the credentials are base64-encoded on the wire.)
    if username.len() > 254 {
        return Err("username too long (max 254 chars)".to_string());
    }
    if username.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | '"' | '\'' | '\\' | ';' | ',')) {
        return Err("username must not contain whitespace, control characters or < > \" ' \\ ; ,".to_string());
    }
    if password.is_empty() {
        return Err("password must not be empty".to_string());
    }
    if password.len() > 512 {
        return Err("password too long (max 512 chars)".to_string());
    }
    Ok(())
}

/// Validate a single recipient address before any network activity: non-empty,
/// reasonable length, must contain exactly one '@', and must not contain
/// whitespace, control characters or address-list separators (header/SMTP
/// injection guard).
pub fn validate_recipient(to: &str) -> Result<(), String> {
    if to.trim().is_empty() {
        return Err("recipient must not be empty".to_string());
    }
    if to.len() > 254 {
        return Err("recipient too long (max 254 chars)".to_string());
    }
    if to.matches('@').count() != 1 {
        return Err("recipient must be a single address containing one '@'".to_string());
    }
    if to.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ',' | ';' | '<' | '>')) {
        return Err("recipient must not contain whitespace, control characters or separators".to_string());
    }
    Ok(())
}

/// Validate a recipient LIST (comma- or semicolon-separated). Returns the
/// normalized addresses (trimmed, order preserved, deduplicated
/// case-insensitively). Every element must pass `validate_recipient`, so the
/// result is injection-safe for one RCPT TO per address. Max 20 recipients.
pub fn validate_recipient_list(raw: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.split([',', ';']) {
        let a = part.trim();
        if a.is_empty() {
            continue;
        }
        validate_recipient(a).map_err(|e| format!("destinatario '{}': {}", a, e))?;
        if !out.iter().any(|x| x.eq_ignore_ascii_case(a)) {
            out.push(a.to_string());
        }
    }
    if out.is_empty() {
        return Err("recipient list must not be empty".to_string());
    }
    if out.len() > 20 {
        return Err("too many recipients (max 20)".to_string());
    }
    Ok(out)
}

/// A saved contact from the address book (config/contacts.json): a friendly
/// name plus one email address. Stored unencrypted next to the SMTP configs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Contact {
    pub name: String,
    pub email: String,
}

/// Validate + normalize one contact: name 1..=100 chars (control chars
/// stripped, trimmed), email passes `validate_recipient` (trimmed).
pub fn validate_contact(name: &str, email: &str) -> Result<Contact, String> {
    let name_clean: String = name.chars().filter(|c| !c.is_control()).take(101).collect();
    if name_clean.trim().is_empty() {
        return Err("el nombre del contacto no puede estar vacío".to_string());
    }
    if name_clean.chars().count() > 100 {
        return Err("nombre de contacto demasiado largo (máx 100 chars)".to_string());
    }
    let email = email.trim();
    validate_recipient(email).map_err(|e| format!("email: {}", e))?;
    Ok(Contact {
        name: name_clean.trim().to_string(),
        email: email.to_string(),
    })
}

/// Minimal standard base64 encoder (used only for SMTP AUTH LOGIN wire
/// encoding; keeps the dependency list unchanged).
fn b64_encode(input: &[u8]) -> String {
    const CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CHARS[(n >> 18) as usize & 63] as char);
        out.push(CHARS[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(CHARS[(n >> 6) as usize & 63] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(CHARS[n as usize & 63] as char);
        } else {
            out.push('=');
        }
    }
    out
}

/// An SMTP connection: plain TCP or upgraded to TLS via STARTTLS.
enum SmtpStream {
    Plain(TcpStream),
    Tls(native_tls::TlsStream<TcpStream>),
}

impl Read for SmtpStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            SmtpStream::Plain(s) => s.read(buf),
            SmtpStream::Tls(s) => s.read(buf),
        }
    }
}

impl Write for SmtpStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            SmtpStream::Plain(s) => s.write(buf),
            SmtpStream::Tls(s) => s.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            SmtpStream::Plain(s) => s.flush(),
            SmtpStream::Tls(s) => s.flush(),
        }
    }
}

/// Read one CRLF-terminated line from the server and assert its reply code.
/// Capped at 1 KiB so a hostile server cannot make us buffer without bound.
fn smtp_expect_line<S: Read>(stream: &mut S, code: u16, what: &str) -> Result<String, String> {
    // RFC 5321 §4.2: a reply may span several lines. Lines starting with
    // "<code>-" are continuations; only "<code><space>" (or the bare code at
    // end of line) terminates the reply. Continuation lines MUST be consumed
    // here: real servers advertise extensions across multiple "250-" lines
    // after EHLO, and a leftover line used to surface as the (wrong) answer
    // to the *next* command, e.g. "replied unexpectedly to STARTTLS:
    // 250-8BITMIME".
    for _ in 0..100 {
        let line = read_smtp_reply_line(stream, what)?;
        if line.get(..3).and_then(|c| c.parse::<u16>().ok()) != Some(code) {
            return Err(format!("SMTP server replied unexpectedly to {}: {}", what, line));
        }
        match line.as_bytes().get(3) {
            Some(b'-') => continue, // continuation line; keep reading
            Some(b' ') | None => return Ok(line),
            Some(_) => {
                return Err(format!("malformed SMTP {} reply line: {}", what, line));
            }
        }
    }
    Err(format!("SMTP {} reply had too many continuation lines", what))
}

/// Read one CRLF-terminated reply line from the server.
/// Capped at 1 KiB so a hostile server cannot make us buffer without bound.
fn read_smtp_reply_line<S: Read>(stream: &mut S, what: &str) -> Result<String, String> {
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(format!("connection closed while waiting for SMTP {} response", what))
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if byte[0] != b'\r' {
                    line.push(byte[0]);
                    if line.len() > 1024 {
                        return Err(format!("SMTP {} response line too long", what));
                    }
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("failed to read SMTP {} response: {}", what, e)),
        }
    }
    Ok(String::from_utf8_lossy(&line).trim().to_string())
}

/// Write one SMTP command line and assert the server's reply code.
fn smtp_send_expect<S: Read + Write>(stream: &mut S, command: &str, code: u16, what: &str) -> Result<String, String> {
    stream
        .write_all(command.as_bytes())
        .and_then(|_| stream.write_all(b"\r\n"))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("failed to send SMTP {}: {}", what, e))?;
    smtp_expect_line(stream, code, what)
}

/// Sends `QUIT` best-effort and ignores any I/O errors.
fn smtp_quit<S: Write>(stream: &mut S) {
    let _ = stream.write_all(b"QUIT\r\n").and_then(|_| stream.flush());
}

/// Runs the AUTH LOGIN challenge/response exchange. The username and password
/// are base64-encoded for the wire; they are never logged and never included
/// in error messages.
fn smtp_auth<S: Read + Write>(stream: &mut S, username: &str, password: &str) -> Result<(), String> {
    smtp_send_expect(stream, "AUTH LOGIN", 334, "AUTH challenge")?;
    smtp_send_expect(stream, &b64_encode(username.as_bytes()), 334, "AUTH username challenge")?;
    smtp_send_expect(stream, &b64_encode(password.as_bytes()), 235, "authentication")?;
    Ok(())
}

/// Connect, greet, EHLO, (optional STARTTLS upgrade) and AUTH LOGIN.
///
/// Returns the server greeting line plus the authenticated stream. The
/// password is only ever passed to the SMTP `AUTH LOGIN` command
/// (base64-encoded): it is never logged and never included in error messages.
/// All I/O is bounded by a 10 s timeout so a dead address cannot hang the
/// caller.
fn smtp_connect(
    host: &str,
    port: u16,
    tls: bool,
    username: &str,
    password: &str,
) -> Result<(String, SmtpStream), String> {
    let timeout = Duration::from_secs(10);

    // Resolve first, then try each address in turn (IPv4/IPv6 friendly).
    use std::net::ToSocketAddrs as _;
    let addrs: Vec<std::net::SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("could not resolve '{}': {}", host, e))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("no address found for '{}'", host));
    }
    let mut tcp = None;
    let mut last_err = String::new();
    for addr in &addrs {
        match TcpStream::connect_timeout(addr, timeout) {
            Ok(s) => {
                tcp = Some(s);
                break;
            }
            Err(e) => last_err = e.to_string(),
        }
    }
    let mut tcp = tcp.ok_or_else(|| format!("TCP connection to {}:{} failed: {}", host, port, last_err))?;
    tcp.set_read_timeout(Some(timeout)).map_err(|e| format!("failed to set read timeout: {}", e))?;
    tcp.set_write_timeout(Some(timeout)).map_err(|e| format!("failed to set write timeout: {}", e))?;

    // 1. Server greeting, expected code 220.
    let greeting = smtp_expect_line(&mut tcp, 220, "greeting")?;

    // 2. EHLO; expect 250.
    smtp_send_expect(&mut tcp, "EHLO heartbeat", 250, "EHLO")?;

    // 3. If TLS is requested, upgrade via STARTTLS and re-EHLO on the
    //    secure stream (servers require this before AUTH); AUTH on whichever
    //    stream applies.
    if tls {
        smtp_send_expect(&mut tcp, "STARTTLS", 220, "STARTTLS")?;
        let connector = native_tls::TlsConnector::builder()
            .build()
            .map_err(|e| format!("TLS setup failed: {}", e))?;
        let mut stream = SmtpStream::Tls(
            connector
                .connect(host, tcp)
                .map_err(|e| format!("TLS handshake with {} failed: {}", host, e))?,
        );
        smtp_send_expect(&mut stream, "EHLO heartbeat", 250, "EHLO (post-TLS)")?;
        smtp_auth(&mut stream, username, password)?;
        Ok((greeting, stream))
    } else {
        // 4. AUTH LOGIN on a plain connection (UI defaults to TLS on).
        smtp_auth(&mut tcp, username, password)?;
        Ok((greeting, SmtpStream::Plain(tcp)))
    }
}

/// Verify an SMTP account by connecting, greeting, EHLO, optional STARTTLS
/// upgrade and AUTH LOGIN — then QUIT without sending mail.
///
/// Returns the server greeting line on success.
pub fn verify_smtp_connection(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    tls: bool,
) -> Result<String, String> {
    let (greeting, mut stream) = smtp_connect(host, port, tls, username, password)?;
    smtp_quit(&mut stream);
    Ok(greeting)
}

/// Compute an RFC 5322 `Date` header value (UTC) from epoch seconds.
/// Uses the well-known civil-from-days algorithm (no external date crate).
fn rfc5322_now() -> String {
    let secs = now_secs() as i64;
    let days = secs.div_euclid(86_400);
    let tod = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    const WD: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"]; // 1970-01-01 was a Thursday
    // 1970-01-01 (epoch day 0) was a Thursday → WD[days % 7] directly.
    let wd_idx = ((days % 7) + 7) % 7;
    let wd = WD[wd_idx as usize];
    format!(
        "{wd}, {d:02} {m:} {y} {h:02}:{mi:02}:{s:02} +0000",
        wd = wd,
        d = d,
        m = month_name(m),
        y = y,
        h = tod / 3600,
        mi = (tod % 3600) / 60,
        s = tod % 60,
    )
}

fn month_name(m: u32) -> &'static str {
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
        .get(m.wrapping_sub(1) as usize)
        .copied()
        .unwrap_or("Jan")
}

/// Days-since-epoch -> (year, month, day). Howard Hinnant's algorithm.
fn civil_from_days(z_in: i64) -> (i64, u32, u32) {
    let z = z_in + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Strip CR/LF and other control characters from a subject (header injection
/// guard) and cap its length.
fn sanitize_subject(subject: &str) -> String {
    let cleaned: String = subject
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    cleaned.trim().to_string()
}

/// Build a plain-text RFC 5322 message (CRLF line endings, dot-stuffed body).
/// `from` is the account username; headers are sanitized against injection.
pub fn build_message(from: &str, to: &str, subject: &str, body: &str) -> String {
    let mut msg = String::new();
    // Defense in depth (audit F1): strip CR/LF from the From value even
    // though validate_smtp_input already rejects them, so a config loaded
    // from a hand-edited file cannot inject headers.
    let from_clean: String = from.chars().filter(|c| !c.is_control()).collect();
    msg.push_str(&format!("From: {}\r\n", from_clean.trim()));
    msg.push_str(&format!("To: {}\r\n", to));
    msg.push_str(&format!("Subject: {}\r\n", sanitize_subject(subject)));
    msg.push_str(&format!("Date: {}\r\n", rfc5322_now()));
    msg.push_str(&format!("Message-ID: <{}.heartbeat@localhost>\r\n", now_nanos()));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    msg.push_str("\r\n");

    // Normalize newlines, then dot-stuff lines that start with '.' (RFC 5321
    // 4.5.2) so the body cannot terminate DATA early.
    let normalized = body.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        if line.starts_with('.') {
            msg.push('.');
        }
        msg.push_str(line);
        msg.push_str("\r\n");
    }
    msg
}

/// Minimal base64 (RFC 4648) encoder — no external deps; used for the MIME
/// parts of multipart/alternative messages (the project has no base64 crate).
pub fn base64_encode(input: &[u8]) -> String {
    const CH: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CH[(n >> 18) as usize & 63] as char);
        out.push(CH[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { CH[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { CH[n as usize & 63] as char } else { '=' });
    }
    out
}

/// Minimal standard base64 decoder (RFC 4648). Used for attachment content
/// received from the local API (clients send it pre-encoded). Whitespace and
/// newlines are ignored; padding is optional.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    fn val(c: u8) -> Result<u32, String> {
        match c {
            b'A'..=b'Z' => Ok((c - b'A') as u32),
            b'a'..=b'z' => Ok((c - b'a') as u32 + 26),
            b'0'..=b'9' => Ok((c - b'0') as u32 + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err("invalid base64 character".to_string()),
        }
    }
    let bytes: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    let mut acc: u32 = 0;
    let mut nbits: u32 = 0;
    for &b in &bytes {
        if b == b'=' {
            break;
        }
        acc = (acc << 6) | val(b)?;
        nbits += 6;
        if nbits >= 8 {
            nbits -= 8;
            out.push((acc >> nbits) as u8);
        }
    }
    Ok(out)
}

/// base64 with RFC 2045 line wrapping (<=76 chars per line, CRLF endings).
fn b64_wrapped(encoded: &str) -> String {
    let mut out = String::new();
    for (i, ch) in encoded.chars().enumerate() {
        if i > 0 && i % 76 == 0 {
            out.push_str("\r\n");
        }
        out.push(ch);
    }
    out.push_str("\r\n");
    out
}

/// Build a multipart/alternative RFC 5322 message: plain-text fallback plus
/// an HTML part. Both parts are base64-encoded (no line can ever start with
/// '.', so DATA-termination ambiguity disappears; the encoder is dependency
/// free). Header injection guard identical to `build_message`.
pub fn build_multipart_message(
    from: &str,
    to: &str,
    subject: &str,
    text_body: &str,
    html_body: &str,
) -> String {
    let boundary = format!("--heartbeat_alt_{}", now_nanos());
    let from_clean: String = from.chars().filter(|c| !c.is_control()).collect();
    let mut msg = String::new();
    msg.push_str(&format!("From: {}\r\n", from_clean.trim()));
    msg.push_str(&format!("To: {}\r\n", to));
    msg.push_str(&format!("Subject: {}\r\n", sanitize_subject(subject)));
    msg.push_str(&format!("Date: {}\r\n", rfc5322_now()));
    msg.push_str(&format!("Message-ID: <{}.heartbeat@localhost>\r\n", now_nanos()));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str(&format!("Content-Type: multipart/alternative; boundary=\"{}\"\r\n", boundary));
    msg.push_str("\r\n");
    for (ctype, content) in [("text/plain", text_body), ("text/html", html_body)] {
        msg.push_str(&format!("--{}\r\n", boundary));
        msg.push_str(&format!("Content-Type: {}; charset=utf-8\r\n", ctype));
        msg.push_str("Content-Transfer-Encoding: base64\r\n");
        msg.push_str("\r\n");
        msg.push_str(&b64_wrapped(&base64_encode(content.as_bytes())));
    }
    msg.push_str(&format!("--{}--\r\n", boundary));
    msg
}

/// Build a multipart/mixed RFC 5322 message: plain-text body plus file
/// attachments, each base64-encoded with RFC 2045 line wrapping. Used by
/// /api/smtp/send when `attachments` is present.
pub fn build_mixed_message(
    from: &str,
    to: &str,
    subject: &str,
    text_body: &str,
    attachments: &[(String, Vec<u8>)],
) -> String {
    let boundary = format!("--heartbeat_mixed_{}", now_nanos());
    let from_clean: String = from.chars().filter(|c| !c.is_control()).collect();
    let mut msg = String::new();
    msg.push_str(&format!("From: {}\r\n", from_clean.trim()));
    msg.push_str(&format!("To: {}\r\n", to));
    msg.push_str(&format!("Subject: {}\r\n", sanitize_subject(subject)));
    msg.push_str(&format!("Date: {}\r\n", rfc5322_now()));
    msg.push_str(&format!("Message-ID: <{}.heartbeat@localhost>\r\n", now_nanos()));
    msg.push_str("MIME-Version: 1.0\r\n");
    msg.push_str(&format!("Content-Type: multipart/mixed; boundary=\"{}\"\r\n", boundary));
    msg.push_str("\r\n");
    msg.push_str(&format!("--{}\r\n", boundary));
    msg.push_str("Content-Type: text/plain; charset=utf-8\r\n");
    msg.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
    msg.push_str(&b64_wrapped(&base64_encode(text_body.as_bytes())));
    for (filename, data) in attachments {
        // Keep only the basename and strip quotes/control chars/path seps.
        let safe: String = filename
            .chars()
            .rev()
            .take_while(|c| *c != '/' && *c != '\\')
            .collect::<String>()
            .chars()
            .rev()
            .filter(|c| *c != '"' && !c.is_control())
            .collect();
        msg.push_str(&format!("--{}\r\n", boundary));
        msg.push_str(&format!("Content-Type: application/octet-stream; name=\"{}\"\r\n", safe));
        msg.push_str(&format!("Content-Disposition: attachment; filename=\"{}\"\r\n", safe));
        msg.push_str("Content-Transfer-Encoding: base64\r\n\r\n");
        msg.push_str(&b64_wrapped(&base64_encode(data)));
    }
    msg.push_str(&format!("--{}--\r\n", boundary));
    msg
}

/// Send one plain-text email using the given SMTP credentials.
///
/// This is the reusable entry point for the planned "notify by email when a
/// scheduled task completes" feature: callers pass the host/port/username/
/// password/tls of a stored account (password from `SmtpStore::secret`) plus
/// the message fields. Returns the server's acceptance response on success.
// Cada parámetro es un campo distinto de la conexión/mensaje; agruparlos en
// un struct no aportaría claridad a un único punto de llamada.
#[allow(clippy::too_many_arguments)]
pub fn send_smtp_email(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    tls: bool,
    to: &str,
    subject: &str,
    body: &str,
    html: Option<&str>,
) -> Result<String, String> {
    send_smtp_email_with(host, port, username, password, tls, to, subject, body, html, &[])
}

/// Same as `send_smtp_email` plus optional file attachments (name + raw
/// bytes). With attachments the message is multipart/mixed.
#[allow(clippy::too_many_arguments)]
pub fn send_smtp_email_with(
    host: &str,
    port: u16,
    username: &str,
    password: &str,
    tls: bool,
    to: &str,
    subject: &str,
    body: &str,
    html: Option<&str>,
    attachments: &[(String, Vec<u8>)],
) -> Result<String, String> {
    // `to` is either a single address or a comma/semicolon-separated list;
    // every element is re-validated here so a hand-edited task file cannot
    // inject via RCPT TO even though callers already validated.
    let recipients: Vec<String> = if to.contains(',') || to.contains(';') {
        validate_recipient_list(to)?
    } else {
        validate_recipient(to)?;
        vec![to.to_string()]
    };
    let to_header = recipients.join(", ");

    let (_greeting, mut stream) = smtp_connect(host, port, tls, username, password)?;

    smtp_send_expect(&mut stream, &format!("MAIL FROM:<{}>", username), 250, "MAIL FROM")?;
    for rcpt in &recipients {
        smtp_send_expect(&mut stream, &format!("RCPT TO:<{}>", rcpt), 250, "RCPT TO")?;
    }
    let data_resp = smtp_send_expect(&mut stream, "DATA", 354, "DATA")?;

    // Write the message raw (the server only replies once it sees the
    // terminating dot), then end DATA with a lone-dot line (RFC 5321 4.1.1).
    // With `html` present the message is multipart/alternative (text + HTML).
    let message = if !attachments.is_empty() {
        build_mixed_message(username, &to_header, subject, body, attachments)
    } else {
        match html {
            Some(h) if !h.is_empty() => build_multipart_message(username, &to_header, subject, body, h),
            _ => build_message(username, &to_header, subject, body),
        }
    };
    stream
        .write_all(message.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("failed to send SMTP message data: {}", e))?;
    smtp_send_expect(&mut stream, ".", 250, "end of data")?;

    smtp_quit(&mut stream);
    Ok(data_resp)
}

impl SmtpStore {
    /// Load the config metadata from `path` and decrypt the stored secrets
    /// from the neighbouring `smtp_secrets.enc`. A missing or corrupt file
    /// yields an empty store (the server must not fail to boot because of a
    /// bad email config); a missing/corrupt master key or secret file simply
    /// starts the store without passwords.
    pub fn load(path: PathBuf) -> Self {
        let configs = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<Vec<SmtpConfig>>(&s).ok())
            .unwrap_or_default();
        let mut store = SmtpStore {
            configs,
            secrets: HashMap::new(),
            path,
        };
        store.load_secrets();
        store
    }

    pub fn find(&self, id: &str) -> Option<&SmtpConfig> {
        self.configs.iter().find(|c| c.id == id)
    }

    /// List configs for the API: never includes passwords, only a boolean
    /// `has_password` flag per account.
    pub fn list_json(&self) -> serde_json::Value {
        let configs: Vec<serde_json::Value> = self
            .configs
            .iter()
            .map(|c| {
                let mut v = serde_json::to_value(c).unwrap_or_else(|_| serde_json::json!({}));
                if let Some(obj) = v.as_object_mut() {
                    obj.insert("has_password".to_string(), serde_json::json!(self.secrets.contains_key(&c.id)));
                }
                v
            })
            .collect();
        serde_json::json!({ "count": self.configs.len(), "configs": configs })
    }

    /// Store a config that was ALREADY verified by the caller. Persists the
    /// secret-free metadata and the password encrypted at rest.
    // Refleja campo a campo los datos de una cuenta SMTP verificados.
    #[allow(clippy::too_many_arguments)]
    pub fn add_verified_config(
        &mut self,
        label: String,
        host: String,
        port: u16,
        username: String,
        password: String,
        tls: bool,
        greeting: String,
    ) -> SmtpConfig {
        let id = format!("smtp_{}", now_nanos() % 1_000_000_000_000_000_000_000u128);
        let ts = now_secs();
        // Audit F5: the greeting comes from a REMOTE server and is persisted
        // + echoed by the API; strip control characters and cap its length.
        let greeting_clean: String = greeting
            .chars()
            .filter(|c| !c.is_control() || *c == ' ')
            .take(200)
            .collect();
        let config = SmtpConfig {
            id: id.clone(),
            label,
            host,
            port,
            username,
            tls,
            status: "verified".to_string(),
            server_greeting: greeting_clean,
            verified_at: ts,
            created_at: ts,
        };
        self.secrets.insert(id.clone(), password);
        self.configs.push(config.clone());
        let _ = self.persist();
        let _ = self.persist_secrets();
        config
    }

    /// Set (or replace) the password secret for an existing config and
    /// persist it encrypted. Returns false when the config id is unknown.
    pub fn set_secret(&mut self, id: &str, password: String) -> bool {
        if self.find(id).is_none() {
            return false;
        }
        self.secrets.insert(id.to_string(), password);
        let _ = self.persist_secrets();
        true
    }

    /// Delete a config and its secret. Returns false when unknown.
    pub fn delete_config(&mut self, id: &str) -> bool {
        let before = self.configs.len();
        self.configs.retain(|c| c.id != id);
        self.secrets.remove(id);
        if self.configs.len() != before {
            let _ = self.persist();
            let _ = self.persist_secrets();
            return true;
        }
        false
    }

    /// Borrow the secret for a config (None when never set, or when the
    /// encrypted secret file is missing/corrupt).
    pub fn secret(&self, id: &str) -> Option<&str> {
        self.secrets.get(id).map(|s| s.as_str())
    }

    /// Persist the secret-free config metadata with mode 0600 (owner-only,
    /// same policy as `config/api_token`). Atomic write via [`write_private_file`].
    fn persist(&self) -> Result<(), String> {
        let json = serde_json::to_string_pretty(&self.configs).map_err(|e| e.to_string())?;
        write_private_file(&self.path, json.as_bytes())
    }

    // ── Encrypted secret persistence (AES-256-GCM) ──────────────────────

    /// Directory that holds this store's files.
    fn dir(&self) -> PathBuf {
        self.path.parent().unwrap_or_else(|| std::path::Path::new(".")).to_path_buf()
    }

    /// Master key location: `$HEARTBEAT_SMTP_KEY_FILE` when set, otherwise
    /// `smtp_master.key` next to the config file.
    fn key_path(&self) -> PathBuf {
        match std::env::var("HEARTBEAT_SMTP_KEY_FILE") {
            Ok(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
            _ => self.dir().join("smtp_master.key"),
        }
    }

    /// Encrypted secrets blob: `smtp_secrets.enc` next to the config file.
    fn secrets_path(&self) -> PathBuf {
        self.dir().join("smtp_secrets.enc")
    }

    /// Decrypt every stored secret into memory. Never fails the boot: a
    /// missing/corrupt key file or blob simply leaves `secrets` empty (or
    /// partially filled — entries that fail GCM authentication are dropped).
    fn load_secrets(&mut self) {
        let raw = match std::fs::read_to_string(self.secrets_path()) {
            Ok(s) => s,
            Err(_) => return,
        };
        let parsed: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(_) => return,
        };
        let map = match parsed.get("secrets").and_then(|s| s.as_object()) {
            Some(m) => m,
            None => return,
        };
        let key = match load_master_key(&self.key_path()) {
            Some(k) => k,
            None => return,
        };
        for (id, blob) in map {
            if let Some(blob) = blob.as_str() {
                if let Some(pw) = open_secret(&key, id, blob) {
                    self.secrets.insert(id.clone(), pw);
                }
            }
        }
    }

    /// Re-encrypt and atomically write the whole secrets map. Creates the
    /// master key on first use.
    fn persist_secrets(&self) -> Result<(), String> {
        let key = get_or_create_master_key(&self.key_path())?;
        let mut map = serde_json::Map::new();
        for (id, pw) in &self.secrets {
            map.insert(id.clone(), serde_json::Value::String(seal_secret(&key, id, pw)?));
        }
        let json = serde_json::to_string_pretty(&serde_json::json!({
            "version": 1,
            "secrets": map,
        }))
        .map_err(|e| e.to_string())?;
        write_private_file(&self.secrets_path(), json.as_bytes())
    }
}

// ── Small crypto/file helpers for the encrypted secret store ────────────

/// Write `contents` to `path` atomically with mode 0600: tmp file next to
/// the target, chmod + fsync BEFORE the rename (audit F3 pattern).
fn write_private_file(path: &std::path::Path, contents: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = std::path::PathBuf::from(format!("{}.tmp", path.display()));
    {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|e| format!("could not write {}: {}", tmp.display(), e))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(contents)
            .and_then(|_| f.flush())
            .map_err(|e| format!("could not write {}: {}", tmp.display(), e))?;
        let _ = f.sync_all();
    }
    std::fs::rename(&tmp, path)
        .map_err(|e| format!("could not replace {}: {}", path.display(), e))?;
    Ok(())
}

/// Read the 32-byte master key (hex-encoded) from `path`, if present and valid.
fn load_master_key(path: &std::path::Path) -> Option<[u8; 32]> {
    let s = std::fs::read_to_string(path).ok()?;
    let bytes = hex_decode(s.trim())?;
    if bytes.len() != 32 {
        return None;
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes);
    Some(key)
}

/// Load the master key, generating and storing it (mode 0600) on first use.
/// A present-but-corrupt key file is an ERROR (never silently replaced):
/// overwriting it would make every stored secret undecryptable.
fn get_or_create_master_key(path: &std::path::Path) -> Result<[u8; 32], String> {
    if path.exists() {
        return load_master_key(path)
            .ok_or_else(|| format!("corrupt master key at {} (expected 64 hex chars)", path.display()));
    }
    let mut key = [0u8; 32];
    getrandom::fill(&mut key).map_err(|e| format!("getrandom failed: {}", e))?;
    write_private_file(path, format!("{}\n", hex_encode(&key)).as_bytes())?;
    Ok(key)
}

/// Seal `plaintext` for `aad` (the config id): AES-256-GCM with a fresh
/// random 12-byte nonce; returns base64(nonce || ciphertext || tag).
fn seal_secret(key: &[u8; 32], aad: &str, plaintext: &str) -> Result<String, String> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|e| format!("aes-gcm init: {}", e))?;
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|e| format!("getrandom failed: {}", e))?;
    let nonce_gcm = Nonce::try_from(&nonce[..]).map_err(|e| format!("nonce inválido: {}", e))?;
    let ct = cipher
        .encrypt(
            &nonce_gcm,
            aes_gcm::aead::Payload { msg: plaintext.as_bytes(), aad: aad.as_bytes() },
        )
        .map_err(|e| format!("seal failed: {}", e))?;
    let mut blob = nonce.to_vec();
    blob.extend_from_slice(&ct);
    Ok(b64_encode(&blob))
}

/// Open a sealed secret; None on any failure (bad base64, wrong key, tampered
/// blob, wrong AAD). GCM authentication covers both integrity and binding.
fn open_secret(key: &[u8; 32], aad: &str, sealed: &str) -> Option<String> {
    let blob = b64_decode(sealed)?;
    if blob.len() < 12 + 16 {
        return None; // nonce + GCM tag minimum
    }
    let (nonce, ct) = blob.split_at(12);
    let cipher = Aes256Gcm::new_from_slice(key).ok()?;
    let nonce_gcm = Nonce::try_from(nonce).ok()?;
    let pt = cipher
        .decrypt(
            &nonce_gcm,
            aes_gcm::aead::Payload { msg: ct, aad: aad.as_bytes() },
        )
        .ok()?;
    String::from_utf8(pt).ok()
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from(b"0123456789abcdef"[(b >> 4) as usize]));
        s.push(char::from(b"0123456789abcdef"[(b & 15) as usize]));
    }
    s
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || !s.len().is_multiple_of(2) {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
    }
    Some(out)
}

/// Minimal standard base64 decoder (inverse of [`b64_encode`], used for the
/// encrypted secret store; padding is tolerated/ignored).
fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0u32;
    for &b in input.as_bytes() {
        if b == b'=' || b == b'\n' || b == b'\r' {
            break;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn test_b64_encode_matches_known_vectors() {
        // Same helper feeds AUTH LOGIN; pin it to RFC 4648 vectors.
        assert_eq!(b64_encode(b""), "");
        assert_eq!(b64_encode(b"user"), "dXNlcg==");
        assert_eq!(b64_encode(b"sup3cr3t"), "c3VwM2NyM3Q=");
        assert_eq!(b64_encode(b"many"), "bWFueQ==");
    }

    #[test]
    fn test_validate_smtp_input_rejects_bad_fields() {
        assert!(validate_smtp_input("work", "smtp.gmail.com", 587, "me@gmail.com", "pw").is_ok());
        assert!(validate_smtp_input("", "smtp.gmail.com", 587, "u", "p").is_err());
        assert!(validate_smtp_input("l", "", 587, "u", "p").is_err());
        assert!(validate_smtp_input("l", "sm tp.gmail.com", 587, "u", "p").is_err());
        assert!(validate_smtp_input("l", "smtp.gmail.com", 0, "u", "p").is_err());
        assert!(validate_smtp_input("l", "smtp.gmail.com", 587, "", "p").is_err());
        assert!(validate_smtp_input("l", "smtp.gmail.com", 587, "u", "").is_err());
    }

    #[test]
    fn test_validate_smtp_input_rejects_username_injection() {
        // Audit 2026-12-14 (F1): the username reaches `MAIL FROM:<...>` and
        // the raw `From:` header, so CR/LF and angle brackets must be
        // rejected at validation time (live probe showed command injection).
        assert!(validate_smtp_input("l", "h.example", 587, "victim\r\nRCPT TO:<a@b.c>\r\nDATA\r\nx\r\n.", "p").is_err());
        assert!(validate_smtp_input("l", "h.example", 587, "me user", "p").is_err());
        assert!(validate_smtp_input("l", "h.example", 587, "a<b>c", "p").is_err());
        assert!(validate_smtp_input("l", "h.example", 587, "a,b", "p").is_err());
        // Valid email-like usernames still pass.
        assert!(validate_smtp_input("l", "h.example", 587, "me@gmail.com", "p").is_ok());
        // Length caps (label 100, username 254, password 512).
        assert!(validate_smtp_input(&"x".repeat(101), "h.example", 587, "u", "p").is_err());
        assert!(validate_smtp_input("l", "h.example", 587, &"u".repeat(255), "p").is_err());
        assert!(validate_smtp_input("l", "h.example", 587, "u", &"p".repeat(513)).is_err());
    }

    #[test]
    fn test_from_header_injection_defense() {
        // Defense in depth: even a hand-edited config file with CRLFs in the
        // username must not inject extra headers into the built message.
        let msg = build_message("victim\r\nX-Injected: yes", "a@b.c", "s", "b");
        assert!(!msg.contains("\r\nX-Injected"), "injected header escaped: {}", msg);
        assert!(msg.starts_with("From: victimX-Injected: yes\r\n"));
    }

    #[test]
    fn test_validate_recipient_rejects_injection_and_lists() {
        assert!(validate_recipient("user@example.com").is_ok());
        assert!(validate_recipient("").is_err());
        assert!(validate_recipient("two@@example.com").is_err());
        assert!(validate_recipient("a@b.c, d@e.f").is_err());
        assert!(validate_recipient("a@b.c\nX-Injected: yes").is_err());
        assert!(validate_recipient("a b@c.com").is_err());
    }

    #[test]
    fn test_valid_smtp_id() {
        assert!(valid_smtp_id("smtp_123456789"));
        assert!(!valid_smtp_id("subtitle_abcdefghijk"));
        assert!(!valid_smtp_id("smtp_"));
        assert!(!valid_smtp_id("smtp_12ab"));
        assert!(!valid_smtp_id(""));
    }

    #[test]
    fn test_base64_encode_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"foobaz"), "Zm9vYmF6");
        assert_eq!(base64_encode(&[0xff, 0xfe, 0x00]), "//4A");
        assert_eq!(base64_encode("hola üñí".as_bytes()), base64_encode("hola üñí".as_bytes()));
    }

    #[test]
    fn test_build_multipart_structure() {
        let msg = build_multipart_message("me@example.com", "you@example.org", "Asunto", "cuerpo plano", "<b>html</b>");
        assert!(msg.contains("Content-Type: multipart/alternative; boundary=\"--heartbeat_alt_"));
        assert!(msg.contains("Content-Type: text/plain; charset=utf-8"));
        assert!(msg.contains("Content-Type: text/html; charset=utf-8"));
        assert!(msg.contains("Content-Transfer-Encoding: base64"));
        // Las partes van en base64: el HTML crudo no aparece en claro.
        assert!(!msg.contains("<b>html</b>"));
        // Cierra con la boundary de cierre.
        assert!(msg.ends_with("--\r\n"));
        // Guard de inyección de cabeceras, igual que build_message: los CR/LF
        // se eliminan del From, así que no puede existir una línea de
        // cabecera inyectada (\r\n seguida de X-Injected).
        let msg2 = build_multipart_message("victim\r\nX-Injected: yes", "a@b.c", "s", "b", "h");
        assert!(!msg2.contains("\r\nX-Injected"));
    }

    #[test]
    fn test_build_message_headers_and_dot_stuffing() {
        let msg = build_message("me@example.com", "you@example.org", "Hi\r\nX-Injected: yes", "body\n.dotted line\nend");
        assert!(msg.contains("From: me@example.com\r\n"));
        assert!(msg.contains("To: you@example.org\r\n"));
        // CR/LF in the subject must be stripped (header injection guard).
        assert!(msg.contains("Subject: HiX-Injected: yes\r\n") || msg.contains("Subject: Hi"));
        assert!(!msg.contains("\nX-Injected"));
        // Body lines starting with '.' are dot-stuffed; CRLF endings.
        assert!(msg.contains("\r\nbody\r\n..dotted line\r\nend\r\n"));
        assert!(msg.starts_with("From: "));
    }

    #[test]
    fn test_civil_from_days_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29)); // leap day
    }

    #[test]
    fn test_multiline_smtp_reply_is_fully_consumed() {
        // Regression: real servers answer EHLO with several "250-"
        // continuation lines. They must all be consumed; otherwise a
        // leftover line becomes the wrong reply to the next command
        // (observed live: "replied unexpectedly to STARTTLS: 250-8BITMIME").
        let data: &[u8] = b"250-mail.example\r\n250-SIZE 36700160\r\n250-8BITMIME\r\n250 HELP\r\n";
        let mut s: Cursor<&[u8]> = Cursor::new(data);
        let reply = super::smtp_expect_line(&mut s, 250, "EHLO").unwrap();
        assert_eq!(reply, "250 HELP");
        assert_eq!(s.position(), data.len() as u64, "entire reply must be consumed");
    }

    #[test]
    fn test_multiline_smtp_reply_wrong_code_errors() {
        // A continuation line with a different code is an error, and a
        // mismatched first line fails immediately.
        let mut s: Cursor<&[u8]> = Cursor::new(b"250-a\r\n554-b\r\n");
        assert!(super::smtp_expect_line(&mut s, 250, "EHLO").is_err());
        let mut s2: Cursor<&[u8]> = Cursor::new(b"421 closing\r\n");
        assert!(super::smtp_expect_line(&mut s2, 250, "EHLO").is_err());
    }

    #[test]
    fn test_single_line_smtp_reply_bare_code_ok() {
        // "220" with no trailing text is a valid final line.
        let mut s: Cursor<&[u8]> = Cursor::new(b"220\r\n");
        assert_eq!(super::smtp_expect_line(&mut s, 220, "greeting").unwrap(), "220");
    }

    #[test]
    fn test_store_persistence_roundtrip_and_secrets_encrypted_at_rest() {
        let dir = std::env::temp_dir().join(format!("hb_smtp_test_{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("smtp_configs.json");

        let mut store = SmtpStore::load(path.clone());
        let cfg = store.add_verified_config(
            "work".into(), "smtp.example.com".into(), 587, "me@example.com".into(),
            "sup3cr3t".into(), true, "220 smtp.example.com ESMTP".into(),
        );
        assert!(store.secret(&cfg.id).is_some());

        // The plaintext config file must NOT contain the password.
        let on_disk = std::fs::read_to_string(&path).unwrap();
        assert!(!on_disk.contains("sup3cr3t"));
        assert!(on_disk.contains("smtp.example.com"));

        // The encrypted secret blob must NOT contain the password in plaintext.
        let enc = std::fs::read_to_string(dir.join("smtp_secrets.enc")).unwrap();
        assert!(!enc.contains("sup3cr3t"));

        // Master key: 64 hex chars, file mode 0600 (owner-only).
        let key_file = dir.join("smtp_master.key");
        assert_eq!(std::fs::read_to_string(&key_file).unwrap().trim().len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&key_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Simulate a restart: config AND password survive (decrypted on load).
        let reloaded = SmtpStore::load(path.clone());
        assert_eq!(reloaded.configs.len(), 1);
        assert_eq!(reloaded.configs[0].id, cfg.id);
        assert_eq!(reloaded.secret(&cfg.id), Some("sup3cr3t"));
        let listing = reloaded.list_json();
        assert_eq!(listing["configs"][0]["has_password"], serde_json::json!(true));

        // set_secret re-persists encrypted.
        let mut reloaded = reloaded;
        assert!(reloaded.set_secret(&cfg.id, "n3va-clave".into()));
        let mut reloaded_b = SmtpStore::load(path.clone());
        assert_eq!(reloaded_b.secret(&cfg.id), Some("n3va-clave"));

        // Delete removes config + sealed secret and persists.
        assert!(reloaded_b.delete_config(&cfg.id));
        assert!(!reloaded_b.delete_config(&cfg.id));
        let reloaded2 = SmtpStore::load(path);
        assert_eq!(reloaded2.configs.len(), 0);
        assert!(reloaded2.secret(&cfg.id).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_sealed_secret_is_bound_to_its_config_id() {
        // Swapping the sealed blobs between two accounts must fail GCM
        // authentication (the config id is the AAD): both secrets drop, the
        // configs themselves survive.
        let dir = std::env::temp_dir().join(format!("hb_smtp_aad_{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("smtp_configs.json");

        let mut store = SmtpStore::load(path.clone());
        let a = store.add_verified_config(
            "a".into(), "smtp.a.com".into(), 587, "a@a.com".into(),
            "pw-a".into(), true, "220 ok".into(),
        );
        let b = store.add_verified_config(
            "b".into(), "smtp.b.com".into(), 587, "b@b.com".into(),
            "pw-b".into(), true, "220 ok".into(),
        );
        assert_ne!(a.id, b.id);

        let sp = dir.join("smtp_secrets.enc");
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&sp).unwrap()).unwrap();
        let sa = v["secrets"][a.id.as_str()].as_str().unwrap().to_string();
        let sb = v["secrets"][b.id.as_str()].as_str().unwrap().to_string();
        v["secrets"][a.id.as_str()] = serde_json::json!(sb);
        v["secrets"][b.id.as_str()] = serde_json::json!(sa);
        std::fs::write(&sp, v.to_string()).unwrap();

        let re = SmtpStore::load(path);
        assert_eq!(re.configs.len(), 2);
        assert!(re.secret(&a.id).is_none());
        assert!(re.secret(&b.id).is_none());

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_tampered_secret_blob_is_dropped_without_losing_others() {
        let dir = std::env::temp_dir().join(format!("hb_smtp_tamper_{}", now_nanos()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("smtp_configs.json");

        let mut store = SmtpStore::load(path.clone());
        let a = store.add_verified_config(
            "a".into(), "smtp.a.com".into(), 587, "a@a.com".into(),
            "pw-a".into(), true, "220 ok".into(),
        );
        let b = store.add_verified_config(
            "b".into(), "smtp.b.com".into(), 587, "b@b.com".into(),
            "pw-b".into(), true, "220 ok".into(),
        );

        // Flip one character inside a's sealed blob (base64 body).
        let sp = dir.join("smtp_secrets.enc");
        let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&sp).unwrap()).unwrap();
        let mut sa: String = v["secrets"][a.id.as_str()].as_str().unwrap().to_string();
        let first = sa.remove(0);
        sa.insert(0, if first == 'A' { 'B' } else { 'A' });
        v["secrets"][a.id.as_str()] = serde_json::json!(sa);
        std::fs::write(&sp, v.to_string()).unwrap();

        let re = SmtpStore::load(path);
        assert!(re.secret(&a.id).is_none(), "tampered blob must not decrypt");
        assert_eq!(re.secret(&b.id), Some("pw-b"), "untouched blob must survive");

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn test_validate_recipient_list() {
        // Lista válida, con duplicado y separadores mixtos => normalizada.
        let ok = validate_recipient_list(" a@b.c ; d@e.f ,a@b.c").unwrap();
        assert_eq!(ok, vec!["a@b.c".to_string(), "d@e.f".to_string()]);
        // Vacía o con elementos inválidos => error (inyección, listas anidadas…).
        assert!(validate_recipient_list("").is_err());
        assert!(validate_recipient_list("  , ; ").is_err());
        assert!(validate_recipient_list("no-email").is_err());
        assert!(validate_recipient_list("a@b.c, <x@y.z>").is_err());
        assert!(validate_recipient_list("a@b.c\nX-Injected: yes").is_err());
        // Tope de 20 destinatarios.
        let twenty: Vec<String> = (0..20).map(|i| format!("u{}@x.dev", i)).collect();
        assert_eq!(validate_recipient_list(&twenty.join(",")).unwrap().len(), 20);
        let mut over = twenty.clone();
        over.push("u20@x.dev".to_string());
        assert!(validate_recipient_list(&over.join(",")).is_err());
    }

    #[test]
    fn test_validate_contact() {
        let c = validate_contact("  Mamá ", "  mama@ejemplo.com ").unwrap();
        assert_eq!(c, Contact { name: "Mamá".to_string(), email: "mama@ejemplo.com".to_string() });
        // Nombre vacío (o solo whitespace) => error; email inválido => error.
        assert!(validate_contact("", "a@b.c").is_err());
        assert!(validate_contact("   ", "a@b.c").is_err());
        assert!(validate_contact("x", "no-email").is_err());
        // Caracteres de control del nombre se eliminan, no rechazan.
        let c2 = validate_contact("a\u{0003}b", "a@b.c").unwrap();
        assert_eq!(c2.name, "ab");
        // Nombre > 100 chars => error.
        let long = "x".repeat(101);
        assert!(validate_contact(&long, "a@b.c").is_err());
    }
}
