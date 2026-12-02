//! Response Preview: images via gpui `img`, HTML as readable text plus an
//! "Open in browser" action (scripts disabled by a CSP meta tag).
//!
//! Routing ([`classify`]) and HTML extraction ([`html_to_text`]) are pure
//! and unit tested.

use std::path::PathBuf;
use std::sync::Arc;

use gpui::prelude::*;
use gpui::{Context, FontWeight, Image, ImageFormat, IntoElement, ObjectFit, Window, div, img};

use crate::exec::{Resp, runtime};
use crate::theme::{font, pal, radius, s};
use crate::ui::empty_state;

/// HTML larger than this is cut before text extraction.
const MAX_HTML_BYTES: usize = 2 * 1024 * 1024;

/// What the Preview view can show for a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewKind {
    /// A raster or vector image.
    Image(ImageFormat),
    /// An HTML document.
    Html,
}

fn essence(ct: &str) -> String {
    ct.split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn sniff_image(body: &[u8]) -> Option<ImageFormat> {
    if body.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if body.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else if body.starts_with(b"GIF87a") || body.starts_with(b"GIF89a") {
        Some(ImageFormat::Gif)
    } else if body.len() > 12 && &body[..4] == b"RIFF" && &body[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else {
        None
    }
}

/// Decide how to preview a response from its `Content-Type` and body bytes.
pub fn classify(content_type: Option<&str>, body: &[u8]) -> Option<PreviewKind> {
    let ct = content_type.map(essence).unwrap_or_default();
    match ct.as_str() {
        "image/png" => Some(PreviewKind::Image(ImageFormat::Png)),
        "image/jpeg" | "image/jpg" => Some(PreviewKind::Image(ImageFormat::Jpeg)),
        "image/gif" => Some(PreviewKind::Image(ImageFormat::Gif)),
        "image/webp" => Some(PreviewKind::Image(ImageFormat::Webp)),
        "image/svg+xml" => Some(PreviewKind::Image(ImageFormat::Svg)),
        "text/html" | "application/xhtml+xml" => Some(PreviewKind::Html),
        "" | "application/octet-stream" => sniff_image(body).map(PreviewKind::Image),
        _ => None,
    }
}

/// Preview kind of a finished response.
pub fn kind_of(r: &Resp) -> Option<PreviewKind> {
    let ct = r
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str());
    classify(ct, &r.body)
}

fn decode_entity(e: &str) -> Option<char> {
    match e {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => {
            let n = e.strip_prefix('#')?;
            let code = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(code)
        }
    }
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let at = lower.find(&format!("{name}="))? + name.len() + 1;
    let rest = &tag[at..];
    let mut chars = rest.chars();
    match chars.next()? {
        q @ ('"' | '\'') => {
            let inner = &rest[1..];
            inner.find(q).map(|e| inner[..e].to_owned())
        }
        _ => Some(
            rest.split(|c: char| c.is_whitespace() || c == '>')
                .next()
                .unwrap_or("")
                .to_owned(),
        ),
    }
}

/// Reduce HTML to readable text: headings as `#` lines, paragraphs and list
/// items on their own lines, links as `text (url)`. `script`, `style`,
/// `head` content and comments are dropped; entities are decoded.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 3);
    let mut skip: Option<&'static str> = None;
    let mut href: Vec<Option<String>> = Vec::new();
    let mut pending_space = false;
    let b = html.as_bytes();
    let mut i = 0;
    let newline = |out: &mut String, blank: bool| {
        let t = out.trim_end_matches(' ').len();
        out.truncate(t);
        if out.is_empty() {
            return;
        }
        let want = if blank { "\n\n" } else { "\n" };
        let have = out.chars().rev().take_while(|c| *c == '\n').count();
        for _ in have..want.len() {
            out.push('\n');
        }
    };
    while i < b.len() {
        if b[i] == b'<' {
            if html[i..].starts_with("<!--") {
                i = html[i..].find("-->").map_or(b.len(), |e| i + e + 3);
                continue;
            }
            let end = html[i..].find('>').map_or(b.len(), |e| i + e + 1);
            let tag = &html[i + 1..end.saturating_sub(1).max(i + 1)];
            i = end;
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric())
                .collect::<String>()
                .to_ascii_lowercase();
            if let Some(s) = skip {
                if closing && name == s {
                    skip = None;
                }
                continue;
            }
            match (name.as_str(), closing) {
                ("script", false) => skip = Some("script"),
                ("style", false) => skip = Some("style"),
                ("head", false) => skip = Some("head"),
                ("br", _) => newline(&mut out, false),
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6", false) => {
                    newline(&mut out, true);
                    let level = name.as_bytes()[1] - b'0';
                    out.push_str(&"#".repeat(level as usize));
                    out.push(' ');
                }
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p" | "table" | "ul" | "ol", true) => {
                    newline(&mut out, true)
                }
                ("p" | "div" | "tr" | "ul" | "ol" | "section" | "article" | "pre", false) => {
                    newline(&mut out, name == "p")
                }
                ("div" | "tr" | "section" | "article" | "pre", true) => newline(&mut out, false),
                ("li", false) => {
                    newline(&mut out, false);
                    out.push_str("- ");
                }
                ("a", false) => href.push(attr(tag, "href")),
                ("a", true) => {
                    if let Some(Some(h)) = href.pop()
                        && !h.is_empty()
                        && !h.starts_with('#')
                        && !h.to_ascii_lowercase().starts_with("javascript:")
                    {
                        out.push_str(&format!(" ({h})"));
                    }
                }
                _ => {}
            }
            continue;
        }
        let next = html[i..].find('<').map_or(b.len(), |e| i + e);
        if skip.is_none() {
            let mut rest = &html[i..next];
            while let Some(c) = rest.chars().next() {
                if c == '&' {
                    let decoded = rest
                        .find(';')
                        .filter(|&e| e <= 10)
                        .and_then(|e| decode_entity(&rest[1..e]).map(|ch| (ch, e + 1)));
                    if let Some((ch, used)) = decoded {
                        rest = &rest[used..];
                        if ch == ' ' {
                            pending_space = true;
                        } else {
                            if pending_space && !out.ends_with(['\n', ' ']) && !out.is_empty() {
                                out.push(' ');
                            }
                            pending_space = false;
                            out.push(ch);
                        }
                        continue;
                    }
                }
                rest = &rest[c.len_utf8()..];
                if c.is_whitespace() {
                    pending_space = true;
                } else {
                    if pending_space && !out.ends_with(['\n', ' ']) && !out.is_empty() {
                        out.push(' ');
                    }
                    pending_space = false;
                    out.push(c);
                }
            }
        }
        i = next;
    }
    out.trim().to_owned()
}

