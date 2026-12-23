//! Untrusted display text, before Markdown, clipping or viewport wrapping.
//!
//! Rendering must never change the value sent to a model, persisted in a
//! session or presented for permission. In particular do not hide executable
//! text on an approval screen. The display spelling is idempotent.
//!
//! Reference: fx v0.0.20, src/core/shared/{text_utils,url_reader}.zig.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fmt::Write;

use crate::trace::{field_at, Field, Line};

pub(super) const REDACTED: &str = "[redacted]";
const BAD_URL: &str = "[redacted URL]";

/// A label has no layout of its own. Prose keeps LF and tab for Markdown
/// (and its shaping joiners), never a bare CR or a direction override.
pub(super) fn terminal_safe(raw: &str) -> String {
    spelled(raw, false).into_owned()
}

pub(super) fn spelled(raw: &str, prose: bool) -> Cow<'_, str> {
    let mut out = String::new();
    let mut from = 0;
    for (offset, c) in raw.char_indices() {
        let n = u32::from(c);
        if prose && matches!(c, '\n' | '\t' | '\u{200c}' | '\u{200d}') {
            continue;
        }
        if !c.is_control()
            && !matches!(n,
            0x061c | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f |
            0xfeff | 0xe0000..=0xe007f | 0xe0100..=0xe01ef)
        {
            continue;
        }
        out.push_str(&raw[from..offset]);
        from = offset + c.len_utf8();
        if prose && c == '\r' && raw[from..].starts_with('\n') {
            continue;
        }
        if n < 128 {
            write!(out, "\\x{n:02x}").unwrap();
        } else {
            write!(out, "\\u{{{n:04x}}}").unwrap();
        }
    }
    if from == 0 {
        return Cow::Borrowed(raw);
    }
    out.push_str(&raw[from..]);
    Cow::Owned(out)
}

const ISSUERS: &[&str] = &[
    "sk-",
    "sk_live_",
    "pk_live_",
    "github_pat_",
    "xoxb-",
    "xoxp-",
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "AKIA",
    "ASIA",
    "AIDA",
    "AGPA",
    "AROA",
    "ANPA",
    "AIza",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "vck_",
    "vca_",
    "ya29.",
    "1//0",
    "xai-",
    "eyJ",
    "Bearer ",
    "bearer ",
    "Bearer\t",
    "bearer\t",
];

/// Keep values only for the current display operation or run of streamed
/// deltas. Never log this set or derive Debug for it. Bound both the number
/// and total size of values and fail closed on either limit.
/// A trace can share a single comparison budget across its shadow-grid rows.
#[derive(Default)]
pub(super) struct SecretValues {
    values: HashSet<String>,
    bytes: usize,
    overflow: bool,
}

impl SecretValues {
    fn keep(&mut self, value: &str) {
        if matches!(value, "" | REDACTED | "Bearer" | "bearer") || self.overflow {
            return;
        }
        if self.values.contains(value) {
            return;
        }
        if self.values.len() == 1024 || self.bytes.saturating_add(value.len()) > 1024 * 1024 {
            self.overflow = true;
            return;
        }
        self.bytes += value.len();
        self.values.insert(value.to_owned());
    }

    fn add(&mut self, value: &str) {
        self.keep(value);
        if let Some(token) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
        {
            self.keep(token);
        }
    }

    /// What a field found by the words around it ([`field_at`]) holds. Of a
    /// cookie header, the cookies: an attribute's `Path=/; HttpOnly` is made
    /// of words a reply has elsewhere.
    fn add_field(&mut self, before: &str, value: &str) {
        let named = before.to_ascii_lowercase();
        if !named.contains("cookie") {
            return self.add(value);
        }
        let cookies = if named.contains("set-cookie") {
            1
        } else {
            usize::MAX
        };
        for (_, cookie) in value
            .split(';')
            .take(cookies)
            .filter_map(|pair| pair.split_once('='))
        {
            if cookie.trim().len() >= 8 {
                self.add(cookie.trim());
            }
        }
    }

    /// A wrapped value may leave just its first or last four bytes beside
    /// other text, or three bytes in a narrow table cell. Never match a
    /// public token prefix alone. Stop comparing on exhaustion and fail shut.
    pub(super) fn mask_secret_pieces<'r>(&self, row: &'r str, budget: &mut usize) -> Cow<'r, str> {
        if self.overflow {
            return Cow::Borrowed(REDACTED);
        }
        if self.values.is_empty() {
            return Cow::Borrowed(row);
        }
        let mut out = String::new();
        let mut from = 0;
        let mut at = 0;
        let bytes = row.as_bytes();
        let mut first = None;
        let mut last = 0..0;
        while at <= bytes.len() {
            let split = at == bytes.len()
                || bytes[at] >= 128
                || bytes[at] == b'|'
                || bytes[at..].starts_with(b"  ");
            if split {
                if let Some(head) = first.take() {
                    let Some((leading, trailing)) =
                        self.edges(bytes, head..last.end, last.clone(), budget)
                    else {
                        return Cow::Borrowed(REDACTED);
                    };
                    for span in [leading, trailing] {
                        if span.is_empty() || span.end <= from {
                            continue;
                        }
                        if span.start >= from {
                            out.push_str(&row[from..span.start]);
                            out.push_str(REDACTED);
                        }
                        from = span.end;
                    }
                }
                at += 1;
            } else if secret_byte(bytes[at]) {
                let start = at;
                while at < bytes.len() && secret_byte(bytes[at]) {
                    at += 1;
                }
                first.get_or_insert(start);
                last = start..at;
            } else {
                at += 1;
            }
        }
        if from == 0 {
            return Cow::Borrowed(row);
        }
        out.push_str(&row[from..]);
        Cow::Owned(out)
    }

    fn edges(
        &self,
        bytes: &[u8],
        span: std::ops::Range<usize>,
        last: std::ops::Range<usize>,
        budget: &mut usize,
    ) -> Option<(std::ops::Range<usize>, std::ops::Range<usize>)> {
        let first = &bytes[span.start..span.end];
        let first = &first[..first
            .iter()
            .position(|&b| !secret_byte(b))
            .unwrap_or(first.len())];
        let end = &bytes[last.clone()];
        let mut leading = 0;
        let mut trailing = 0;
        if first.len() < 3 && end.len() < 4 {
            return Some((0..0, 0..0));
        }
        for value in &self.values {
            // Charge even a length mismatch, so the work stays bounded
            // for thousands of secrets against many very short runs.
            *budget = budget.checked_sub(1)?;
            let public = ISSUERS
                .iter()
                .filter(|p| value.starts_with(**p))
                .map(|p| p.len())
                .max()
                .unwrap_or(0);
            let value = value.as_bytes();
            if span.start == last.start && first.len() >= 3 && first.len() <= value.len() {
                let start = (public + 1).saturating_sub(first.len());
                *budget = budget.checked_sub(value.len())?;
                if memchr::memmem::find(&value[start..], first).is_some() {
                    return Some((last, 0..0));
                }
            }
            for size in (4..=first.len().min(value.len())).rev() {
                *budget = budget.checked_sub(size)?;
                if value.ends_with(&first[..size]) {
                    leading = leading.max(size);
                    break;
                }
            }
            for size in ((public + 1).max(4)..=end.len().min(value.len())).rev() {
                *budget = budget.checked_sub(size)?;
                if value.starts_with(&end[end.len() - size..]) {
                    trailing = trailing.max(size);
                    break;
                }
            }
        }
        Some((
            span.start..span.start + leading,
            last.end - trailing..last.end,
        ))
    }
}

