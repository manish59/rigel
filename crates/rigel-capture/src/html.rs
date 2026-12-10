//! Safe HTML for the mail preview.
//!
//! Captured mail is untrusted: it comes from the app under test, which may echo
//! user input into templates. [`sanitize_html`] keeps an allow-list of layout
//! tags and attributes and drops everything that can run code, submit data or
//! load content: `script`, `style` blocks, frames, objects, forms, event
//! handlers, `javascript:` and other non-web URLs. Remote images and CSS
//! `url(...)` are removed unless the caller asks for them. [`preview_document`]
//! wraps the result in a page whose Content-Security-Policy blocks the same
//! things again, so a sanitizer gap does not become a remote load.

/// Elements dropped together with everything inside them.
const DROP_WITH_CONTENT: &[&str] = &[
    "script", "style", "iframe", "frame", "frameset", "object", "embed", "applet", "noscript",
    "noembed", "noframes", "template", "svg", "math", "head", "title", "textarea", "select", "xmp",
    "audio", "video", "canvas", "button",
];

/// Elements kept (their attributes are filtered).
const ALLOWED_TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "article",
    "b",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "br",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "dd",
    "del",
    "details",
    "dfn",
    "div",
    "dl",
    "dt",
    "em",
    "figcaption",
    "figure",
    "font",
    "footer",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "i",
    "img",
    "ins",
    "kbd",
    "label",
    "li",
    "main",
    "mark",
    "nav",
    "ol",
    "p",
    "pre",
    "q",
    "s",
    "samp",
    "section",
    "small",
    "span",
    "strike",
    "strong",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "tfoot",
    "th",
    "thead",
    "time",
    "tr",
    "tt",
    "u",
    "ul",
    "wbr",
];

/// Attributes kept on any allowed element (URLs and `style` are checked separately).
const ALLOWED_ATTRS: &[&str] = &[
    "align",
    "alt",
    "bgcolor",
    "border",
    "cellpadding",
    "cellspacing",
    "class",
    "color",
    "colspan",
    "dir",
    "face",
    "height",
    "lang",
    "rowspan",
    "size",
    "span",
    "start",
    "title",
    "type",
    "valign",
    "width",
];

/// Sanitized HTML and how many remote references were removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sanitized {
    /// The safe markup (a fragment).
    pub html: String,
    /// Remote images, backgrounds and CSS `url(...)` removed (0 when allowed).
    pub blocked_remote: usize,
}

/// Keep layout markup only. With `allow_remote` false (the default in the UI) no
/// `http(s)` image, background or CSS `url(...)` survives.
pub fn sanitize_html(html: &str, allow_remote: bool) -> Sanitized {
    let mut out = String::with_capacity(html.len());
    let mut blocked = 0usize;
    let mut rest = html;
    while let Some(lt) = rest.find('<') {
        push_text(&mut out, &rest[..lt]);
        rest = &rest[lt..];
        if let Some(after) = rest.strip_prefix("<!--") {
            rest = after.find("-->").map_or("", |e| &after[e + 3..]);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            rest = rest.find('>').map_or("", |e| &rest[e + 1..]);
            continue;
        }
        let closing = rest.starts_with("</");
        let name_start = if closing { 2 } else { 1 };
        if !rest[name_start..].starts_with(|c: char| c.is_ascii_alphabetic()) {
            out.push_str("&lt;");
            rest = &rest[1..];
            continue;
        }
        let Some(end) = tag_end(rest) else {
            // An unterminated tag: drop the rest rather than guess.
            rest = "";
            break;
        };
        let inner = &rest[name_start..end];
        rest = &rest[end + 1..];
        let name_len = inner
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(inner.len());
        let name = inner[..name_len].to_ascii_lowercase();
        if !closing && DROP_WITH_CONTENT.contains(&name.as_str()) {
            rest = skip_element(rest, &name);
            continue;
        }
        if !ALLOWED_TAGS.contains(&name.as_str()) {
            continue;
        }
        if closing {
            out.push_str("</");
            out.push_str(&name);
            out.push('>');
            continue;
        }
        out.push('<');
        out.push_str(&name);
        for (k, v) in parse_attrs(&inner[name_len..]) {
            match keep_attr(&name, &k, &v, allow_remote) {
                Keep::Yes => push_attr(&mut out, &k, &v),
                Keep::No => {}
                Keep::Blocked => {
                    blocked += 1;
                    if k == "src" {
                        push_attr(&mut out, "data-rigel-blocked", "remote image");
                    }
                }
            }
        }
        if name == "a" {
            push_attr(&mut out, "rel", "noopener noreferrer");
            push_attr(&mut out, "target", "_blank");
        }
        out.push('>');
    }
    push_text(&mut out, rest);
    Sanitized {
        html: out,
        blocked_remote: blocked,
    }
}

