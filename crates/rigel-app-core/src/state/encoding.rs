//! Percent-encoding helpers for params stored in wire form.
//!
//! `Request.params` hold keys and values exactly as they appear in a URL.
//! Rows are only ever re-encoded when the user types into a table cell
//! ([`normalize_wire`]); rows that are not touched are never rewritten.

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// Length of the `{{name}}` span starting at `s[0]`, if `s` starts with one.
fn var_span_len(s: &[u8]) -> Option<usize> {
    if !s.starts_with(b"{{") {
        return None;
    }
    let end = s[2..].windows(2).position(|w| w == b"}}")?;
    let inner = &s[2..2 + end];
    if inner.is_empty() || inner.windows(2).any(|w| w == b"{{") || inner.contains(&b'}') {
        return None;
    }
    Some(end + 4)
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// Characters kept as-is in a query component (RFC 3986 unreserved plus the
/// sub-delims that are not component separators).
fn is_wire_safe(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'_'
                | b'.'
                | b'~'
                | b'!'
                | b'$'
                | b'\''
                | b'('
                | b')'
                | b'*'
                | b','
                | b';'
                | b':'
                | b'@'
                | b'/'
                | b'?'
                | b'+'
        )
}

/// Make user-typed text safe to store as a wire-form key or value.
///
/// Existing `%XX` escapes and `{{variables}}` are kept, characters that would
/// break the query (space, `&`, `=`, `#`, non-ASCII, ...) are percent-encoded.
/// Idempotent: `normalize_wire(normalize_wire(x)) == normalize_wire(x)`.
pub fn normalize_wire(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < b.len() {
        if let Some(n) = var_span_len(&b[i..]) {
            out.push_str(&s[i..i + n]);
            i += n;
            continue;
        }
        let c = b[i];
        if c == b'%' && i + 2 < b.len() && is_hex(b[i + 1]) && is_hex(b[i + 2]) {
            out.push_str(&s[i..i + 3]);
            i += 3;
        } else if is_wire_safe(c) {
            out.push(c as char);
            i += 1;
        } else {
            out.push('%');
            out.push(HEX[(c >> 4) as usize] as char);
            out.push(HEX[(c & 15) as usize] as char);
            i += 1;
        }
    }
    out
}

/// Percent-decode a wire-form component for display. `+` is left alone (it is
/// ambiguous between a space and a plus), invalid escapes are kept literally,
/// and `{{variables}}` are never touched.
pub fn decode_wire(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if let Some(n) = var_span_len(&b[i..]) {
            out.extend_from_slice(&b[i..i + n]);
            i += n;
            continue;
        }
        if b[i] == b'%' && i + 2 < b.len() && is_hex(b[i + 1]) && is_hex(b[i + 2]) {
            let hi = (b[i + 1] as char).to_digit(16).unwrap_or(0) as u8;
            let lo = (b[i + 2] as char).to_digit(16).unwrap_or(0) as u8;
            out.push(hi << 4 | lo);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
