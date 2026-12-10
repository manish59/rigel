//! Binary bodies (zip, octet-stream, PDFs, large images, ...): never decoded
//! as text. The view shows the type and size, Save as…, Open and a hex dump
//! of the first KB.

use gpui::prelude::*;
use gpui::{AnyElement, FontWeight, div};

use crate::theme::{Palette, font, s};

/// Bytes of the hex preview.
pub const HEX_BYTES: usize = 1024;

/// Content types that are binary whatever the bytes say.
fn binary_type(ct: &str) -> bool {
    let ct = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let (top, sub) = ct.split_once('/').unwrap_or((ct.as_str(), ""));
    matches!(top, "image" | "audio" | "video" | "font")
        && !(top == "image" && sub.starts_with("svg"))
        || matches!(
            sub,
            "octet-stream"
                | "zip"
                | "gzip"
                | "x-gzip"
                | "x-tar"
                | "x-7z-compressed"
                | "x-rar-compressed"
                | "pdf"
                | "wasm"
                | "x-protobuf"
                | "protobuf"
                | "vnd.ms-excel"
                | "msword"
                | "x-bzip2"
                | "zstd"
        )
        || sub.starts_with("vnd.openxmlformats")
}

/// The body is binary: a binary content type, or (without a text type) a NUL
/// or invalid UTF-8 in its first 8 KB.
pub fn is_binary(content_type: Option<&str>, body: &[u8]) -> bool {
    if let Some(ct) = content_type {
        if binary_type(ct) {
            return true;
        }
        let lower = ct.to_ascii_lowercase();
        if lower.starts_with("text/")
            || [
                "json",
                "xml",
                "javascript",
                "yaml",
                "csv",
                "html",
                "graphql",
            ]
            .iter()
            .any(|t| lower.contains(t))
        {
            return false;
        }
    }
    let head = &body[..body.len().min(8 * 1024)];
    if head.contains(&0) {
        return true;
    }
    match std::str::from_utf8(head) {
        Ok(_) => false,
        // A character cut at the 8 KB boundary is fine.
        Err(e) => e.error_len().is_some(),
    }
}

/// A classic hex dump: offset, 16 bytes in hex, then printable ASCII.
pub fn hex_dump(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 5);
    for (row, chunk) in bytes.chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", row * 16));
        for i in 0..16 {
            match chunk.get(i) {
                Some(b) => out.push_str(&format!("{b:02x} ")),
                None => out.push_str("   "),
            }
            if i == 7 {
                out.push(' ');
            }
        }
        out.push(' ');
        for &b in chunk {
            out.push(if (0x20..0x7f).contains(&b) {
                b as char
            } else {
                '.'
            });
        }
        out.push('\n');
    }
    out
}

/// The binary body view: what it is, how big, actions, hex of the first KB.
pub fn view(
    content_type: Option<&str>,
    size: u64,
    head: &[u8],
    actions: AnyElement,
    p: Palette,
) -> AnyElement {
    let kind = content_type
        .map(|c| c.split(';').next().unwrap_or(c).trim().to_owned())
        .unwrap_or_else(|| "unknown type".to_owned());
    let shown = &head[..head.len().min(HEX_BYTES)];
    div()
        .id("resp-binary")
        .flex()
        .flex_col()
        .size_full()
        .overflow_y_scroll()
        .p(s(16.))
        .gap(s(10.))
        .child(
            div()
                .text_size(s(font::L))
                .font_weight(FontWeight::MEDIUM)
                .text_color(p.c(p.text))
                .child("Binary response"),
        )
        .child(
            div()
                .text_size(s(font::M))
                .text_color(p.c(p.muted))
                .child(format!(
                    "{kind} · {} · not shown as text. Save it or open it with another app.",
                    crate::model::human_size(size)
                )),
        )
        .child(actions)
        .child(
            div()
                .text_size(s(font::S))
                .text_color(p.c(p.faint))
                .child(format!("First {} bytes", shown.len())),
        )
        .child(
            crate::qa::idiv("resp-binary-hex")
                .p(s(10.))
                .rounded(s(6.))
                .bg(p.c(p.raised))
                .font_family(font::MONO)
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .whitespace_nowrap()
                .children(
                    hex_dump(shown)
                        .lines()
                        .map(|l| div().child(l.to_owned()))
                        .collect::<Vec<_>>(),
                ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_by_type_and_by_content() {
        assert!(is_binary(Some("application/zip"), b"PK\x03\x04"));
        assert!(is_binary(Some("application/octet-stream"), b"hello"));
        assert!(is_binary(Some("image/png; x=1"), b""));
        assert!(!is_binary(Some("image/svg+xml"), b"<svg/>"));
        assert!(!is_binary(Some("application/json"), b"{}"));
        assert!(!is_binary(Some("text/plain"), b"a\x00b"));
        assert!(is_binary(None, b"a\x00b"));
        assert!(is_binary(None, &[0xff, 0xfe, 0x41]));
        assert!(!is_binary(None, "héllo".as_bytes()));
        // A multi-byte character cut by the 8 KB window is still text.
        let mut t = vec![b'a'; 8 * 1024 - 1];
        t.extend("é".as_bytes());
        assert!(!is_binary(None, &t));
    }

    #[test]
    fn hex_dump_rows() {
        let d = hex_dump(b"PK\x03\x04hello, world!!!xyz");
        let lines: Vec<&str> = d.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].starts_with("00000000  50 4b 03 04 "),
            "{}",
            lines[0]
        );
        assert!(lines[0].ends_with("PK..hello, world"), "{}", lines[0]);
        assert!(
            lines[1].starts_with("00000010  21 21 21 78"),
            "{}",
            lines[1]
        );
    }
}