/// A standalone preview page: sanitized markup under a Content-Security-Policy
/// that forbids scripts, frames, forms and (unless allowed) every remote load.
pub fn preview_document(html: &str, allow_remote: bool) -> (String, usize) {
    let s = sanitize_html(html, allow_remote);
    let img = if allow_remote {
        "data: http: https:"
    } else {
        "data:"
    };
    let note = if allow_remote {
        "remote images allowed".to_owned()
    } else if s.blocked_remote > 0 {
        format!("{} remote item(s) blocked", s.blocked_remote)
    } else {
        "no remote content".to_owned()
    };
    let doc = format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\">\n\
         <meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src {img}; \
         style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'\">\n\
         <meta name=\"referrer\" content=\"no-referrer\">\n\
         <title>Rigel mail preview</title></head><body>\n\
         <div style=\"font:12px sans-serif;background:#f3f3f3;color:#555;padding:6px 10px;\
         margin:0 0 12px;border-bottom:1px solid #ddd\">Rigel mail preview: sanitized, \
         scripts removed, {note}.</div>\n{}\n</body></html>\n",
        s.html
    );
    (doc, s.blocked_remote)
}

enum Keep {
    Yes,
    No,
    Blocked,
}

fn keep_attr(tag: &str, k: &str, v: &str, allow_remote: bool) -> Keep {
    if k.starts_with("on") {
        return Keep::No;
    }
    match k {
        "href" if tag == "a" => {
            if safe_link(v) {
                Keep::Yes
            } else {
                Keep::No
            }
        }
        "src" if tag == "img" => image_url(v, allow_remote),
        "background" => image_url(v, allow_remote),
        "style" => style(v, allow_remote),
        _ if ALLOWED_ATTRS.contains(&k) => Keep::Yes,
        _ => Keep::No,
    }
}

/// The URL with whitespace and control characters removed, lowercased.
fn normalized(v: &str) -> String {
    v.chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn safe_link(v: &str) -> bool {
    let n = normalized(v);
    ["http:", "https:", "mailto:", "tel:"]
        .iter()
        .any(|s| n.starts_with(s))
        || n.starts_with('#')
}

fn image_url(v: &str, allow_remote: bool) -> Keep {
    let n = normalized(v);
    let data_image = ["png", "gif", "jpeg", "jpg", "webp"]
        .iter()
        .any(|t| n.starts_with(&format!("data:image/{t}")));
    if data_image {
        Keep::Yes
    } else if n.starts_with("http:") || n.starts_with("https:") || n.starts_with("//") {
        if allow_remote {
            Keep::Yes
        } else {
            Keep::Blocked
        }
    } else {
        Keep::No
    }
}

fn style(v: &str, allow_remote: bool) -> Keep {
    let n = normalized(v);
    let hostile = [
        "expression",
        "javascript",
        "behavior",
        "-moz-binding",
        "@import",
        "\\",
    ]
    .iter()
    .any(|b| n.contains(b));
    if hostile {
        Keep::No
    } else if n.contains("url(") {
        // Only a remote web URL is worth keeping, and only when remote loads are on.
        let remote_only = n.split("url(").skip(1).all(|u| {
            let u = u.trim_start_matches(['\'', '"']);
            u.starts_with("http:") || u.starts_with("https:")
        });
        if allow_remote && remote_only {
            Keep::Yes
        } else {
            Keep::Blocked
        }
    } else {
        Keep::Yes
    }
}

/// Index of the `>` closing the tag that starts at `s[0] == '<'`, honouring quotes.
fn tag_end(s: &str) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices().skip(1) {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(c),
            (None, '>') => return Some(i),
            _ => {}
        }
    }
    None
}