fn secret_byte(byte: u8) -> bool {
    byte.is_ascii_graphic() && !b"\"'`\\,;()[]{}<>|".contains(&byte)
}

const KEY_PARTS: &[&str] = &[
    "password",
    "api_key",
    "api-key",
    "apikey",
    "secret",
    "token",
    "private_key",
    "access_key",
];
pub(super) fn secret_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "passwd" | "database_url" | "authorization" | "proxy-authorization"
    ) || KEY_PARTS.iter().any(|p| lower.contains(p))
}

fn credential_key(raw: &str) -> bool {
    if raw.len() > 3 * 256 {
        return true;
    }
    let mut key = Vec::with_capacity(raw.len());
    let mut rest = raw.as_bytes();
    while let [first, tail @ ..] = rest {
        if *first == b'%' && tail.len() >= 2 {
            if let Some(byte) = std::str::from_utf8(&tail[..2])
                .ok()
                .and_then(|s| u8::from_str_radix(s, 16).ok())
            {
                key.push(byte.to_ascii_lowercase());
                rest = &tail[2..];
                continue;
            }
        }
        key.push(first.to_ascii_lowercase());
        rest = tail;
    }
    let key = String::from_utf8_lossy(&key);
    let word = key
        .rsplit(|c: char| !c.is_ascii_alphanumeric())
        .find(|s| !s.is_empty());
    key.len() > 256
        || secret_key(&key)
        || matches!(word, Some("key" | "sig"))
        || [
            "passwd",
            "signature",
            "authorization",
            "cookie",
            "credential",
            "database_url",
        ]
        .iter()
        .any(|part| key.contains(part))
}

fn valid_host(host: &str) -> bool {
    let port = if let Some(ip) = host.strip_prefix('[') {
        let Some((ip, port)) = ip.split_once(']') else {
            return false;
        };
        if ip.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        port
    } else {
        let end = host.find(':').unwrap_or(host.len());
        if end == 0
            || !host[..end]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return false;
        }
        &host[end..]
    };
    port.is_empty()
        || port.strip_prefix(':').is_some_and(|p| {
            p.is_empty() || p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok()
        })
}

fn scheme(text: &str) -> Option<usize> {
    if text
        .as_bytes()
        .get(..8)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"https://"))
    {
        Some(8)
    } else if text
        .as_bytes()
        .get(..7)
        .is_some_and(|s| s.eq_ignore_ascii_case(b"http://"))
    {
        Some(7)
    } else {
        None
    }
}

/// Process a complete URL before any generic assignment matching. In
/// particular, never split user info at '&' or accept a joined host such as
/// 'a.test,https:' and show the next authority as an ordinary path (S5).
fn show_url(url: &str, depth: usize, values: &mut SecretValues) -> String {
    let bad = if depth == 0 { BAD_URL } else { REDACTED };
    let Some(start) = scheme(url) else {
        return bad.into();
    };
    if depth > 3
        || url.chars().any(char::is_control)
        || url.to_ascii_lowercase().contains("%3a%2f%2f")
    {
        return bad.into();
    }
    let body = &url[start..];
    let mut end = body.find(['/', '?', '#']).unwrap_or(body.len());
    // An embedded URL with no path may end at the following outer field.
    // Never split a possible authority before the last user-info delimiter.
    if depth != 0 {
        let authority = &body[..end];
        let host_start = authority.rfind('@').map_or(0, |at| at + 1);
        if let Some(n) = authority[host_start..].find('&') {
            if authority.contains('@') || !body.contains('@') {
                end = host_start + n;
            }
        }
    }
    let (authority, rest) = body.split_at(end);
    let mut out = url[..start].to_string();
    let host = if let Some((user, host)) = authority.rsplit_once('@') {
        values.add(user);
        if let Some((_, password)) = user.split_once(':') {
            values.add(password);
        }
        out.push_str("[redacted]@");
        host
    } else {
        authority
    };
    if !valid_host(host) || authority.contains('\\') {
        return bad.into();
    }
    out.push_str(host);
    if let Some(path) = rest.strip_prefix("//") {
        let next = path.split(['/', '?', '#']).next().unwrap_or("");
        if path.contains('@') || !valid_host(next) || crate::trace::mask_secrets(next) != next {
            out.push_str("/[redacted]");
            return out;
        }
    }
    // Read nested URLs before splitting the query into fields. A password
    // can contain the very separator that ends a field in its parent.
    let nested = rest.find("://").map(|n| {
        rest[..n]
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric())
            .len()
    });
    let head = &rest[..nested.unwrap_or(rest.len())];
    let mut at = 0;
    while at < head.len() {
        let field = &head[at..];
        let n = field.find(['/', '?', '#', '&', ';']).unwrap_or(field.len());
        let segment = &field[..n];
        // A nested field can start after an earlier '=' in the segment.
        let mut start = 0;
        let sensitive = segment.match_indices('=').find_map(|(i, _)| {
            let secret = credential_key(&segment[start..i]);
            start = i + 1;
            secret.then_some(i)
        });
        if let Some(i) = sensitive {
            let (key, value) = (&segment[..i], &segment[i + 1..]);
            out.push_str(key);
            out.push_str("=[redacted]");
            values.add(value);
            // A sensitive value can be an entire nested URL, or a path
            // parameter whose value itself contains slashes.
            at += n;
            let through = rest[at..].find(['&', '#', '?']).unwrap_or(rest.len() - at);
            if nested.is_some_and(|start| start <= at + through) {
                return out;
            }
            at += through;
        } else {
            out.push_str(&crate::trace::mask_secrets(segment));
            at += n;
        }
        if at < head.len() {
            out.push(head.as_bytes()[at] as char);
            at += 1;
        }
    }
    if let Some(next) = nested {
        out.push_str(&show_url(&rest[next..], depth + 1, values));
    }
    out
}

