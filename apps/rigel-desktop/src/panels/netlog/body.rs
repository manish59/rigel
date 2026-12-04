//! A read-only body view for logged and previewed requests: the response
//! viewer ([`Viewer`]) with a Pretty/Raw toggle, JSON, XML and HTML
//! pretty-printed, images rendered. Documents are built off the UI thread.

use std::sync::Arc;

use bytes::Bytes;
use gpui::prelude::*;
use gpui::{ClipboardItem, Context, Entity, Image, IntoElement, ObjectFit, Window, div, img};

use crate::exec::runtime;
use crate::json::{Doc, Mode};
use crate::model::human_size;
use crate::panels::response::preview::{PreviewKind, classify};
use crate::panels::response::viewer::Viewer;
use crate::theme::{font, pal, s};
use crate::ui::{empty_state, icon_btn, segmented};

/// Markup larger than this is not re-indented.
const MAX_PRETTY_MARKUP: usize = 8 * 1024 * 1024;

/// How a body is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Nothing to show.
    Empty,
    /// JSON (pretty-printed).
    Json,
    /// XML (re-indented).
    Xml,
    /// HTML (re-indented).
    Html,
    /// Other text.
    Text,
    /// An image (rendered).
    Image,
    /// Bytes that are not text.
    Binary,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Empty => "empty",
            Kind::Json => "JSON",
            Kind::Xml => "XML",
            Kind::Html => "HTML",
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Binary => "binary",
        }
    }

    fn can_pretty(self) -> bool {
        matches!(self, Kind::Json | Kind::Xml | Kind::Html)
    }
}

/// Decide how to show `bytes` with content type `ct`.
pub fn kind_of(ct: Option<&str>, bytes: &[u8]) -> Kind {
    if bytes.is_empty() {
        return Kind::Empty;
    }
    if let Some(PreviewKind::Image(_)) = classify(ct, bytes) {
        return Kind::Image;
    }
    let ct = ct.unwrap_or("").to_ascii_lowercase();
    let head = bytes
        .iter()
        .find(|b| !b.is_ascii_whitespace())
        .copied()
        .unwrap_or(b' ');
    if ct.contains("json") || matches!(head, b'{' | b'[') && crate::json::validate_json(bytes) {
        return Kind::Json;
    }
    if ct.contains("html") {
        return Kind::Html;
    }
    if ct.contains("xml") || head == b'<' && std::str::from_utf8(bytes).is_ok() {
        let lower = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]).to_ascii_lowercase();
        return if lower.contains("<!doctype html") || lower.contains("<html") {
            Kind::Html
        } else {
            Kind::Xml
        };
    }
    if std::str::from_utf8(bytes).is_ok() || bytes.iter().take(512).all(|b| *b != 0) {
        Kind::Text
    } else {
        Kind::Binary
    }
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];
const RAW_TEXT: &[&str] = &["script", "style", "pre", "textarea"];

/// Re-indent XML or HTML: one tag per line, children indented two spaces.
/// Text is trimmed; `<script>`, `<style>`, `<pre>` and `<textarea>` content
/// and CDATA are kept verbatim. `None` when it does not look like markup.
pub fn pretty_markup(src: &str, html: bool) -> Option<String> {
    if src.len() > MAX_PRETTY_MARKUP || !src.trim_start().starts_with('<') {
        return None;
    }
    let mut out = String::with_capacity(src.len() + src.len() / 4);
    let mut depth: usize = 0;
    let mut rest = src;
    let line = |out: &mut String, depth: usize, text: &str| {
        if !out.is_empty() {
            out.push('\n');
        }
        for _ in 0..depth {
            out.push_str("  ");
        }
        out.push_str(text);
    };
    while !rest.is_empty() {
        let Some(lt) = rest.find('<') else {
            let t = rest.trim();
            if !t.is_empty() {
                line(&mut out, depth, t);
            }
            break;
        };
        let text = rest[..lt].trim();
        if !text.is_empty() {
            line(&mut out, depth, text);
        }
        rest = &rest[lt..];
        // Comments, CDATA and declarations end at their own terminator.
        let end_pat = if rest.starts_with("<!--") {
            "-->"
        } else if rest.starts_with("<![CDATA[") {
            "]]>"
        } else {
            ">"
        };
        let Some(gt) = rest.find(end_pat) else {
            line(&mut out, depth, rest.trim());
            break;
        };
        let tag = &rest[..gt + end_pat.len()];
        rest = &rest[gt + end_pat.len()..];
        let name: String = tag
            .trim_start_matches(['<', '/'])
            .chars()
            .take_while(|c| c.is_alphanumeric() || matches!(c, '-' | ':' | '_'))
            .collect::<String>()
            .to_ascii_lowercase();
        if tag.starts_with("</") {
            depth = depth.saturating_sub(1);
            line(&mut out, depth, tag);
        } else if tag.starts_with("<!")
            || tag.starts_with("<?")
            || tag.ends_with("/>")
            || html && VOID.contains(&name.as_str())
        {
            line(&mut out, depth, tag);
        } else if RAW_TEXT.contains(&name.as_str()) {
            // Keep the content verbatim up to the closing tag.
            let close = format!("</{name}");
            let end = rest.to_ascii_lowercase().find(&close).unwrap_or(rest.len());
            let inner = &rest[..end];
            rest = &rest[end..];
            let after = rest.find('>').map_or(rest.len(), |i| i + 1);
            let closing = &rest[..after];
            rest = &rest[after..];
            line(&mut out, depth, &format!("{tag}{inner}{closing}"));
        } else {
            // `<a>text</a>` on one line when the text is short.
            if let Some(close_at) = rest.find('<')
                && rest[close_at..].starts_with(&format!("</{}", &tag[1..1 + name.len()]))
                && !rest[..close_at].contains('\n')
                && close_at <= 120
            {
                let after = rest[close_at..]
                    .find('>')
                    .map_or(rest.len(), |i| close_at + i + 1);
                line(
                    &mut out,
                    depth,
                    &format!("{tag}{}{}", rest[..close_at].trim(), &rest[close_at..after]),
                );
                rest = &rest[after..];
                continue;
            }
            line(&mut out, depth, tag);
            depth += 1;
        }
    }
    Some(out)
}