/// The text after the end tag of `name` (case-insensitive), or "" when it never ends.
fn skip_element<'a>(rest: &'a str, name: &str) -> &'a str {
    let lower = rest.to_ascii_lowercase();
    let close = format!("</{name}");
    let mut from = 0;
    while let Some(i) = lower[from..].find(&close) {
        let at = from + i;
        let after = &lower[at + close.len()..];
        // `</scriptx>` is not the end of `<script>`.
        if after.starts_with(|c: char| c == '>' || c.is_ascii_whitespace() || c == '/') {
            return rest[at..].find('>').map_or("", |g| &rest[at + g + 1..]);
        }
        from = at + close.len();
    }
    ""
}

/// Attributes as (lowercase name, decoded value). Malformed bits are skipped.
fn parse_attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        let start = i;
        while i < b.len() && !b[i].is_ascii_whitespace() && !matches!(b[i], b'=' | b'/' | b'>') {
            i += 1;
        }
        if start == i {
            i += 1;
            continue;
        }
        let name = s[start..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                let vs = i + 1;
                let ve = s[vs..].find(q as char).map_or(s.len(), |e| vs + e);
                value = decode_entities(&s[vs..ve]);
                i = (ve + 1).min(b.len());
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() {
                    i += 1;
                }
                value = decode_entities(&s[vs..i]);
            }
        }
        if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            out.push((name, value));
        }
    }
    out
}

