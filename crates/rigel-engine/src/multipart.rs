//! Wire format for `multipart/form-data` bodies, streamed from disk.
//!
//! The body is laid out as a list of segments (literal bytes and files) so a
//! large upload is never held in memory and its `Content-Length` is known.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use bytes::{Bytes, BytesMut};
use tokio::io::AsyncReadExt;

use crate::http::PreparedPart;

/// One piece of a streamed body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Literal bytes (boundaries, part headers, text values).
    Bytes(Bytes),
    /// A file streamed from disk.
    File(PathBuf),
}

/// Generate a fresh boundary string.
pub fn new_boundary() -> String {
    format!("----RigelBoundary{}", uuid::Uuid::new_v4().simple())
}

/// The `boundary=` parameter of a `Content-Type` value, if present.
pub fn boundary_of(content_type: &str) -> Option<String> {
    let lower = content_type.to_ascii_lowercase();
    let at = lower.find("boundary=")? + "boundary=".len();
    let rest = &content_type[at..];
    let value = match rest.strip_prefix('"') {
        Some(q) => q.split('"').next()?,
        None => rest.split(';').next()?.trim(),
    };
    (!value.is_empty()).then(|| value.to_owned())
}

/// Percent-encode the characters that would break a quoted header parameter
/// (the WHATWG form-data rule: `"`, CR and LF).
fn quote_param(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("%22"),
            '\r' => out.push_str("%0D"),
            '\n' => out.push_str("%0A"),
            c => out.push(c),
        }
    }
    out
}

/// RFC 5987 `filename*` value (`UTF-8''...`).
fn ext_value(s: &str) -> String {
    let mut out = String::from("UTF-8''");
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"!#$&+-.^_`|~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `Content-Disposition` header value for a part.
pub fn disposition(key: &str, file_name: Option<&str>) -> String {
    let mut out = format!("form-data; name=\"{}\"", quote_param(key));
    if let Some(f) = file_name {
        if f.is_ascii() {
            out.push_str(&format!("; filename=\"{}\"", quote_param(f)));
        } else {
            let fallback: String = f
                .chars()
                .map(|c| if c.is_ascii() { c } else { '_' })
                .collect();
            out.push_str(&format!(
                "; filename=\"{}\"; filename*={}",
                quote_param(&fallback),
                ext_value(f)
            ));
        }
    }
    out
}

/// Best-effort `Content-Type` from a file name's extension.
pub fn sniff_content_type(file_name: &str) -> &'static str {
    let ext = Path::new(file_name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "txt" | "log" => "text/plain",
        "html" | "htm" => "text/html",
        "css" => "text/css",
        "csv" => "text/csv",
        "md" => "text/markdown",
        "js" | "mjs" => "text/javascript",
        "json" => "application/json",
        "xml" => "application/xml",
        "yaml" | "yml" => "application/yaml",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "gz" => "application/gzip",
        "tar" => "application/x-tar",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "wasm" => "application/wasm",
        "proto" => "text/plain",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        _ => "application/octet-stream",
    }
}