/// Do not consider an apostrophe a hard delimiter. It may belong to
/// userinfo and a later chunk may supply the '@' that closes that field.
fn url_extent(text: &str) -> usize {
    text.find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '\x60' | '|' | '"'))
        .unwrap_or(text.len())
}

fn url_end(text: &str) -> usize {
    let raw = &text[..url_extent(text)];
    // Preserve Markdown delimiters and sentence punctuation, including
    // balanced parentheses in the target.
    let mut end = raw.trim_end_matches(['.', ',', '!', ';', '\'']).len();
    for (left, right) in [('(', ')'), ('[', ']'), ('{', '}')] {
        let extra = raw
            .matches(right)
            .count()
            .saturating_sub(raw.matches(left).count());
        end -= raw[..end]
            .bytes()
            .rev()
            .take(extra)
            .take_while(|&b| b == right as u8)
            .count();
    }
    end
}

fn key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// JSON indentation can end immediately before the key. The last
/// character of a textual escape is never part of the following name.
fn key_start(text: &str, at: usize) -> bool {
    at == 0
        || !key_byte(text.as_bytes()[at - 1])
        || text
            .as_bytes()
            .get(at.saturating_sub(2)..at)
            .is_some_and(|s| matches!(s, b"\\t" | b"\\r" | b"\\n"))
}

fn line_break(text: &str) -> Option<usize> {
    ["\r\n", "\r", "\n", "\\r\\n", "\\n", "\\r"]
        .into_iter()
        .find(|s| text.starts_with(s))
        .map(str::len)
}

fn variable(value: &str) -> bool {
    let Some(name) = value.strip_prefix('$') else {
        return false;
    };
    let name = name
        .strip_prefix('{')
        .and_then(|n| n.strip_suffix('}'))
        .unwrap_or(name);
    name.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

const COUNT_NAMES: &[&str] = &[
    "tokens",
    "token_count",
    "input_tokens",
    "output_tokens",
    "max_tokens",
    "total_tokens",
];

enum Assignment<'a> {
    Counter(usize),
    Value {
        start: usize,
        quote: &'a str,
        json: bool,
    },
}

/// Both the display and the stream boundary scan must make the same
/// decision about separators, including immediately adjacent JSON fields.
fn assignment(text: &str, start: usize, key_end: usize) -> Option<Assignment<'_>> {
    let name = &text[start..key_end];
    if !secret_key(name) {
        return None;
    }
    let rest = &text[key_end..];
    let json = rest
        .strip_prefix('"')
        .is_some_and(|r| r.trim_start().starts_with(':'));
    let rest = rest
        .strip_prefix('"')
        .or_else(|| rest.strip_prefix('\''))
        .unwrap_or(rest)
        .trim_start_matches([' ', '\t']);
    let raw = rest
        .strip_prefix('=')
        .or_else(|| rest.strip_prefix(':'))?
        .trim_start_matches([' ', '\t']);
    // HTTP auth schemes are case insensitive. Keep the scheme, but
    // treat even a short credential separated by more than one space
    // as sensitive. This also covers a partial header held by ready().
    let raw = if name.eq_ignore_ascii_case("authorization")
        || name.eq_ignore_ascii_case("proxy-authorization")
    {
        raw.split_once([' ', '\t'])
            .filter(|(kind, _)| {
                kind.eq_ignore_ascii_case("Bearer") || kind.eq_ignore_ascii_case("Basic")
            })
            .map_or(raw, |(_, v)| v.trim_start_matches([' ', '\t']))
    } else {
        raw
    };
    // Numeric usage fields are counters. No other spelling or value
    // earns this exception, including a credential-shaped suffix.
    if raw.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && COUNT_NAMES.iter().any(|n| name.eq_ignore_ascii_case(n))
    {
        let digits = raw
            .bytes()
            .take_while(|&b| b.is_ascii_digit() || (!json && b == b','))
            .count();
        let suffix = &raw[digits..];
        if suffix.is_empty() || suffix.starts_with([' ', '\t', '\r', '\n', ';', '}', ']', ',']) {
            return Some(Assignment::Counter(text.len() - suffix.len()));
        }
    }
    let quote = ["\\\"", "\"", "'"]
        .into_iter()
        .find(|q| raw.starts_with(q))
        .unwrap_or("");
    let at = text.len() - raw.len() + quote.len();
    let outer = if quote.is_empty() && rest.starts_with('=') && text[..start].ends_with('"') {
        if text[..start].ends_with("\\\"") {
            "\\\""
        } else {
            "\""
        }
    } else {
        quote
    };
    Some(Assignment::Value {
        start: at,
        quote: outer,
        json,
    })
}

fn value_end(text: &str, start: usize, quote: &str, json: bool) -> usize {
    let mut at = start;
    while at < text.len() {
        let rest = &text[at..];
        if quote.is_empty() {
            if !json && (rest.starts_with("\\ ") || rest.starts_with("\\\t")) {
                at += 2;
                continue;
            }
            if (json && rest.starts_with([',', '}', ']']))
                || rest.starts_with(char::is_whitespace)
                || line_break(rest).is_some()
                || rest.starts_with(['"', '\'', '`', '|'])
                || rest.starts_with("\\\"")
            {
                break;
            }
        } else if rest.starts_with(quote) {
            break;
        } else if quote == "\"" && rest.starts_with(['\\']) && rest.len() > 1 {
            at += 1;
        }
        at += text[at..].chars().next().unwrap().len_utf8();
    }
    at
}

/// The shell may concatenate quoted and unquoted parts into one word.
/// Keep the quote delimiters so a second pass cannot expose a suffix.
fn attached_end(text: &str, mut at: usize, mut add: impl FnMut(usize, usize)) -> usize {
    while at < text.len() {
        let rest = &text[at..];
        if let Some(q) = ["\\\"", "\"", "'"]
            .into_iter()
            .find(|q| rest.starts_with(q))
        {
            let start = at + q.len();
            let stop = value_end(text, start, q, false);
            if start != stop {
                add(start, stop);
            }
            at = stop + if stop == text.len() { 0 } else { q.len() };
        } else {
            let start = at;
            while let Some(c) = text[at..].chars().next() {
                if text[at..].starts_with("\\ ") || text[at..].starts_with("\\\t") {
                    at += 2;
                } else if c.is_whitespace() || (c.is_ascii() && !secret_byte(c as u8)) {
                    break;
                } else {
                    at += c.len_utf8();
                }
            }
            if start == at {
                break;
            }
            add(start, at);
        }
    }
    at
}