fn push_attr(out: &mut String, k: &str, v: &str) {
    out.push(' ');
    out.push_str(k);
    out.push_str("=\"");
    for c in v.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Text between tags: kept as written (entities included); a stray `>` is escaped.
fn push_text(out: &mut String, t: &str) {
    for c in t.chars() {
        if c == '>' {
            out.push_str("&gt;");
        } else {
            out.push(c);
        }
    }
}

/// Decode the common named entities and numeric references.
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        rest = &rest[amp..];
        let decoded = rest.find(';').filter(|e| *e <= 10).and_then(|e| {
            let ent = &rest[1..e];
            let ch = match ent {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "colon" => Some(':'),
                "tab" => Some('\t'),
                "newline" => Some('\n'),
                _ => ent
                    .strip_prefix('#')
                    .and_then(|n| match n.strip_prefix(['x', 'X']) {
                        Some(h) => u32::from_str_radix(h, 16).ok(),
                        None => n.parse().ok(),
                    })
                    .and_then(char::from_u32),
            }?;
            Some((ch, e + 1))
        });
        match decoded {
            Some((ch, used)) => {
                out.push(ch);
                rest = &rest[used..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// A file name that is safe to offer in a save dialog: no directories, no
/// control or reserved characters, no leading dots; `attachment-<n>` when empty.
pub fn safe_file_name(name: Option<&str>, index: usize) -> String {
    let base = name
        .unwrap_or_default()
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default();
    let mut clean: String = base
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    clean = clean
        .trim()
        .trim_start_matches('.')
        .trim_end_matches(['.', ' '])
        .to_owned();
    if clean.chars().count() > 120 {
        clean = clean.chars().take(120).collect();
    }
    if clean.is_empty() {
        format!("attachment-{}", index + 1)
    } else {
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(h: &str) -> String {
        sanitize_html(h, false).html
    }

    #[test]
    fn scripts_handlers_and_frames_are_removed() {
        let h = clean(
            "<p onclick=\"steal()\">Hi<script>alert(1)</script></p>\
             <iframe src=\"https://evil.test\"></iframe><SCRIPT type=x>bad()</SCRIPT >ok\
             <img src=x onerror=alert(1)><form action=/x><input name=a></form>",
        );
        assert!(!h.to_lowercase().contains("script"), "{h}");
        assert!(!h.contains("onclick") && !h.contains("onerror"), "{h}");
        assert!(!h.contains("iframe") && !h.contains("form") && !h.contains("input"));
        assert!(h.contains("<p>Hi</p>") && h.contains("ok"), "{h}");
    }

    #[test]
    fn dangerous_urls_are_dropped() {
        let h = clean(
            "<a href=\"jav&#x09;ascript:alert(1)\">a</a><a href=' JAVASCRIPT:x'>b</a>\
             <a href=\"data:text/html,x\">c</a><a href=\"https://app.test/v?a=1&amp;b=2\">d</a>",
        );
        assert!(!h.to_lowercase().contains("javascript"), "{h}");
        assert!(!h.contains("data:text"), "{h}");
        assert!(h.contains("href=\"https://app.test/v?a=1&amp;b=2\""), "{h}");
        assert!(h.contains("rel=\"noopener noreferrer\""));
    }

    #[test]
    fn remote_images_are_blocked_by_default() {
        let src = "<img src=\"https://tracker.test/p.gif\" alt=\"logo\">\
                   <td background=\"http://x.test/bg.png\" style=\"color:red\">\
                   <div style=\"background:url(https://x.test/a.png)\">t</div>\
                   <img src=\"data:image/png;base64,AAAA\">";
        let s = sanitize_html(src, false);
        assert_eq!(s.blocked_remote, 3, "{}", s.html);
        assert!(!s.html.contains("tracker.test") && !s.html.contains("x.test"));
        assert!(s.html.contains("data:image/png"));
        assert!(s.html.contains("style=\"color:red\""));
        let allowed = sanitize_html(src, true);
        assert_eq!(allowed.blocked_remote, 0);
        assert!(allowed.html.contains("https://tracker.test/p.gif"));
    }

    #[test]
    fn hostile_css_is_dropped_even_when_remote_is_allowed() {
        let s = sanitize_html(
            "<div style=\"width:expression(alert(1))\">a</div>\
             <div style=\"background:url(javascript:x)\">b</div>",
            true,
        );
        assert!(!s.html.contains("style"), "{}", s.html);
    }

    #[test]
    fn markup_tricks_do_not_survive() {
        let h = clean("<<script>x</script>b> <a href=\"x\"onmouseover=y>t</a> <!-- <script> -->");
        assert!(!h.contains("<script") && !h.contains("onmouseover"), "{h}");
        assert!(clean("<p title=\"a>b\">x</p>").contains("title=\"a&gt;b\""));
        assert_eq!(clean("<script>never closed"), "");
        assert_eq!(clean("1 < 2"), "1 &lt; 2");
    }

    #[test]
    fn preview_has_a_strict_policy() {
        let (doc, blocked) = preview_document("<img src=https://t.test/x>", false);
        assert_eq!(blocked, 1);
        assert!(doc.contains("default-src 'none'; img-src data:;"));
        assert!(doc.contains("1 remote item(s) blocked"));
        let (doc, _) = preview_document("<p>x</p>", true);
        assert!(doc.contains("img-src data: http: https:"));
    }

    #[test]
    fn attachment_names_are_safe() {
        assert_eq!(safe_file_name(Some("../../etc/passwd"), 0), "passwd");
        assert_eq!(safe_file_name(Some("C:\\x\\in:v?.pdf"), 0), "in_v_.pdf");
        assert_eq!(safe_file_name(Some(".."), 2), "attachment-3");
        assert_eq!(safe_file_name(None, 0), "attachment-1");
        assert_eq!(safe_file_name(Some(".bashrc"), 0), "bashrc");
    }
}
