//! Lifetimes of the token, header storage and provider error buffers xfx owns.
//! See vercel-labs/fx@1da8221ca src/core/auth/secret.zig:3-75. Network,
//! parser and TLS libraries may also keep internal copies.

use std::fmt;

use bytes::Bytes;
use reqwest::header::{HeaderValue, InvalidHeaderValue};
use zeroize::Zeroize;

#[derive(Default)]
pub(crate) struct Secret<T: Zeroize>(pub(crate) T);

impl<T: Zeroize> Drop for Secret<T> {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl<T: Zeroize> fmt::Debug for Secret<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

impl<T: Zeroize + AsRef<[u8]>> AsRef<[u8]> for Secret<T> {
    fn as_ref(&self) -> &[u8] {
        self.0.as_ref()
    }
}

pub(crate) fn bearer(token: &str) -> Result<HeaderValue, InvalidHeaderValue> {
    let mut header = String::with_capacity(7 + token.len());
    header.push_str("Bearer ");
    header.push_str(token);
    sensitive_header(Secret(header))
}

fn sensitive_header<T>(owner: Secret<T>) -> Result<HeaderValue, InvalidHeaderValue>
where
    T: Zeroize + AsRef<[u8]> + Send + 'static,
{
    let mut value = HeaderValue::from_maybe_shared(Bytes::from_owner(owner))?;
    value.set_sensitive(true);
    Ok(value)
}

/// A growable response buffer needs to wipe previous allocations too.
/// Ordinary Vec growth can free the previous block inside realloc.
impl Secret<Vec<u8>> {
    pub(crate) fn append(&mut self, bytes: &[u8]) {
        let needed = self.0.len() + bytes.len();
        if needed > self.0.capacity() {
            let mut next = Self(Vec::with_capacity(
                needed.max(self.0.capacity().saturating_mul(2)),
            ));
            next.0.extend_from_slice(&self.0);
            *self = next;
        }
        self.0.extend_from_slice(bytes);
    }
}

/// Wipe the strings of a decoded provider event, including object keys
/// and nested fields that do not get selected for display.
pub(crate) struct Json(pub(crate) serde_json::Value);

impl Drop for Json {
    fn drop(&mut self) {
        use serde_json::Value;
        fn wipe(value: Value) {
            match value {
                Value::String(mut text) => text.zeroize(),
                Value::Array(items) => items.into_iter().for_each(wipe),
                Value::Object(object) => {
                    for (mut key, value) in object {
                        key.zeroize();
                        wipe(value);
                    }
                }
                _ => {}
            }
        }
        wipe(self.0.take());
    }
}

/// What a provider said of a failure, without a key in it that is not xfx's:
/// one that stands before another can quote that one's. xfx's own is looked for
/// by its value ([`error_detail`]), these by their shape.
///
/// JSON stays JSON, for what the refusal means is read out of it: a key that is
/// cut short, as a private one with no end, is looked for to the end of the
/// text, and that is past its string's quote.
pub(crate) fn without_foreign_keys(said: String) -> String {
    let said = Secret(said);
    let masked = crate::trace::mask_secrets(&said.0).into_owned();
    let json = |text: &str| serde_json::from_str(text).map(Json).ok();
    let Some(mut whole) = json(&said.0).filter(|_| json(&masked).is_none()) else {
        return masked;
    };
    mask_strings(&mut whole.0);
    whole.0.to_string()
}

fn mask_strings(value: &mut serde_json::Value) {
    use serde_json::Value;
    match value {
        Value::String(text) => {
            let masked = crate::trace::mask_secrets(text).into_owned();
            drop(Secret(std::mem::replace(text, masked)));
        }
        Value::Array(items) => items.iter_mut().for_each(mask_strings),
        Value::Object(object) => object.values_mut().for_each(mask_strings),
        _ => {}
    }
}

/// Normalize JSON before masking. Otherwise a later JSON decode, e.g.
/// in /credits, can restore a credential written with Unicode escapes.
/// See vercel-labs/fx@1da8221ca src/gateway/chat_completions_protocol.zig:165-190.
pub(crate) fn error_detail(raw: &str, token: &str) -> String {
    const HIDDEN: &str = "[redacted]";
    if token.is_empty() {
        return raw.to_owned();
    }
    if raw.len() > 64 * 1024 || token.len() > 16 * 1024 {
        return "Provider error details exceeded the local limit".to_owned();
    }
    let normalized;
    let text = if raw.contains('\\') && raw.trim_start().starts_with(['{', '[', '"']) {
        let Ok(json) = serde_json::from_str(raw).map(Json) else {
            return HIDDEN.to_owned();
        };
        normalized = Secret(json.0.to_string());
        &normalized.0
    } else {
        raw
    };
    if token.contains(['"', '\\', '\t']) {
        let encoded = Secret(serde_json::to_string(token).expect("string encodes as JSON"));
        let encoded = &encoded.0[1..encoded.0.len() - 1];
        let clean = Secret(text.replace(encoded, HIDDEN));
        return without_start(&clean.0.replace(token, HIDDEN), token);
    }
    without_start(&text.replace(token, HIDDEN), token)
}

/// `text` without the start of `token` where a provider quotes it cut short,
/// by the `...`, `…` or `*` after it: too little for its shape to tell, and of
/// a key with no known shape there is no other sign.
fn without_start(text: &str, token: &str) -> String {
    const LEAST: usize = 8;
    let Some(lead) = token.get(..LEAST) else {
        return text.to_owned();
    };
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(lead) {
        let same = rest[at..]
            .bytes()
            .zip(token.bytes())
            .take_while(|(a, b)| a == b)
            .count();
        let end = (0..=at + same)
            .rev()
            .find(|&end| rest.is_char_boundary(end))
            .unwrap_or(at + LEAST);
        let cut = ["...", "\u{2026}", "*"]
            .iter()
            .any(|mark| rest[end..].starts_with(mark));
        out.push_str(&rest[..at]);
        out.push_str(if cut { "[redacted]" } else { &rest[at..end] });
        rest = &rest[end..];
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    #[test]
    fn a_refusal_that_was_json_is_json_without_its_keys() {
        // In pieces, so that no file here holds the shape of a private key.
        let key = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let body = format!(
            r#"{{"error":{{"type":"insufficient_quota","message":"no {key}\nABCDEF"}},"n":[1,"sk-ant-api03-AAAABBBBCCCCDDDDEEEEFFFF"]}}"#
        );
        let said = without_foreign_keys(body);
        let json: serde_json::Value = serde_json::from_str(&said).expect(&said);
        assert_eq!(json["error"]["type"], "insufficient_quota");
        assert_eq!(json["n"][0], 1);
        assert!(
            !said.contains("ABCDEF") && !said.contains("AAAABBBB"),
            "{said}"
        );
        // What needs none of it is what the provider wrote, to the byte.
        for same in [r#"{ "b": 1, "a": "words" }"#, "no key, no JSON"] {
            assert_eq!(without_foreign_keys(same.to_string()), same);
        }
        assert!(!without_foreign_keys(format!("{key}\nABCDEF")).contains("ABCDEF"));
    }

    /// Inspect the owned bytes *before* deallocation. Reading a freed
    /// allocation to prove it was cleared would be undefined behaviour.
    struct Probe(Vec<u8>, Arc<AtomicBool>);
    impl AsRef<[u8]> for Probe {
        fn as_ref(&self) -> &[u8] {
            &self.0
        }
    }
    impl Zeroize for Probe {
        fn zeroize(&mut self) {
            self.0.as_mut_slice().zeroize();
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            self.1
                .store(self.0.iter().all(|byte| *byte == 0), Ordering::SeqCst);
        }
    }

    #[test]
    fn dropping_the_final_header_or_rejecting_it_wipes_the_owner() {
        let clean = Arc::new(AtomicBool::new(false));
        let owner = |text: &str| Secret(Probe(text.as_bytes().to_vec(), clean.clone()));
        let header = sensitive_header(owner("Bearer fixture-key")).unwrap();
        let last = header.clone();
        drop(header);
        assert!(!clean.load(Ordering::SeqCst));
        assert_eq!(last.as_bytes(), b"Bearer fixture-key");
        drop(last);
        assert!(clean.load(Ordering::SeqCst));
        clean.store(false, Ordering::SeqCst);
        assert!(sensitive_header(owner("Bearer bad\nkey")).is_err());
        assert!(clean.load(Ordering::SeqCst));
    }

    #[test]
    fn a_key_an_error_quotes_cut_short_is_hidden_with_the_whole_one() {
        let key = "local-daemon-key-0042";
        for (raw, shown) in [
            ("no key local-daemon-key-0042.", "no key [redacted]."),
            ("no key local-daemon...", "no key [redacted]..."),
            (
                "no key local-daemon-k\u{2026} here",
                "no key [redacted]\u{2026} here",
            ),
            ("no key local-da****0042", "no key [redacted]****0042"),
            (
                "local-daemon is not running...",
                "local-daemon is not running...",
            ),
            ("no local... key", "no local... key"),
        ] {
            assert_eq!(error_detail(raw, key), shown);
        }
        assert_eq!(error_detail("a short... one", "short1"), "a short... one");
    }

    #[test]
    fn a_bearer_is_transmitted_verbatim_but_never_formatted() {
        let header = bearer("fixture-key").unwrap();
        assert_eq!(header.as_bytes(), b"Bearer fixture-key");
        assert!(header.is_sensitive());
        assert!(!format!("{header:?}").contains("fixture-key"));
        assert!(!format!("{:?}", Secret("fixture-key".to_owned())).contains("fixture-key"));
    }
}