/// A JSON closing quote after a shell word is not the start of
/// another shell string. In particular never swallow the adjacent field.
fn has_attachment(rest: &str, quote: &str) -> bool {
    if rest.starts_with('"') && rest[1..].starts_with([',', '}', ']']) {
        return false;
    }
    rest.starts_with(['\'', '"'])
        || (!quote.is_empty()
            && (rest.starts_with("\\ ")
                || rest.starts_with("\\\t")
                || rest.chars().next().is_some_and(|c| {
                    !c.is_whitespace() && (!c.is_ascii() || secret_byte(c as u8))
                })))
}

/// A new assignment may start in the first run after the break, e.g.
/// CFG.API_KEY= or Authorization:Bearer. Let the main scan consume the
/// whole value, not just the key that precedes the opening quote.
fn new_secret(rest: &str) -> bool {
    let end = rest.bytes().take_while(|&b| secret_byte(b)).count();
    let first = &rest[..end];
    first.contains("://")
        || first.ends_with("Bearer")
        || first.ends_with("bearer")
        || (first.contains(['=', ':']) && first.split(['.', '=', ':', ';']).any(secret_key))
}

/// A value may have a continuation across either a literal or a JSON
/// line break. Keep it until a separator settles its final part.
fn settled(text: &str, mut at: usize, quoted: bool) -> Option<usize> {
    if !quoted {
        while let Some(n) = line_break(&text[at..]) {
            let rest = text[at + n..].trim_start_matches([' ', '\t']);
            let rest = rest.strip_prefix("\\t").unwrap_or(rest);
            let len = rest.bytes().take_while(|&b| secret_byte(b)).count();
            if len == 0 {
                // An empty next line ends wrapping. A trailing escape may
                // still become a continuation in the next provider event.
                return (!rest.is_empty()
                    && (!rest.starts_with('\\') || line_break(rest).is_some()))
                .then_some(at);
            }
            if new_secret(rest) {
                // The scanner needs the line break as a word boundary.
                return Some(text.len() - rest.len());
            }
            at = text.len() - rest.len() + len;
        }
    }
    (at < text.len() && !text[at..].starts_with('\\')).then_some(at)
}

fn mask_tails(text: &str, mut at: usize, out: &mut String, values: &mut SecretValues) -> usize {
    while let Some(n) = line_break(&text[at..]) {
        let rest = text[at + n..].trim_start_matches([' ', '\t']);
        let rest = rest.strip_prefix("\\t").unwrap_or(rest);
        let start = text.len() - rest.len();
        if new_secret(rest) {
            out.push_str(&text[at..start]);
            return start;
        }
        let len = rest.bytes().take_while(|&b| secret_byte(b)).count();
        if len == 0 {
            break;
        }
        out.push_str(&text[at..start]);
        out.push_str(REDACTED);
        values.add(&rest[..len]);
        at = start + len;
    }
    at
}

fn token_end(text: &str) -> Option<usize> {
    let prefix = ISSUERS.iter().find(|p| text.starts_with(**p))?;
    let len = prefix.len()
        + text[prefix.len()..]
            .bytes()
            .take_while(|&b| b.is_ascii_alphanumeric() || b"_.-+/=".contains(&b))
            .count();
    if matches!(*prefix, "Bearer " | "bearer " | "Bearer\t" | "bearer\t") && len > prefix.len() {
        return Some(len);
    }
    // Reuse the log scanner's issuer lengths and xfx credential shapes, with
    // the mark that cut one short. A Bearer header, above, can carry a token
    // shorter than these minima.
    let marked = len
        + if text[len..].starts_with('\u{2026}') {
            '\u{2026}'.len_utf8()
        } else {
            0
        };
    match crate::trace::mask_secrets(&text[..marked]) {
        Cow::Borrowed(_) => None,
        // The dots a sentence or a cut ends with are not the token's.
        Cow::Owned(_) => Some(text[..len].trim_end_matches('.').len()),
    }
}

/// `text` after what came before it on its line, and how long that is.
fn on_its_line<'t>(before: &str, text: &'t str) -> (Cow<'t, str>, usize) {
    if before.is_empty() {
        return (Cow::Borrowed(text), 0);
    }
    (Cow::Owned([before, text].concat()), before.len())
}

/// The first pass sees complete values. In the second, use the exact bytes
/// seen on other lines to cover wrapped cells, including borderless grids.
/// `before` is what is already shown of the line `text` goes on with.
fn mask_values<'r>(before: &str, text: &'r str, values: &mut SecretValues) -> Cow<'r, str> {
    let (whole, base) = on_its_line(before, text);
    let mut line = Line::default();
    let mut out = String::new();
    let mut at = 0;
    let mut copied = 0;
    let bytes = text.as_bytes();
    while at < text.len() {
        let rest = &text[at..];
        if scheme(rest).is_some() {
            let end = at + url_end(rest);
            out.push_str(&text[copied..at]);
            let shown = show_url(&text[at..end], 0, values);
            let tail = shown.ends_with(REDACTED) && !text[at..end].ends_with(REDACTED);
            out.push_str(&shown);
            at = if tail {
                mask_tails(text, end, &mut out, values)
            } else {
                end
            };
            copied = at;
            continue;
        }
        if let Field::Secret { start, end, .. } =
            field_at(whole.as_bytes(), base + at, &mut line, false)
        {
            let (start, end) = (start - base, end - base);
            out.push_str(&text[copied..start]);
            out.push_str(REDACTED);
            values.add_field(
                &whole[(base + at).saturating_sub(4)..base + start],
                &text[start..end],
            );
            at = end;
            copied = at;
            continue;
        }
        let boundary = at == copied || key_start(text, at);
        if boundary && key_byte(bytes[at]) {
            let end = at + rest.bytes().take_while(|&b| key_byte(b)).count();
            if let Some(found) = assignment(text, at, end) {
                let (start, quote, json) = match found {
                    Assignment::Counter(to) => {
                        at = to;
                        continue;
                    }
                    Assignment::Value { start, quote, json } => (start, quote, json),
                };
                let stop = value_end(text, start, quote, json);
                let closed = text[stop..].starts_with(quote);
                let after = if closed { stop + quote.len() } else { stop };
                let value = &text[start..stop];
                let attached = !json && has_attachment(&text[after..], quote);
                let pure = closed && quote != "'" && !attached && variable(value);
                if !pure && (attached || !value.is_empty() || line_break(&text[stop..]).is_some()) {
                    out.push_str(&text[copied..start]);
                    out.push_str(REDACTED);
                    values.add(value);
                    out.push_str(&text[stop..after]);
                    at = after;
                    if attached {
                        let mut last = after;
                        at = attached_end(text, after, |lo, hi| {
                            out.push_str(&text[last..lo]);
                            out.push_str(REDACTED);
                            values.add(&text[lo..hi]);
                            last = hi;
                        });
                        out.push_str(&text[last..at]);
                    }
                    if quote.is_empty() || !closed {
                        at = mask_tails(text, at, &mut out, values);
                    }
                    copied = at;
                    continue;
                }
                at = after;
                continue;
            }
        }
        if boundary && (at == 0 || bytes[at - 1] != b'.') {
            if let Some(len) = token_end(rest) {
                out.push_str(&text[copied..at]);
                out.push_str(REDACTED);
                values.add(&rest[..len]);
                at = mask_tails(text, at + len, &mut out, values);
                copied = at;
                continue;
            }
        }
        at += rest.chars().next().unwrap().len_utf8();
    }
    if copied == 0 {
        return if text.contains("-----BEGIN ") {
            crate::trace::mask_secrets(text)
        } else {
            Cow::Borrowed(text)
        };
    }
    out.push_str(&text[copied..]);
    if out.contains("-----BEGIN ") {
        out = crate::trace::mask_secrets(&out).into_owned();
    }
    Cow::Owned(out)
}

