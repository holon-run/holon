//! Bounded diagnostic text derived from an untrusted `events/stream` JSON-RPC
//! `error.message`.
//!
//! The raw message never leaves this module as-is: it is reduced to a single
//! line, common credentials are masked, and only then is the result
//! truncated. Masking is best effort and cannot recognise unmarked secrets.

use crate::mcp::subscriptions::MAX_LAST_ERROR_CHARS;

/// Upper bound for the diagnostic, truncation marker included. The fixed
/// summary in front of it is not counted.
pub(super) const MAX_ERROR_MESSAGE_CHARS: usize = 200;

/// Labels the diagnostic at the end of the fixed summary inside `last_error`.
pub(super) const DIAGNOSTIC_SEPARATOR: &str = ", message=";

const TRUNCATION_MARKER: &str = "...";
const REDACTED: &str = "[REDACTED]";
const MAX_KEY_LOOKBACK_BYTES: usize = 64;

/// Key fragments (after `normalize_key`) whose assigned value is treated as a
/// credential wherever an assignment appears.
const SENSITIVE_KEY_MARKERS: &[&str] = &[
    "token",
    "secret",
    "password",
    "passwd",
    "credential",
    "authorization",
    "apikey",
    "accesskey",
    "privatekey",
];

/// Key fragments that are credential-bearing only as URL query parameters.
const URL_QUERY_KEY_MARKERS: &[&str] = &["key", "sig"];

/// Reduce an untrusted `error.message` to at most `max_chars` characters.
/// Returns `None` when nothing legible remains, so callers keep the fixed
/// summary unchanged.
pub(super) fn sanitize(raw: Option<&str>, max_chars: usize) -> Option<String> {
    let single_line = single_line(raw?);
    let redacted = mask_credentials(&single_line);
    let bounded = truncate(redacted, max_chars);
    (!bounded.is_empty()).then_some(bounded)
}

