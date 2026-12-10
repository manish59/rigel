//! Request tab: exactly what went out after variables, auth, scripts and
//! redirects: method, final URL, every header (secret values masked until
//! revealed) and the body (pretty when JSON), with Copy as cURL.

use gpui::prelude::*;
use gpui::{AnyElement, FontWeight, IntoElement, SharedString, div};
use rigel_engine::{PreparedBody, PreparedRequest};

use crate::theme::{Palette, font, s};

/// Shown in place of a secret.
const MASK: &str = "••••••";
/// Body bytes shown at most (Copy as cURL keeps the whole body).
const MAX_BODY: usize = 256 * 1024;

/// The request as sent plus the secret values to mask in it.
#[derive(Debug, Clone)]
pub struct Sent {
    /// Final hop's method, URL and headers, with its body.
    pub request: PreparedRequest,
    /// Values of secret variables seen during the send.
    pub secrets: Vec<String>,
    /// Size of the sent body when `request` keeps only its first page
    /// (`rigel_engine::single::SENT_BODY_CAP`).
    pub body_size: Option<u64>,
}

impl Sent {
    /// `text` with every secret value hidden (values shorter than 3 bytes are left).
    fn mask_text(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for v in self.secrets.iter().filter(|v| v.len() >= 3) {
            if out.contains(v.as_str()) {
                out = out.replace(v.as_str(), MASK);
            }
        }
        out
    }

    /// A header value as shown: credential headers and values holding a
    /// secret are masked unless `reveal`.
    pub fn header_value(&self, name: &str, value: &str, reveal: bool) -> String {
        if reveal {
            value.to_owned()
        } else if rigel_engine::netlog::mask::is_credential_header(name) {
            MASK.to_owned()
        } else {
            self.mask_text(value)
        }
    }

    /// The final URL as shown (secret values in it masked unless `reveal`).
    pub fn url(&self, reveal: bool) -> String {
        if reveal {
            self.request.url.clone()
        } else {
            self.mask_text(&self.request.url)
        }
    }

    /// Whether anything is masked (shows the reveal toggle).
    pub fn has_secrets(&self) -> bool {
        self.request.headers.iter().any(|h| {
            rigel_engine::netlog::mask::is_credential_header(&h.key)
                || self.mask_text(&h.value) != h.value
        }) || self.mask_text(&self.request.url) != self.request.url
    }

    /// The body as shown: pretty JSON when it parses, parts of a multipart
    /// form, the file of a file body.
    pub fn body(&self, reveal: bool) -> String {
        let text = match &self.request.body {
            PreparedBody::None => return String::new(),
            PreparedBody::Bytes(b) => {
                let cut = &b[..b.len().min(MAX_BODY)];
                let total = self.body_size.unwrap_or(b.len() as u64);
                let pretty = (total <= MAX_BODY as u64)
                    .then(|| serde_json::from_slice::<serde_json::Value>(cut).ok())
                    .flatten()
                    .and_then(|v| serde_json::to_string_pretty(&v).ok());
                let mut t = pretty.unwrap_or_else(|| String::from_utf8_lossy(cut).into_owned());
                if total > cut.len() as u64 {
                    t.push_str(&format!("\n… {} more bytes", total - cut.len() as u64));
                }
                t
            }
            PreparedBody::Multipart(parts) => parts
                .iter()
                .map(|part| match &part.file_name {
                    Some(f) => format!("{}: file {f}", part.key),
                    None => format!("{}: {}", part.key, String::from_utf8_lossy(&part.value)),
                })
                .collect::<Vec<_>>()
                .join("\n"),
            PreparedBody::File { path, len } => {
                format!("File {} ({len} bytes)", path.display())
            }
        };
        if reveal { text } else { self.mask_text(&text) }
    }

    /// Everything as plain text (Copy), masked unless `reveal`.
    pub fn copy_text(&self, reveal: bool) -> String {
        let mut s = format!("{} {}\n", self.request.method, self.url(reveal));
        for h in &self.request.headers {
            s.push_str(&format!(
                "{}: {}\n",
                h.key,
                self.header_value(&h.key, &h.value, reveal)
            ));
        }
        let body = self.body(reveal);
        if !body.is_empty() {
            s.push('\n');
            s.push_str(&body);
            s.push('\n');
        }
        s
    }

    /// A `curl` command for the request exactly as sent (secrets included).
    pub fn curl(&self) -> String {
        let cmd = rigel_codegen::generate(
            &self.request,
            rigel_codegen::Target::CurlBash,
            &rigel_codegen::CodegenOptions::default(),
        );
        match self.body_size {
            // A large in-memory body is not kept whole after the send.
            Some(n) => format!(
                "# The body below is cut to its first {} bytes of {n} (large bodies are not kept).\n{cmd}",
                rigel_engine::single::SENT_BODY_CAP
            ),
            None => cmd,
        }
    }
}

