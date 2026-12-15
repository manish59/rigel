//! The textual forms a known secret value takes in output, shared by every
//! masker (CLI and MCP output, run history, stored responses, HAR, runner
//! reports) so they cannot drift apart (RIGEL-AUDIT-030).

/// Every form `secret` can take once a request, a server echo, a script or a
/// report writer has encoded it: raw; JSON-escaped (also with `\/`, and with
/// non-ASCII as `\uXXXX`); percent-encoded the strict way (`%20`), as a form
/// (`+`), as `encodeURIComponent` does and as a URL query and path carry it
/// (WHATWG sets, so `"` and `'` are encoded but `/`, `+` and `=` are not);
/// `\u`-escaped; HTML/XML-escaped (`&#39;`, `&#x27;` and `&apos;` for `'`).
/// Hex digits are uppercase. Deduplicated and longest first, so replacing
/// them in order never leaves part of a longer form behind.
pub fn secret_forms(secret: &str) -> Vec<String> {
    let json = json_escape(secret);
    let json_ascii = u_escape(&json, true);
    let candidates = [
        secret.to_owned(),
        json.replace('/', "\\/"),
        json_ascii.replace('/', "\\/"),
        upper_hex_escapes(&json_ascii),
        json_ascii,
        json,
        pct(secret, |b| UNRESERVED.contains(&b), "%20"),
        pct(secret, |b| UNRESERVED.contains(&b), "+"),
        pct(secret, |b| b"-_.*".contains(&b), "+"),
        pct(secret, |b| b"-_.!~*'()".contains(&b), "%20"),
        pct(secret, |b| !QUERY_SET.contains(&b), "%20"),
        pct(secret, |b| !PATH_SET.contains(&b), "%20"),
        u_escape(secret, false),
        u_escape(secret, true),
        html(secret, "&#39;"),
        html(secret, "&#x27;"),
        html(secret, "&apos;"),
    ];
    let mut out: Vec<String> = Vec::with_capacity(candidates.len());
    for c in candidates {
        if !c.is_empty() && !out.contains(&c) {
            out.push(c);
        }
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.len()));
    out
}

/// RFC 3986 unreserved punctuation (letters and digits are always kept).
const UNRESERVED: &[u8] = b"-_.~";
/// WHATWG query percent-encode set (special schemes): ASCII bytes encoded in
/// a URL query, besides controls, space and non-ASCII.
const QUERY_SET: &[u8] = b"\"#<>'";
/// WHATWG path percent-encode set.
const PATH_SET: &[u8] = b"\"#<>?`{}";

/// Percent-encode `s`: letters, digits and bytes `keep` accepts stay, space
/// becomes `space`, everything else (controls, non-ASCII) becomes `%XX`.
fn pct(s: &str, keep: impl Fn(u8) -> bool, space: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b == b' ' {
            out.push_str(space);
        } else if b.is_ascii_alphanumeric() || (b.is_ascii_graphic() && keep(b)) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// JSON string contents (without the quotes).
fn json_escape(s: &str) -> String {
    let q = serde_json::to_string(s).unwrap_or_default();
    q.get(1..q.len().saturating_sub(1))
        .unwrap_or_default()
        .to_owned()
}

/// `\uXXXX` escapes (lowercase hex). `only_non_ascii` keeps ASCII as is
/// (Python's `ensure_ascii`); otherwise every non-alphanumeric char is escaped.
fn u_escape(s: &str, only_non_ascii: bool) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for c in s.chars() {
        let keep = if only_non_ascii {
            c.is_ascii()
        } else {
            c.is_ascii_alphanumeric()
        };
        if keep {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for u in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    out
}

/// HTML/XML text escaping with `apos` for `'`.
fn html(s: &str, apos: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str(apos),
            c => out.push(c),
        }
    }
    out
}

/// `\u00fc` → `\u00FC` (Java and .NET escape with uppercase hex).
fn upper_hex_escapes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find("\\u") {
        out.push_str(&rest[..i + 2]);
        let hex_end = (i + 6).min(rest.len());
        out.push_str(&rest[i + 2..hex_end].to_ascii_uppercase());
        rest = &rest[hex_end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has(forms: &[String], f: &str) -> bool {
        forms.iter().any(|x| x == f)
    }

    #[test]
    fn alphanumeric_values_have_one_form() {
        assert_eq!(secret_forms("tok123abcXyz"), vec!["tok123abcXyz"]);
    }

    #[test]
    fn covers_every_encoding() {
        let f = secret_forms("p@ss/w+rd=%2F\"q' x");
        for want in [
            "p@ss/w+rd=%2F\"q' x",
            r#"p@ss/w+rd=%2F\"q' x"#,
            r#"p@ss\/w+rd=%2F\"q' x"#,
            "p%40ss%2Fw%2Brd%3D%252F%22q%27%20x",
            "p%40ss%2Fw%2Brd%3D%252F%22q%27+x",
            "p%40ss%2Fw%2Brd%3D%252F%22q'%20x",
            // What `url` puts in a query and in a path.
            "p@ss/w+rd=%2F%22q%27%20x",
            "p@ss/w+rd=%2F%22q'%20x",
            "p@ss/w+rd=%2F&quot;q&#39; x",
            "p@ss/w+rd=%2F&quot;q&#x27; x",
            "p@ss/w+rd=%2F&quot;q&apos; x",
        ] {
            assert!(has(&f, want), "{want} missing from {f:#?}");
        }
    }

    #[test]
    fn non_ascii_forms() {
        let f = secret_forms("ünï-x");
        for want in ["ünï-x", r"ünï-x", r"ünï-x", "%C3%BCn%C3%AF-x"] {
            assert!(has(&f, want), "{want} missing from {f:#?}");
        }
    }

    #[test]
    fn query_form_matches_the_url_crate() {
        // WHATWG query and path sets (checked against the `url` crate in
        // rigel-engine's `run_store::responses` tests).
        let f = secret_forms("a b\"<>'`{}?/+=");
        assert!(has(&f, "a%20b%22%3C%3E%27`{}?/+="), "{f:#?}");
        assert!(has(&f, "a%20b%22%3C%3E'%60%7B%7D%3F/+="), "{f:#?}");
    }
}