const PIECE_BUDGET: usize = 4 * 1024 * 1024;

/// How much of an unfinished line is kept for the rules that read it.
const MAX_LINE: usize = 4 * 1024;

impl SecretValues {
    fn rows(&self, text: &str, budget: &mut usize) -> String {
        let mut lines = String::with_capacity(text.len());
        for raw in text.split_inclusive('\n') {
            let row = raw.strip_suffix('\n').unwrap_or(raw);
            lines.push_str(&self.mask_secret_pieces(row, budget));
            if raw.ends_with('\n') {
                lines.push('\n');
            }
        }
        lines
    }
}

pub(crate) fn mask(text: &str) -> Cow<'_, str> {
    let mut values = SecretValues::default();
    let masked = mask_values("", text, &mut values);
    if (!values.values.is_empty() || values.overflow) && text.contains('\n') {
        let mut budget = PIECE_BUDGET;
        Cow::Owned(values.rows(&masked, &mut budget))
    } else {
        masked
    }
}

pub(super) fn reply(raw: &str) -> String {
    let masked = mask(raw);
    match spelled(&masked, true) {
        Cow::Borrowed(_) => masked.into_owned(),
        Cow::Owned(text) => text,
    }
}

/// How much of a provider fragment is already unambiguous. A key or URL may
/// start in one event and acquire its value, '@' or closing quote in the
/// next. Do not emit a possibly secret prefix and try to erase it later.
pub(crate) fn ready(text: &str) -> usize {
    ready_after("", text)
}

/// [`ready`], of a fragment that goes on with the line `before` started.
fn ready_after(before: &str, text: &str) -> usize {
    let (whole, base) = on_its_line(before, text);
    let mut line = Line::default();
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        if rest == "\r" || rest == "\\" || rest == "\"" || rest == "\\\"" {
            return at;
        }
        match field_at(whole.as_bytes(), base + at, &mut line, false) {
            Field::None => {}
            Field::Open | Field::Secret { ended: false, .. } => return at,
            Field::Secret { end, .. } => {
                at = end - base;
                continue;
            }
        }
        if rest.starts_with(['h', 'H']) {
            if scheme(rest).is_some() {
                if url_extent(rest) == rest.len() {
                    return at;
                }
                let stop = url_end(rest);
                let url = &rest[..stop];
                if url.contains('=') && line_break(&rest[stop..]).is_some() {
                    let Some(end) = settled(text, at + stop, false) else {
                        return at;
                    };
                    at = end;
                } else {
                    at += stop;
                }
                continue;
            }
            if ["https://", "http://"].iter().any(|s| {
                s.as_bytes()
                    .get(..rest.len())
                    .is_some_and(|p| p.eq_ignore_ascii_case(rest.as_bytes()))
            }) {
                return at;
            }
        }
        if key_start(text, at) {
            if ISSUERS
                .iter()
                .copied()
                .chain(["-----BEGIN "])
                .any(|p| p.starts_with(rest))
            {
                return at;
            }
            if let Some(block) = rest.strip_prefix("-----BEGIN ") {
                let Some((label, body)) = block.split_once("-----") else {
                    return at;
                };
                if label.ends_with("PRIVATE KEY") {
                    let footer = format!("-----END {label}-----");
                    let Some(close) = body.find(&footer) else {
                        return at;
                    };
                    at = text.len() - body.len() + close + footer.len();
                } else {
                    at = text.len() - body.len();
                }
                continue;
            }
            if let Some(prefix) = ISSUERS.iter().find(|p| rest.starts_with(**p)) {
                let stop = at
                    + prefix.len()
                    + rest[prefix.len()..]
                        .bytes()
                        .take_while(|&b| b.is_ascii_alphanumeric() || b"_.-+/=".contains(&b))
                        .count();
                let Some(end) = settled(text, stop, false) else {
                    return at;
                };
                at = end;
                continue;
            }
            if key_byte(bytes[at]) {
                let n = rest.bytes().take_while(|&b| key_byte(b)).count();
                let name = &rest[..n];
                let after = rest[n..].trim_start_matches(['"', '\'', ' ', '\t']);
                let sensitive = secret_key(name);
                if let Some(found) = assignment(text, at, at + n) {
                    let (start, quote, json) = match found {
                        Assignment::Counter(to) => {
                            if to == text.len() {
                                return at;
                            }
                            at = to;
                            continue;
                        }
                        Assignment::Value { start, quote, json } => (start, quote, json),
                    };
                    let stop = value_end(text, start, quote, json);
                    let closed = text[stop..].starts_with(quote);
                    let after = stop + if closed { quote.len() } else { 0 };
                    let tail = if !json && has_attachment(&text[after..], quote) {
                        attached_end(text, after, |_, _| {})
                    } else {
                        after
                    };
                    if let Some(end) = settled(text, tail, !quote.is_empty()) {
                        at = end;
                        continue;
                    }
                }
                let mut keep = if sensitive && (after.is_empty() || after.starts_with(['=', ':'])) {
                    Some(at)
                } else {
                    None
                };
                if n == rest.len() && !sensitive {
                    if COUNT_NAMES
                        .iter()
                        .copied()
                        .chain([
                            "proxy-authorization",
                            "authorization",
                            "database_url",
                            "passwd",
                        ])
                        .any(|p| {
                            p.get(..n)
                                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(name))
                        })
                    {
                        keep = Some(at);
                    }
                    // Names such as MY_API_KEY can start long before the
                    // sensitive part. Retain only the undecided suffix.
                    // An exact header or usage key can start only at the
                    // beginning of a word. Looking for it at the tail held
                    // the 'd' of an ordinary word until a later event.
                    for p in KEY_PARTS {
                        for len in (1..=p.len().min(n)).rev() {
                            if name[n - len..].eq_ignore_ascii_case(&p[..len]) {
                                keep = Some(keep.unwrap_or(text.len()).min(at + n - len));
                                break;
                            }
                        }
                    }
                }
                if let Some(mut start) = keep {
                    if text[..start].ends_with('"') {
                        start -= 1;
                        if text[..start].ends_with('\\') {
                            start -= 1;
                        }
                    }
                    return start;
                }
            }
        }
        at += rest.chars().next().unwrap().len_utf8();
    }
    text.len()
}