fn section(title: &str, p: Palette) -> gpui::Div {
    div()
        .px(s(16.))
        .pt(s(12.))
        .pb(s(4.))
        .text_size(s(font::S))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.muted))
        .child(title.to_owned())
}

/// The Request tab; `tools` holds the reveal toggle and copy buttons.
pub fn view(sent: &Sent, reveal: bool, tools: AnyElement, p: Palette) -> AnyElement {
    let req = &sent.request;
    let mut list = crate::qa::idiv("resp-request")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .pb(s(8.))
        .child(
            div()
                .flex()
                .items_start()
                .gap(s(8.))
                .px(s(16.))
                .pt(s(10.))
                .font_family(font::MONO)
                .text_size(s(font::S + 0.5))
                .child(
                    div()
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.accent))
                        .child(req.method.clone()),
                )
                .child(
                    crate::qa::idiv("resp-request-url")
                        .flex_1()
                        .min_w_0()
                        .text_color(p.c(p.text))
                        .child(sent.url(reveal)),
                ),
        )
        .child(section(&format!("Headers {}", req.headers.len()), p));
    for (ix, h) in req.headers.iter().enumerate() {
        list = list.child(
            crate::qa::idiv(("sent-hdr", ix))
                .flex()
                .items_start()
                .gap(s(16.))
                .px(s(16.))
                .py(s(3.))
                .font_family(font::MONO)
                .text_size(s(font::S + 0.5))
                .child(
                    div()
                        .w(s(210.))
                        .flex_none()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(p.c(p.tok_key))
                        .child(h.key.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(p.c(p.text))
                        .child(sent.header_value(&h.key, &h.value, reveal)),
                ),
        );
    }
    let body = sent.body(reveal);
    list = list.child(section("Body", p));
    if body.is_empty() {
        list = list.child(
            div()
                .px(s(16.))
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child("No body"),
        );
    } else {
        let mut b = crate::qa::idiv("resp-request-body")
            .mx(s(16.))
            .p(s(10.))
            .rounded(s(6.))
            .bg(p.c(p.raised))
            .font_family(font::MONO)
            .text_size(s(font::S + 0.5))
            .text_color(p.c(p.text));
        for line in body.split('\n') {
            b = b.child(
                div()
                    .min_h(s(14.))
                    .child(SharedString::from(line.to_owned())),
            );
        }
        list = list.child(b);
    }
    div()
        .flex()
        .flex_col()
        .size_full()
        .child(
            div()
                .flex()
                .items_center()
                .flex_none()
                .px(s(12.))
                .py(s(4.))
                .gap(s(8.))
                .border_b_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex_1()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child("Sent after variables, auth, scripts and redirects"),
                )
                .child(tools),
        )
        .child(list)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_script::Header;

    fn sent() -> Sent {
        Sent {
            body_size: None,
            request: PreparedRequest {
                method: "POST".into(),
                url: "https://api.example.com/users?key=s3cret-key".into(),
                headers: vec![
                    Header {
                        key: "Authorization".into(),
                        value: "Bearer tok-123".into(),
                    },
                    Header {
                        key: "X-Trace".into(),
                        value: "has s3cret-key inside".into(),
                    },
                    Header {
                        key: "Content-Type".into(),
                        value: "application/json".into(),
                    },
                ],
                body: PreparedBody::Bytes(bytes::Bytes::from_static(br#"{"a":1}"#)),
            },
            secrets: vec!["s3cret-key".into()],
        }
    }

    #[test]
    fn secrets_are_masked_until_revealed() {
        let s = sent();
        assert!(s.has_secrets());
        assert_eq!(
            s.header_value("Authorization", "Bearer tok-123", false),
            MASK
        );
        assert_eq!(
            s.header_value("Authorization", "Bearer tok-123", true),
            "Bearer tok-123"
        );
        assert_eq!(
            s.header_value("X-Trace", "has s3cret-key inside", false),
            format!("has {MASK} inside")
        );
        assert_eq!(
            s.url(false),
            format!("https://api.example.com/users?key={MASK}")
        );
        assert_eq!(s.url(true), "https://api.example.com/users?key=s3cret-key");
        let text = s.copy_text(false);
        assert!(!text.contains("tok-123") && !text.contains("s3cret-key"));
        assert!(text.contains("Content-Type: application/json"));
        // JSON bodies are pretty.
        assert_eq!(s.body(false), "{\n  \"a\": 1\n}");
        // Copy as cURL is the real request.
        let curl = s.curl();
        assert!(curl.contains("tok-123") && curl.contains("https://api.example.com/users"));
    }
}