/// The pretty document for `bytes` of `kind` (heavy: call off the UI thread).
pub fn pretty_doc(kind: Kind, bytes: &[u8]) -> Arc<Doc> {
    match kind {
        Kind::Json => Doc::build_mode(bytes.to_vec(), Mode::Json),
        Kind::Xml | Kind::Html => {
            let text = String::from_utf8_lossy(bytes);
            match pretty_markup(&text, kind == Kind::Html) {
                Some(p) => Doc::raw(p.into_bytes()),
                None => Doc::raw(bytes.to_vec()),
            }
        }
        _ => Doc::raw(bytes.to_vec()),
    }
}

/// Pretty or verbatim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Pretty,
    Raw,
}

/// The body view entity.
pub struct BodyPane {
    bytes: Bytes,
    kind: Kind,
    size: u64,
    note: Option<String>,
    view: View,
    pretty: Option<Entity<Viewer>>,
    raw: Option<Entity<Viewer>>,
    image: Option<Arc<Image>>,
    copied: bool,
}

impl BodyPane {
    /// Show `bytes` (`size`: the whole body's size, when only a prefix is kept).
    pub fn new(
        bytes: Bytes,
        content_type: Option<&str>,
        size: u64,
        note: Option<String>,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = kind_of(content_type, &bytes);
        let image = match (kind, classify(content_type, &bytes)) {
            (Kind::Image, Some(PreviewKind::Image(f))) => {
                Some(Arc::new(Image::from_bytes(f, bytes.to_vec())))
            }
            _ => None,
        };
        let mut me = Self {
            bytes: bytes.clone(),
            kind,
            size,
            note,
            view: View::Pretty,
            pretty: None,
            raw: None,
            image,
            copied: false,
        };
        if !matches!(kind, Kind::Empty | Kind::Image | Kind::Binary) {
            let job = runtime().spawn_blocking(move || {
                let pretty = pretty_doc(kind, &bytes);
                let raw = if kind.can_pretty() && pretty.text.as_bytes() != &bytes[..] {
                    Some(Doc::raw(bytes.to_vec()))
                } else {
                    None
                };
                (pretty, raw)
            });
            cx.spawn(async move |this, cx| {
                if let Ok((pretty, raw)) = job.await {
                    this.update(cx, |this, cx| {
                        let raw_doc = raw.unwrap_or_else(|| pretty.clone());
                        this.pretty = Some(cx.new(|cx| Viewer::new(pretty, cx)));
                        this.raw = Some(cx.new(|cx| Viewer::new(raw_doc, cx)));
                        cx.notify();
                    })
                    .ok();
                }
            })
            .detach();
        }
        me.copied = false;
        me
    }

    /// The text copy puts on the clipboard (selection, else the whole body).
    pub fn copy_text(&self, cx: &gpui::App) -> String {
        let v = match self.view {
            View::Pretty => self.pretty.as_ref(),
            View::Raw => self.raw.as_ref(),
        };
        v.map(|v| v.read(cx).copy_text())
            .unwrap_or_else(|| String::from_utf8_lossy(&self.bytes).into_owned())
    }
}