/// Collapse control characters and whitespace into single spaces, drop
/// invisible format characters, and keep the text on one line.
fn single_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if is_format(c) {
            continue;
        }
        if c.is_control() || c.is_whitespace() {
            pending_space |= !out.is_empty();
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

/// Unicode `Cf` format characters: zero-width and bidi controls, byte order
/// mark, and tag characters. They are invisible in diagnostics and carry no
/// operator-visible value.
fn is_format(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

fn mask_credentials(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let masked = if bytes[i].is_ascii_alphabetic() {
            mask_bearer(text, i)
        } else {
            None
        }
        .or_else(|| match bytes[i] {
            b'=' | b':' => mask_assignment(text, i),
            _ => None,
        })
        .or_else(|| mask_url_userinfo(text, i));
        match masked {
            Some((replacement, end)) => {
                out.push_str(&replacement);
                i = end;
            }
            None => {
                let c = text[i..].chars().next().expect("char boundary");
                out.push(c);
                i += c.len_utf8();
            }
        }
    }
    out
}

/// `Bearer <token>`: keep the scheme, replace the token.
fn mask_bearer(text: &str, at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if at > 0 && is_word_byte(bytes[at - 1]) {
        return None;
    }
    if !text[at..]
        .get(..6)
        .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
    {
        return None;
    }
    let mut token_start = at + 6;
    while token_start < bytes.len() && bytes[token_start] == b' ' {
        token_start += 1;
    }
    let token_end = value_end(bytes, token_start, false)?;
    Some((format!("{}{REDACTED}", &text[at..token_start]), token_end))
}

/// `<sensitive key><sep><value>`: keep the key and separator, replace the
/// value. Quoted values keep their quotes.
fn mask_assignment(text: &str, sep_at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let mut key_end = sep_at;
    while key_end > 0 && bytes[key_end - 1] == b' ' {
        key_end -= 1;
    }
    if key_end > 0 && matches!(bytes[key_end - 1], b'"' | b'\'') {
        key_end -= 1;
    }
    let mut key_start = key_end;
    let floor = key_end.saturating_sub(MAX_KEY_LOOKBACK_BYTES);
    while key_start > floor && is_key_byte(bytes[key_start - 1]) {
        key_start -= 1;
    }
    let key = normalize_key(&text[key_start..key_end]);
    if key.is_empty() || !is_sensitive_key(&key, in_url_query(text, key_start)) {
        return None;
    }
    let mut value_start = sep_at + 1;
    while value_start < bytes.len() && bytes[value_start] == b' ' {
        value_start += 1;
    }
    let opening_quote = matches!(bytes.get(value_start), Some(b'"') | Some(b'\''));
    let value_end = value_end(bytes, value_start, bytes[sep_at] == b':')?;
    let mut replacement = text[sep_at..value_start].to_owned();
    if opening_quote {
        replacement.push(bytes[value_start] as char);
    }
    replacement.push_str(REDACTED);
    if opening_quote && value_end > value_start + 1 && bytes[value_end - 1] == bytes[value_start] {
        replacement.push(bytes[value_start] as char);
    }
    Some((replacement, value_end))
}

/// `scheme://<userinfo>@host`: replace the userinfo, which commonly holds
/// `user:password`.
fn mask_url_userinfo(text: &str, at: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    if bytes.get(at) != Some(&b':')
        || bytes.get(at + 1) != Some(&b'/')
        || bytes.get(at + 2) != Some(&b'/')
    {
        return None;
    }
    let word_end = text[at..]
        .find(' ')
        .map_or(bytes.len(), |offset| at + offset);
    let mut cursor = at + 3;
    while cursor < word_end && !matches!(bytes[cursor], b'/' | b'?' | b'#' | b'@') {
        cursor += 1;
    }
    if cursor >= word_end || bytes[cursor] != b'@' || cursor == at + 3 {
        return None;
    }
    Some((format!("://{REDACTED}@"), cursor + 1))
}

/// End index (exclusive) of a value that starts at `start`: the closing quote
/// for quoted values, otherwise the next delimiter. A value following `:`
/// runs to the next clause boundary so `Authorization: Bearer <token>` is
/// masked as a whole.
fn value_end(bytes: &[u8], start: usize, to_clause: bool) -> Option<usize> {
    let first = *bytes.get(start)?;
    if matches!(first, b'"' | b'\'') {
        return Some(
            bytes[start + 1..]
                .iter()
                .position(|b| *b == first)
                .map_or(bytes.len(), |offset| start + 1 + offset + 1),
        );
    }
    let end = (start..bytes.len())
        .find(|i| is_delimiter(bytes[*i], to_clause))
        .unwrap_or(bytes.len());
    (end > start).then_some(end)
}

/// `&` ends a value so one masked URL query parameter does not swallow the
/// rest of the query string.
fn is_delimiter(b: u8, to_clause: bool) -> bool {
    matches!(b, b',' | b';' | b'"' | b'\'' | b'}' | b']' | b')')
        || (!to_clause && matches!(b, b' ' | b'&'))
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b' ')
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

/// Lowercase and drop separator characters so `api_key`, `api-key`, and
/// `api key` compare equal.
fn normalize_key(key: &str) -> String {
    key.bytes()
        .filter(|b| !matches!(b, b'_' | b'-' | b'.' | b' '))
        .map(|b| b.to_ascii_lowercase() as char)
        .collect()
}

fn is_sensitive_key(key: &str, url_query: bool) -> bool {
    SENSITIVE_KEY_MARKERS
        .iter()
        .any(|marker| key.contains(marker))
        || (url_query
            && URL_QUERY_KEY_MARKERS
                .iter()
                .any(|marker| key.contains(marker)))
}

/// Whether the key at `key_start` sits in the query part of a URL.
fn in_url_query(text: &str, key_start: usize) -> bool {
    let head = &text[..key_start];
    let word_start = head.rfind(' ').map_or(0, |offset| offset + 1);
    let word = &head[word_start..];
    match (word.find("://"), word.rfind('?')) {
        (Some(scheme), Some(query)) => query > scheme,
        _ => false,
    }
}

/// Cut to `max_chars` characters, ending with the truncation marker and
/// never splitting a redaction marker.
fn truncate(text: String, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text;
    }
    let marker_chars = TRUNCATION_MARKER.chars().count();
    if max_chars <= marker_chars {
        return TRUNCATION_MARKER.chars().take(max_chars).collect();
    }
    let keep = max_chars - marker_chars;
    let mut cut = text
        .char_indices()
        .nth(keep)
        .map_or(text.len(), |(idx, _)| idx);
    cut -= partial_redaction_suffix_len(&text[..cut]);
    let mut out = String::with_capacity(cut + TRUNCATION_MARKER.len());
    out.push_str(&text[..cut]);
    out.push_str(TRUNCATION_MARKER);
    out
}

/// Length of the longest suffix of `head` that is a proper prefix of the
/// redaction marker, so a marker starting at the cut is dropped rather than
/// left half printed. `head` ends on a character boundary and the marker is
/// ASCII, so byte prefixes are character prefixes.
fn partial_redaction_suffix_len(head: &str) -> usize {
    (1..REDACTED.len())
        .rev()
        .find(|len| head.ends_with(&REDACTED[..*len]))
        .unwrap_or(0)
}

#[cfg(all(test, holon_lib_test_shard = "d"))]
mod tests;