/// Lay out `parts` as multipart segments; returns them with the total length.
pub fn layout(boundary: &str, parts: &[PreparedPart]) -> (Vec<Segment>, u64) {
    let mut segs: Vec<Segment> = Vec::with_capacity(parts.len() * 2 + 1);
    let mut total = 0u64;
    fn push(segs: &mut Vec<Segment>, total: &mut u64, b: Bytes) {
        *total += b.len() as u64;
        segs.push(Segment::Bytes(b));
    }
    for p in parts {
        let mut head = format!(
            "--{boundary}\r\nContent-Disposition: {}\r\n",
            disposition(&p.key, p.file_name.as_deref())
        );
        let ct = p.content_type.as_deref().or_else(|| {
            p.path.as_ref().map(|path| {
                sniff_content_type(&path.file_name().unwrap_or_default().to_string_lossy())
            })
        });
        if let Some(ct) = ct {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        for (k, v) in &p.headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        push(&mut segs, &mut total, Bytes::from(head));
        match &p.path {
            Some(path) => {
                total += p.len;
                segs.push(Segment::File(path.clone()));
            }
            None => push(&mut segs, &mut total, p.value.clone()),
        }
        push(&mut segs, &mut total, Bytes::from_static(b"\r\n"));
    }
    push(
        &mut segs,
        &mut total,
        Bytes::from(format!("--{boundary}--\r\n")),
    );
    (segs, total)
}

/// Stream segments as chunks of at most 64 KiB, reading files lazily.
pub fn stream(
    segs: Vec<Segment>,
) -> impl futures_util::Stream<Item = Result<Bytes, std::io::Error>> + Send + 'static {
    struct State {
        queue: VecDeque<Segment>,
        open: Option<tokio::fs::File>,
    }
    futures_util::stream::try_unfold(
        State {
            queue: segs.into(),
            open: None,
        },
        |mut st| async move {
            loop {
                if let Some(f) = st.open.as_mut() {
                    let mut buf = BytesMut::with_capacity(64 * 1024);
                    let n = f.read_buf(&mut buf).await?;
                    if n == 0 {
                        st.open = None;
                        continue;
                    }
                    return Ok(Some((buf.freeze(), st)));
                }
                match st.queue.pop_front() {
                    None => return Ok(None),
                    Some(Segment::Bytes(b)) => {
                        if b.is_empty() {
                            continue;
                        }
                        return Ok(Some((b, st)));
                    }
                    Some(Segment::File(p)) => st.open = Some(tokio::fs::File::open(p).await?),
                }
            }
        },
    )
}

/// A reqwest body streaming `segs`.
pub fn body(segs: Vec<Segment>) -> reqwest::Body {
    counted(segs, crate::spool::current().progress)
}

/// A reqwest body streaming `segs`, counting bytes into `progress`.
fn counted(
    segs: Vec<Segment>,
    progress: Option<std::sync::Arc<crate::spool::Progress>>,
) -> reqwest::Body {
    use futures_util::TryStreamExt;
    match progress {
        Some(p) => {
            reqwest::Body::wrap_stream(stream(segs).inspect_ok(move |b| p.add_sent(b.len() as u64)))
        }
        None => reqwest::Body::wrap_stream(stream(segs)),
    }
}

/// A reqwest body streaming one file.
pub fn file_body(path: PathBuf) -> reqwest::Body {
    body(vec![Segment::File(path)])
}

/// Render the whole multipart body into memory (tests and previews).
pub async fn render(boundary: &str, parts: &[PreparedPart]) -> std::io::Result<Vec<u8>> {
    use futures_util::TryStreamExt;
    let (segs, _) = layout(boundary, parts);
    let chunks: Vec<Bytes> = stream(segs).try_collect().await?;
    Ok(chunks.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposition_encodes_non_ascii_and_quotes() {
        assert_eq!(disposition("a", None), "form-data; name=\"a\"");
        assert_eq!(
            disposition("a\"b", Some("x.png")),
            "form-data; name=\"a%22b\"; filename=\"x.png\""
        );
        assert_eq!(
            disposition("f", Some("r\u{e9}sum\u{e9}.pdf")),
            "form-data; name=\"f\"; filename=\"r_sum_.pdf\"; filename*=UTF-8''r%C3%A9sum%C3%A9.pdf"
        );
    }

    #[test]
    fn boundary_is_parsed() {
        assert_eq!(
            boundary_of("multipart/form-data; boundary=abc").as_deref(),
            Some("abc")
        );
        assert_eq!(
            boundary_of("multipart/form-data; boundary=\"a b\"; x=1").as_deref(),
            Some("a b")
        );
        assert_eq!(boundary_of("multipart/form-data"), None);
    }

    #[test]
    fn sniffing() {
        assert_eq!(sniff_content_type("a.PNG"), "image/png");
        assert_eq!(sniff_content_type("noext"), "application/octet-stream");
    }
}