/// Where a text whose start was cut off at `at` begins, so that it shows no
/// field only the part cut off tells of -- the password of a `mysql` that is
/// gone: `at`, or the end of the last such field on that line.
pub(crate) fn past_fields(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut whole, mut alone) = (Line::default(), Line::default());
    let (mut from, mut here) = (at, at);
    while here < bytes.len() && (bytes[here] != b'\n' || (here > at && bytes[here - 1] == b'\\')) {
        let Field::Secret { start, end, .. } = field_at(bytes, here, &mut whole, false) else {
            here += 1;
            continue;
        };
        let kept = field_at(&bytes[from..], here - from, &mut alone, false);
        if !matches!(kept, Field::Secret { start: s, end: e, .. } if (s + from, e + from) == (start, end))
        {
            from = end;
            alone = Line::default();
        }
        here = end;
    }
    from
}

#[derive(Default)]
pub(super) struct ReplyStream {
    pending: String,
    /// The line `pending` goes on with, as it came: what a rule about a whole
    /// line reads of the part already shown.
    line: String,
    next_check: usize,
    closed: bool,
    values: SecretValues,
    unfinished_row: String,
    compared: usize,
}

impl ReplyStream {
    /// Re-examine a growing unfinished candidate at geometrically spaced
    /// lengths, so one byte per event cannot force a quadratic re-scan.
    pub(super) fn push(&mut self, text: &str) -> String {
        if self.closed {
            return String::new();
        }
        self.pending.push_str(text);
        if self.pending.len() < self.next_check
            && self.pending.len() > 1024
            && self.pending.len() <= super::bridge::DELTA_SLICE
        {
            return String::new();
        }
        let end = ready_after(&self.line, &self.pending);
        let mut safe = self.take(end, false);
        if self.pending.len() > super::bridge::DELTA_SLICE {
            // A provider can leave a quote or authority open indefinitely.
            // Never emit the remainder as if it were a new ordinary word.
            self.closed = true;
            self.pending.clear();
            self.unfinished_row.clear();
            safe.push_str(REDACTED);
        }
        self.next_check = self.pending.len() * 2;
        safe
    }

    fn take(&mut self, end: usize, last: bool) -> String {
        let masked = mask_values(&self.line, &self.pending[..end], &mut self.values);
        self.line.push_str(&self.pending[..end]);
        // A line a backslash joins to the next is one with it.
        let from = self
            .line
            .rmatch_indices('\n')
            .find(|(at, _)| {
                let line = &self.line[..*at];
                (line.len() - line.trim_end_matches('\\').len()).is_multiple_of(2)
            })
            .map_or(0, |(at, _)| at + 1);
        let over = self.line.len().saturating_sub(MAX_LINE).max(from);
        let from = (over..self.line.len())
            .find(|&at| self.line.is_char_boundary(at))
            .unwrap_or(self.line.len());
        self.line.drain(..from);
        if self.values.values.is_empty() && !self.values.overflow {
            let text = spelled(&masked, true).into_owned();
            self.pending.drain(..end);
            return text;
        }
        // One row is the smallest safe unit for pieces. After learning a
        // value, buffer only the unfinished row, never the whole answer.
        self.unfinished_row.push_str(&masked);
        self.pending.drain(..end);
        let through = if last {
            self.unfinished_row.len()
        } else {
            // Flush an overlong prose row only at a whole run boundary.
            // The fragment after the last separator may straddle events.
            let row = &self.unfinished_row;
            if row.len() > super::bridge::DELTA_SLICE {
                row.rfind(['\n', ' ', '\t', '|']).map_or(0, |i| i + 1)
            } else {
                row.rfind('\n').map_or(0, |i| i + 1)
            }
        };
        let mut budget = PIECE_BUDGET - self.compared;
        let rows = self
            .values
            .rows(&self.unfinished_row[..through], &mut budget);
        self.compared = PIECE_BUDGET - budget;
        self.unfinished_row.drain(..through);
        if self.unfinished_row.len() > super::bridge::DELTA_SLICE {
            self.unfinished_row.clear();
            self.closed = true;
            self.pending.clear();
            return format!("{}{REDACTED}", spelled(&rows, true));
        }
        spelled(&rows, true).into_owned()
    }