/// Prefix `html` with a CSP that blocks scripts and network access, for the
/// copy opened in the user's browser.
pub fn sandboxed_html(html: &str) -> String {
    const CSP: &str = "<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'\">";
    format!("{CSP}\n{html}")
}

fn write_temp(html: &str) -> std::io::Result<PathBuf> {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("rigel-preview-{stamp}.html"));
    std::fs::write(&path, sandboxed_html(html))?;
    Ok(path)
}

/// The Preview view of one response.
pub struct PreviewView {
    kind: PreviewKind,
    image: Option<Arc<Image>>,
    html: Option<Arc<str>>,
    text: Option<String>,
    note: Option<String>,
}

impl PreviewView {
    /// Build the preview for `r` (`kind` from [`kind_of`]).
    pub fn new(r: &Resp, kind: PreviewKind, cx: &mut Context<Self>) -> Self {
        // Cached restores keep no raw body: fall back to the stored text.
        let bytes: &[u8] = if r.body.is_empty() {
            r.doc.text.as_bytes()
        } else {
            &r.body
        };
        let mut v = Self {
            kind,
            image: None,
            html: None,
            text: None,
            note: None,
        };
        match kind {
            PreviewKind::Image(f) => v.image = Some(Arc::new(Image::from_bytes(f, bytes.to_vec()))),
            PreviewKind::Html => {
                let cut = &bytes[..bytes.len().min(MAX_HTML_BYTES)];
                let html: Arc<str> = String::from_utf8_lossy(cut).into_owned().into();
                v.html = Some(html.clone());
                let job = runtime().spawn_blocking(move || html_to_text(&html));
                cx.spawn(async move |this, cx| {
                    if let Ok(t) = job.await {
                        this.update(cx, |this, cx| {
                            this.text = Some(t);
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }
        v
    }

    fn open_in_browser(&mut self, cx: &mut Context<Self>) {
        let Some(html) = self.html.clone() else {
            return;
        };
        let job = runtime().spawn_blocking(move || write_temp(&html));
        cx.spawn(async move |this, cx| {
            let res = job.await.map_err(|e| e.to_string());
            this.update(cx, |this, cx| {
                match res {
                    Ok(Ok(p)) => {
                        cx.open_url(&format!("file://{}", p.display()));
                        this.note = Some("Opened (scripts disabled)".into());
                    }
                    Ok(Err(e)) => this.note = Some(format!("Could not write file: {e}")),
                    Err(e) => this.note = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl Render for PreviewView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        match self.kind {
            PreviewKind::Image(_) => div()
                .id("preview-img")
                .size_full()
                .p(s(12.))
                .overflow_scroll()
                .children(
                    self.image
                        .clone()
                        .map(|i| img(i).max_w_full().object_fit(ObjectFit::Contain)),
                )
                .into_any_element(),
            PreviewKind::Html => {
                let body = match &self.text {
                    Some(t) if t.is_empty() => empty_state("Nothing to show", "", p),
                    Some(t) => div().flex().flex_col().children(
                        t.lines()
                            .map(|l| {
                                let heading = l.starts_with('#');
                                div()
                                    .min_h(s(16.))
                                    .text_size(s(font::M))
                                    .text_color(p.c(p.text))
                                    .when(heading, |d| d.font_weight(FontWeight::SEMIBOLD))
                                    .child(l.to_owned())
                            })
                            .collect::<Vec<_>>(),
                    ),
                    None => empty_state("Rendering…", "", p),
                };
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(10.))
                            .h(s(34.))
                            .px(s(12.))
                            .border_b_1()
                            .border_color(p.c(p.border))
                            .child(
                                div()
                                    .id("preview-open")
                                    .h(s(24.))
                                    .px(s(10.))
                                    .flex()
                                    .items_center()
                                    .rounded(s(radius::M))
                                    .cursor_pointer()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.muted))
                                    .border_1()
                                    .border_color(p.c(p.border))
                                    .hover(move |h| h.text_color(p.c(p.text)))
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.open_in_browser(cx)),
                                    )
                                    .child("Open in browser"),
                            )
                            .children(self.note.clone().map(|n| {
                                div()
                                    .text_size(s(font::S))
                                    .text_color(p.c(p.accent))
                                    .child(n)
                            })),
                    )
                    .child(
                        div()
                            .id("preview-html")
                            .flex_1()
                            .min_h_0()
                            .p(s(12.))
                            .overflow_scroll()
                            .child(body),
                    )
                    .into_any_element()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_by_content_type() {
        assert_eq!(
            classify(Some("image/png"), b""),
            Some(PreviewKind::Image(ImageFormat::Png))
        );
        assert_eq!(
            classify(Some("IMAGE/JPEG; q=1"), b""),
            Some(PreviewKind::Image(ImageFormat::Jpeg))
        );
        assert_eq!(
            classify(Some("image/svg+xml"), b""),
            Some(PreviewKind::Image(ImageFormat::Svg))
        );
        assert_eq!(
            classify(Some("image/webp"), b""),
            Some(PreviewKind::Image(ImageFormat::Webp))
        );
        assert_eq!(
            classify(Some("image/gif"), b""),
            Some(PreviewKind::Image(ImageFormat::Gif))
        );
        assert_eq!(
            classify(Some("text/html; charset=utf-8"), b"<p>"),
            Some(PreviewKind::Html)
        );
        assert_eq!(classify(Some("application/json"), b"{}"), None);
        assert_eq!(classify(Some("text/plain"), b"hi"), None);
    }

    #[test]
    fn sniffs_when_type_missing() {
        assert_eq!(
            classify(None, b"\x89PNG\r\n\x1a\nxxxx"),
            Some(PreviewKind::Image(ImageFormat::Png))
        );
        assert_eq!(
            classify(Some("application/octet-stream"), &[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(PreviewKind::Image(ImageFormat::Jpeg))
        );
        assert_eq!(
            classify(None, b"RIFF\0\0\0\0WEBPVP8 "),
            Some(PreviewKind::Image(ImageFormat::Webp))
        );
        assert_eq!(classify(None, b"hello"), None);
        // A declared type wins over sniffing.
        assert_eq!(
            classify(Some("application/json"), b"\x89PNG\r\n\x1a\n"),
            None
        );
    }

    #[test]
    fn html_text_extraction() {
        let html = "<html><head><title>T</title><style>p{}</style></head><body>\
            <h1>Hello &amp; welcome</h1><p>First   para\n with <b>bold</b>.</p>\
            <script>alert(1)</script><p>See <a href=\"https://x.test/a\">docs</a>.</p>\
            <ul><li>one</li><li>two&nbsp;&#33;</li></ul><!-- hidden --><br>end</body></html>";
        let t = html_to_text(html);
        assert_eq!(
            t,
            "# Hello & welcome\n\nFirst para with bold.\n\nSee docs (https://x.test/a).\n\n- one\n- two !\n\nend"
        );
        assert!(!t.contains("alert"));
        assert!(!t.contains("hidden"));
        assert!(!t.contains("title"));
    }

    #[test]
    fn html_edge_cases() {
        assert_eq!(html_to_text(""), "");
        assert_eq!(html_to_text("plain text"), "plain text");
        assert_eq!(html_to_text("<p>unterminated <b"), "unterminated");
        assert_eq!(html_to_text("a &unknown; b &#x41;"), "a &unknown; b A");
        assert_eq!(html_to_text("<a href=\"javascript:x()\">hi</a>"), "hi");
        assert_eq!(html_to_text("<script>never closed"), "");
    }

    #[test]
    fn browser_copy_blocks_scripts() {
        let s = sandboxed_html("<script>x</script>");
        assert!(s.starts_with("<meta http-equiv=\"Content-Security-Policy\""));
        assert!(s.contains("default-src 'none'"));
    }
}