impl Render for BodyPane {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let kind = self.kind;
        let me = cx.entity();
        let toggle = kind.can_pretty().then(|| {
            let me = me.clone();
            segmented(
                "body-view",
                &["Pretty", "Raw"],
                usize::from(self.view == View::Raw),
                p,
                move |i, _, cx| {
                    me.update(cx, |b, cx| {
                        b.view = if i == 0 { View::Pretty } else { View::Raw };
                        cx.notify();
                    })
                },
            )
        });
        let truncated = (self.bytes.len() as u64) < self.size && self.note.is_none();
        let info = format!(
            "{} · {}{}",
            kind.label(),
            human_size(self.size),
            if truncated {
                format!(" (first {} kept)", human_size(self.bytes.len() as u64))
            } else {
                String::new()
            }
        );
        let bar = div()
            .flex()
            .items_center()
            .flex_none()
            .gap(s(8.))
            .h(s(34.))
            .px(s(10.))
            .border_b_1()
            .border_color(p.c(p.hairline))
            .children(toggle)
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child(info),
            )
            .children(self.note.clone().map(|n| {
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .child(n)
            }))
            .child(div().flex_1())
            .when(self.copied, |d| {
                d.child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.accent))
                        .child("Copied"),
                )
            })
            .child(
                icon_btn("body-copy", "@copy", "Copy selection or body", p).on_click(cx.listener(
                    |this, _, _, cx| {
                        let t = this.copy_text(cx);
                        cx.write_to_clipboard(ClipboardItem::new_string(t));
                        this.copied = true;
                        cx.notify();
                    },
                )),
            );
        let body = match kind {
            Kind::Empty => empty_state("No body", "", p).into_any_element(),
            Kind::Binary => empty_state(
                "Binary body",
                &format!("{} of non-text data.", human_size(self.size)),
                p,
            )
            .into_any_element(),
            Kind::Image => match &self.image {
                Some(i) => div()
                    .id("body-img")
                    .size_full()
                    .p(s(12.))
                    .overflow_scroll()
                    .child(img(i.clone()).max_w_full().object_fit(ObjectFit::ScaleDown))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            _ => {
                let v = match self.view {
                    View::Pretty => self.pretty.clone(),
                    View::Raw => self.raw.clone(),
                };
                match v {
                    Some(v) => v.into_any_element(),
                    None => empty_state("Formatting…", "", p).into_any_element(),
                }
            }
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .child(bar)
            .child(div().flex_1().min_h_0().child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_follow_content_type_then_content() {
        assert_eq!(kind_of(None, b""), Kind::Empty);
        assert_eq!(kind_of(Some("application/json"), b"{\"a\":1}"), Kind::Json);
        assert_eq!(kind_of(None, b" [1,2]"), Kind::Json);
        assert_eq!(
            kind_of(Some("text/html; charset=utf-8"), b"<p>x</p>"),
            Kind::Html
        );
        assert_eq!(kind_of(None, b"<!DOCTYPE html><html></html>"), Kind::Html);
        assert_eq!(kind_of(Some("application/xml"), b"<a/>"), Kind::Xml);
        assert_eq!(kind_of(None, b"<?xml version=\"1.0\"?><a/>"), Kind::Xml);
        assert_eq!(kind_of(None, b"\x89PNG\r\n\x1a\n...."), Kind::Image);
        assert_eq!(kind_of(None, b"hello"), Kind::Text);
        assert_eq!(kind_of(None, &[0, 159, 146, 150]), Kind::Binary);
    }

    #[test]
    fn xml_is_indented() {
        let out = pretty_markup(
            "<?xml version=\"1.0\"?><a><b x=\"1\">hi</b><c/><d><e>deep</e></d></a>",
            false,
        )
        .unwrap();
        assert_eq!(
            out,
            "<?xml version=\"1.0\"?>\n<a>\n  <b x=\"1\">hi</b>\n  <c/>\n  <d>\n    <e>deep</e>\n  </d>\n</a>"
        );
    }

    #[test]
    fn html_keeps_void_tags_flat_and_scripts_verbatim() {
        let out = pretty_markup(
            "<html><head><meta charset=utf-8><script>if (a<b) {x()}</script></head><body><p>Hi <b>there</b></p><br></body></html>",
            true,
        )
        .unwrap();
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], "<html>");
        assert_eq!(lines[1], "  <head>");
        assert_eq!(lines[2], "    <meta charset=utf-8>");
        assert_eq!(lines[3], "    <script>if (a<b) {x()}</script>");
        assert!(
            out.contains("      <br>") || out.contains("    <br>"),
            "{out}"
        );
        assert_eq!(*lines.last().unwrap(), "</html>");
    }

    #[test]
    fn non_markup_is_left_alone() {
        assert!(pretty_markup("plain", false).is_none());
    }
}