    pub(super) fn finish(&mut self) -> String {
        let text = self.take(self.pending.len(), true);
        *self = Self::default();
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_cut_short_is_masked_by_either_mark() {
        for mark in ["...", "\u{2026}"] {
            for key in ["sk-proj-Wq7x2Lm", "ghp_Zt81kQvN", "Bearer Wq7x2Lm9"] {
                let shown = mask(&format!("the key is {key}{mark} as it was")).into_owned();
                let hidden = key.strip_prefix("Bearer ").unwrap_or(key);
                assert!(!shown.contains(hidden), "{shown}");
                assert!(shown.ends_with(" as it was"), "{shown}");
            }
        }
    }

    #[test]
    fn labels_guarantee_printable_controls_and_prose_keeps_emoji() {
        for n in (0..=31)
            .chain(127..=159)
            .chain(0x200b..=0x200f)
            .chain(0x2028..=0x202e)
            .chain(0x2060..=0x206f)
            .chain(0xe0000..=0xe007f)
            .chain(0xe0100..=0xe01ef)
            .chain([0x61c, 0xfeff])
        {
            let c = char::from_u32(n).unwrap();
            let expected = if n < 128 {
                format!("\\x{n:02x}")
            } else {
                format!("\\u{{{n:04x}}}")
            };
            assert_eq!(terminal_safe(&c.to_string()), expected);
            assert_eq!(terminal_safe(&expected), expected);
        }
        let ordinary = "옳은 글 👩‍💻 e\u{301} ❤\u{fe0f}\u{61b}\u{61d}\u{e0080}\u{e00ff}\u{e01f0}";
        assert_eq!(reply(ordinary), ordinary);
    }

    #[test]
    fn pieces_cover_wrapped_cells_gutters_and_short_lone_runs_only() {
        let mut values = SecretValues::default();
        values.add("ghp_ABCDxyz0123ENDING");
        values.add("Bearer SYNTHETIC_LETTERS");
        let mut budget = 4 * 1024 * 1024;
        for (raw, expected) in [
            (
                "│ ghp_ABCD  │ xyz │ ENDING │",
                "│ [redacted]  │ [redacted] │ [redacted] │",
            ),
            ("| ABCD | 0123  |", "| [redacted] | [redacted]  |"),
            (
                "  api-v1    xyz0123  1-prod-",
                "  api-v1    [redacted]  1-prod-",
            ),
            ("  ENDING. here", "  [redacted]. here"),
            ("name: xghp_ABCD", "name: x[redacted]"),
            ("日本語 ABCD字", "日本語 [redacted]字"),
            (
                "  ghp_  xy  Bearer  Rank  Failure mode",
                "  ghp_  xy  Bearer  Rank  Failure mode",
            ),
            ("  SYNTHETIC_LETTERS", "  [redacted]"),
        ] {
            assert_eq!(values.mask_secret_pieces(raw, &mut budget), expected);
        }
        assert_eq!(values.mask_secret_pieces("xyz", &mut 0), REDACTED);
        let inputs: Vec<_> = (0..1025).map(|i| format!("synthetic{i}")).collect();
        let mut capped = SecretValues::default();
        for value in &inputs[..1024] {
            capped.add(value);
        }
        capped.add(&inputs[0]);
        assert!(!capped.overflow);
        capped.add(&inputs[1024]);
        assert!(capped.overflow);
        assert_eq!(capped.mask_secret_pieces("any row", &mut budget), REDACTED);
    }

    #[test]
    fn joined_and_nested_url_authorities_never_publish_passwords() {
        for raw in [
            "https://a.test;next=https://user:ONLY_SYNTH@b.test/y",
            "https://a.test,https://user:ONLY_SYNTH@b.test/y",
            "https://a.test}https://u:ONLY_SYNTH@b.test/y",
            "https://a.test-https://u:ONLY_SYNTH@b.test/y",
            "http://https://u:ONLY_SYNTH@b.test/y",
            "https://[::1]:443//user:ONLY_SYNTH@b.test/y",
            "https://a.test/?a=https://b.test_httPS://u:ONLY_SYNTH@c.test/",
            "https://a.test/?a=https://b.test,x=https://u:ONLY_SYNTH@c.test/",
            "https://a.test/r/https://b.test/a%3Bto%6Ben=ONLY_SYNTH/x?q=zig",
            "https://a.test/r/https://b.test/a;token=ONLY_SYNTH/x?q=zig",
            "https://a.test/p#https://u:1234&ONLY_SYNTH?@b.test/y",
            "https://a.test/?next=https://user:1234&ONLY_SYNTH@b.test/x",
            "https://a.test/?q=x;sig=ONLY_SYNTH&ok=1",
            "https://a.test/?next=https://u:ONLY_SYNTH@b.test/p?q=1#top",
            "https://a.test/?api%5Fkey=ONLY_SYNTH&aa=1",
            "https://a.test/?next=https%3A%2F%2Fu%3AONLY_SYNTH%40e.test",
            "https://a.test?redirect=https://user:ONLY_SYNTH@b.test",
            "https://a.test/r/s3://u:ONLY_SYNTH@bucket/path",
        ] {
            for input in [
                raw.to_string(),
                format!("read {raw} now"),
                format!(r#"{{"url":"{raw}"}}"#),
            ] {
                let masked = reply(&input);
                assert!(!masked.contains("ONLY_SYNTH"), "{masked}");
                assert_eq!(reply(&masked), masked, "second display");
            }
        }
    }

    #[test]
    fn harmless_recursive_urls_markdown_and_references_keep_their_text() {
        for input in [
            "see [the docs](https://example.test/a_(x)?ok=1#top) now",
            "<HTTPS://[::1]:8080/日本語?monkey=1&keyword=2&sigma=yes>",
            "https://example.test/?next=https://other.test/docs?q=zig&page=2",
            "https://example.test//docs#top",
            "https://web.archive.org/web/2020/https://example.test/docs",
            r#"TOKEN="$VALUE" API_KEY=$ENV "API_KEY=$VALUE""#,
            "no secrets in this paragraph. 这里也没有。",
            "```rust\nlet token_count = 27;\n```",
        ] {
            assert_eq!(reply(input), input);
        }
    }

    #[test]
    fn tails_handle_real_escaped_breaks_and_quoted_assignments_without_eating_json() {
        for (input, expected) in [
            (
                "TOKEN=HIDE\r\n  TAIL1\nTAIL2 done",
                "TOKEN=[redacted]\n  [redacted]\n[redacted] done",
            ),
            (
                r#"TOKEN=HIDE\r\n\tTAIL1\nTAIL2 done"#,
                r#"TOKEN=[redacted]\r\n\t[redacted]\n[redacted] done"#,
            ),
            (
                r#"{"key":"API_KEY=\"abc def\"","ok":true}"#,
                r#"{"key":"API_KEY=\"[redacted]\"","ok":true}"#,
            ),
            (
                r#"{"secret":"alpha beta","ok":true}"#,
                r#"{"secret":"[redacted]","ok":true}"#,
            ),
            (
                "DATABASE_URL='abc\ndef more' end",
                "DATABASE_URL='[redacted]' end",
            ),
            (
                "API_KEY='test'EXTRA end",
                "API_KEY='[redacted]'[redacted] end",
            ),
            (
                "TOKEN=FIRST\nAPI_KEY='SECOND' ok",
                "TOKEN=[redacted]\nAPI_KEY='[redacted]' ok",
            ),
            (
                "TOKEN='HIDE'\"ALSO HIDE\" ok",
                "TOKEN='[redacted]'\"[redacted]\" ok",
            ),
        ] {
            assert_eq!(reply(input), expected);
        }
    }

    #[test]
    fn pending_candidate_does_not_hold_later_ordinary_paragraphs() {
        let mut stream = ReplyStream::default();
        assert_eq!(stream.push("sent API_KEY='not"), "sent ");
        let mut seen = stream.push("_real' here\n");
        seen.push_str(&stream.push("Next paragraph.\n"));
        assert_eq!(seen, "API_KEY='[redacted]' here\nNext paragraph.\n");
        assert_eq!(stream.finish(), "");
    }

    #[test]
    fn a_change_of_chunk_never_changes_key_or_url_boundaries() {
        for (raw, hidden, keep) in [
            (
                r#"{"url":"https://a.test","token": "CANARY99","ok":true}"#,
                "CANARY99",
                r#""ok":true"#,
            ),
            (
                "Proxy-Authorization: Basic CANARY99 done",
                "CANARY99",
                "done",
            ),
            ("TOKEN=''CANARY99 ok", "CANARY99", "ok"),
            ("TOKEN='a'한글CANARY99 done", "CANARY99", "done"),
            (r#"TOKEN="part"\ CANARY99 ok"#, "CANARY99", "ok"),
            ("https://u:can'ary@b.test/path done", "'ary", "done"),
            (
                "https://a.test/?next=https://b.test/?n=1=sig=CANARY99&ok=1",
                "CANARY99",
                "ok=1",
            ),
            ("https://a.test/?a=1=%74oken=CANARY99", "CANARY99", "a=1="),
            (
                "https://example.test/?next=https://b.test&ok=1",
                REDACTED,
                "&ok=1",
            ),
            ("input_tokens: 123 out", REDACTED, "123"),
            (
                r#"{"input_tokens":123,"output_tokens":25}"#,
                REDACTED,
                r#"123,"output_tokens":25}"#,
            ),
            (r#"{"password":123,"ok":true}"#, "123", r#","ok":true}"#),
        ] {
            let expected = reply(raw);
            assert!(
                !expected.contains(hidden) && expected.contains(keep),
                "{raw} -> {expected}"
            );
            for split in (0..=raw.len()).filter(|i| raw.is_char_boundary(*i)) {
                let mut stream = ReplyStream::default();
                let displayed =
                    stream.push(&raw[..split]) + &stream.push(&raw[split..]) + &stream.finish();
                assert_eq!(displayed, expected, "cut {split} in {raw}");
            }
            let mut stream = ReplyStream::default();
            let mut seen = String::new();
            for c in raw.chars() {
                seen.push_str(&stream.push(&c.to_string()));
            }
            seen.push_str(&stream.finish());
            assert_eq!(seen, expected, "character stream of {raw}");
        }
    }

    #[test]
    fn the_screen_masks_every_field_and_token_the_report_does_however_a_reply_is_cut() {
        use crate::trace::tests::{tokens, FIELDS, ORDINARY};
        let streamed = |pieces: &mut dyn Iterator<Item = &str>| {
            let mut stream = ReplyStream::default();
            let mut seen = String::new();
            for piece in pieces {
                seen.push_str(&stream.push(piece));
            }
            seen + &stream.finish()
        };
        let cases = FIELDS
            .iter()
            .map(|(text, shown)| (text.to_string(), Some(shown.to_string())))
            .chain(tokens().into_iter().map(|(token, shown)| {
                (format!("see {token} now"), Some(format!("see {shown} now")))
            }))
            .chain(ORDINARY.iter().map(|text| (text.to_string(), None)));
        for (text, shown) in cases {
            let text = format!("first line\n{text}");
            let whole = reply(&text);
            match shown {
                // The screen's own rules may hide more of a field than the
                // report's, and never less.
                Some(shown) if !text.contains("password: ") && !text.contains("PASSWORD: ") => {
                    assert_eq!(whole, format!("first line\n{shown}"), "{text}");
                }
                Some(_) => assert!(!whole.contains("wint3r"), "{text}: {whole}"),
                None => assert_eq!(whole, text),
            }
            for split in (0..=text.len()).filter(|at| text.is_char_boundary(*at)) {
                let (head, tail) = text.split_at(split);
                assert_eq!(
                    streamed(&mut [head, tail].into_iter()),
                    whole,
                    "cut {split} in {text}"
                );
            }
            let mut ends: Vec<usize> = text.char_indices().map(|(at, _)| at).collect();
            ends.push(text.len());
            let mut each = ends.windows(2).map(|ends| &text[ends[0]..ends[1]]);
            assert_eq!(streamed(&mut each), whole, "character by character: {text}");
        }
    }

    #[test]
    fn a_line_with_a_client_or_a_header_word_in_it_is_shown_as_it_comes() {
        let mut stream = ReplyStream::default();
        assert_eq!(
            stream.push("Use mysql to look, and "),
            "Use mysql to look, and "
        );
        assert_eq!(stream.push("bake cookies, "), "bake cookies, ");
        assert_eq!(stream.push("machine "), "machine ");
        assert_eq!(stream.finish(), "");
    }

    #[test]
    fn completed_credentials_and_counters_release_later_paragraphs_before_the_limit() {
        let key = "PRIVATE KEY";
        let pem = format!("-----BEGIN {key}-----\nCANARY99\n-----END {key}-----\n");
        let public = "-----BEGIN PUBLIC KEY-----\nPUBLIC\n-----END PUBLIC KEY-----\n";
        for prefix in [
            "API_KEY=CANARY99\n\n",
            "tokens: 123 in · 45 out\n",
            &pem,
            public,
        ] {
            let mut stream = ReplyStream::default();
            let mut visible = stream.push(prefix);
            visible.push_str(&stream.push("Normal paragraph.\n\n"));
            assert!(visible.contains("Normal paragraph."), "{prefix}: {visible}");
            assert!(!visible.contains("CANARY99"));
            if prefix == public {
                assert!(visible.contains("PUBLIC KEY"));
            }
            for _ in 0..90 {
                visible.push_str(&stream.push(&("ordinary ".repeat(90) + "\n")));
            }
            visible.push_str(&stream.push("SAFE-DONE\n"));
            visible.push_str(&stream.finish());
            assert!(visible.ends_with("SAFE-DONE\n"));
        }
    }

    #[test]
    fn an_ordinary_word_ending_in_a_header_initial_is_visible_without_another_event() {
        for line in [
            "hello world",
            "MARKER-ENDED",
            "MARKER-DRAG-ENDED",
            "download",
        ] {
            let mut stream = ReplyStream::default();
            assert_eq!(stream.push(line), line);
            assert_eq!(stream.finish(), "");
        }
    }
}
