//! Python and JavaScript/Node targets.

use crate::esc::{Ctl, disp, dq};
use crate::{BODY_FILE, CodegenOptions, NBody, Norm, PartKind, secs, split_url};

fn s(v: &str) -> String {
    dq(v, Ctl::U4, false)
}

fn py_headers(n: &Norm, o: &CodegenOptions, extra: Option<&str>) -> String {
    let i1 = o.ind(1);
    let mut items: Vec<String> = n
        .headers
        .iter()
        .map(|(k, v)| format!("{i1}{}: {}", s(k), s(v)))
        .collect();
    if let Some(e) = extra {
        items.push(format!("{i1}{e}"));
    }
    if items.is_empty() {
        return String::new();
    }
    format!("headers = {{\n{}\n}}\n", items.join(",\n"))
}

/// Python `requests`.
pub(crate) fn python_requests(n: &Norm, o: &CodegenOptions) -> String {
    python_client(n, o, "requests", "data")
}

/// Python `httpx`. Unlike `requests` it takes a raw body as `content` and does not follow
/// redirects unless asked.
pub(crate) fn python_httpx(n: &Norm, o: &CodegenOptions) -> String {
    python_client(n, o, "httpx", "content")
}

/// The `requests`-shaped API: `lib.request(method, url, ...)`.
fn python_client(n: &Norm, o: &CodegenOptions, lib: &str, raw: &str) -> String {
    let i1 = o.ind(1);
    let mut out = format!("import {lib}\n\n");
    out.push_str(&format!("url = {}\n\n", s(&n.url)));
    let mut kwargs: Vec<String> = Vec::new();
    let hdrs = py_headers(n, o, None);
    if !hdrs.is_empty() {
        out.push_str(&hdrs);
        out.push('\n');
        kwargs.push("headers=headers".into());
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => {
            out.push_str(&format!("payload = {}.encode(\"utf-8\")\n\n", s(t)));
            kwargs.push(format!("{raw}=payload"));
        }
        NBody::Binary => {
            out.push_str(&format!(
                "with open({}, \"rb\") as f:\n{i1}payload = f.read()\n\n",
                s(BODY_FILE)
            ));
            kwargs.push(format!("{raw}=payload"));
        }
        NBody::Multipart(parts) => {
            out.push_str("files = [\n");
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        out.push_str(&format!("{i1}({}, (None, {})),\n", s(&p.key), s(v)))
                    }
                    PartKind::File(path) => out.push_str(&format!(
                        "{i1}({}, ({}, open({}, \"rb\"))),\n",
                        s(&p.key),
                        s(path),
                        s(path)
                    )),
                }
            }
            out.push_str("]\n\n");
            kwargs.push("files=files".into());
        }
    }
    match (lib, o.follow_redirects) {
        ("httpx", true) => kwargs.push("follow_redirects=True".into()),
        ("requests", false) => kwargs.push("allow_redirects=False".into()),
        _ => {}
    }
    if let Some(ms) = o.timeout_ms {
        kwargs.push(format!("timeout={}", secs(ms)));
    }
    let mut call = format!("response = {lib}.request({}, url", s(&n.method));
    for k in kwargs {
        call.push_str(", ");
        call.push_str(&k);
    }
    call.push_str(")\n\nprint(response.text)\n");
    out.push_str(&call);
    out
}

/// Python standard-library `http.client`.
pub(crate) fn python_http_client(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let (scheme, host, port, path) = split_url(&n.url);
    let cls = if scheme == "https" {
        "HTTPSConnection"
    } else {
        "HTTPConnection"
    };
    let mut conn = format!("http.client.{cls}({}", s(&host));
    if let Some(p) = port {
        conn.push_str(&format!(", {p}"));
    }
    if let Some(ms) = o.timeout_ms {
        conn.push_str(&format!(", timeout={}", secs(ms)));
    }
    conn.push(')');
    let mut out = format!("import http.client\n\nconn = {conn}\n");
    let mut boundary_hdr = None;
    let body_arg = match &n.body {
        NBody::None => "None".to_string(),
        NBody::Text(t) => {
            out.push_str(&format!("payload = {}.encode(\"utf-8\")\n", s(t)));
            "payload".into()
        }
        NBody::Binary => {
            out.push_str(&format!(
                "with open({}, \"rb\") as f:\n{i1}payload = f.read()\n",
                s(BODY_FILE)
            ));
            "payload".into()
        }
        NBody::Multipart(parts) => {
            out.push_str("boundary = \"----RigelFormBoundary7MA4YWxkTrZu0gW\"\npayload = b\"\"\n");
            for p in parts {
                let mut head = format!(
                    "--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"{}\\\"",
                    disp(&p.key).replace('\\', "\\\\")
                );
                match &p.kind {
                    PartKind::Text(v) => {
                        if let Some(ct) = &p.content_type {
                            head.push_str(&format!("\\r\\nContent-Type: {ct}"));
                        }
                        out.push_str(&format!(
                            "payload += (\"{head}\\r\\n\\r\\n\" + {} + \"\\r\\n\").encode(\"utf-8\")\n",
                            s(v)
                        ));
                    }
                    PartKind::File(path) => {
                        head.push_str(&format!(
                            "; filename=\\\"{}\\\"\\r\\nContent-Type: {}",
                            disp(path).replace('\\', "\\\\"),
                            p.content_type
                                .as_deref()
                                .unwrap_or("application/octet-stream")
                        ));
                        out.push_str(&format!(
                            "payload += (\"{head}\\r\\n\\r\\n\").encode(\"utf-8\")\nwith open({}, \"rb\") as f:\n{i1}payload += f.read() + b\"\\r\\n\"\n",
                            s(path)
                        ));
                    }
                }
            }
            out.push_str("payload += (\"--\" + boundary + \"--\\r\\n\").encode(\"utf-8\")\n");
            boundary_hdr =
                Some("\"Content-Type\": \"multipart/form-data; boundary=\" + boundary".to_string());
            "payload".into()
        }
    };
    out.push('\n');
    let hdrs = py_headers(n, o, boundary_hdr.as_deref());
    let hdr_arg = if hdrs.is_empty() { "{}" } else { "headers" };
    out.push_str(&hdrs);
    out.push_str(&format!(
        "conn.request({}, {}, {body_arg}, {hdr_arg})\nres = conn.getresponse()\ndata = res.read()\nprint(data.decode(\"utf-8\"))\n",
        s(&n.method),
        s(&path)
    ));
    out
}

fn js_headers(n: &Norm, o: &CodegenOptions, level: usize) -> String {
    let i = o.ind(level + 1);
    let items: Vec<String> = n
        .headers
        .iter()
        .map(|(k, v)| format!("{i}{}: {}", s(k), s(v)))
        .collect();
    format!("{{\n{}\n{}}}", items.join(",\n"), o.ind(level))
}

/// JS code (statements) that builds a `FormData` named `form`.
fn js_formdata(n: &Norm, o: &CodegenOptions) -> String {
    let mut out = String::from("const form = new FormData();\n");
    if let NBody::Multipart(parts) = &n.body {
        for p in parts {
            match &p.kind {
                PartKind::Text(v) => match &p.content_type {
                    Some(ct) => out.push_str(&format!(
                        "form.append({}, new Blob([{}], {{ type: {} }}));\n",
                        s(&p.key),
                        s(v),
                        s(ct)
                    )),
                    None => out.push_str(&format!("form.append({}, {});\n", s(&p.key), s(v))),
                },
                PartKind::File(path) => {
                    let ty = p
                        .content_type
                        .as_deref()
                        .map(|ct| format!(", {{ type: {} }}", s(ct)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "form.append({}, new Blob([fs.readFileSync({})]{ty}), {});\n",
                        s(&p.key),
                        s(path),
                        s(path)
                    ))
                }
            }
        }
    }
    let _ = o;
    out
}

fn js_needs_fs(n: &Norm) -> bool {
    match &n.body {
        NBody::Binary => true,
        NBody::Multipart(p) => p.iter().any(|p| matches!(p.kind, PartKind::File(_))),
        _ => false,
    }
}

fn js_body_expr(n: &Norm) -> Option<String> {
    match &n.body {
        NBody::Text(t) => Some(s(t)),
        NBody::Binary => Some(format!("fs.readFileSync({})", s(BODY_FILE))),
        NBody::Multipart(_) => Some("form".into()),
        NBody::None => None,
    }
}

/// JavaScript `fetch` (Node 18+ or browser-like runtimes).
pub(crate) fn js_fetch(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let mut out = String::new();
    if js_needs_fs(n) {
        out.push_str("const fs = require(\"fs\");\n\n");
    }
    if n.is_multipart() {
        out.push_str(&js_formdata(n, o));
        out.push('\n');
    }
    out.push_str("const options = {\n");
    out.push_str(&format!("{i1}method: {},\n", s(&n.method)));
    if !n.headers.is_empty() {
        out.push_str(&format!("{i1}headers: {},\n", js_headers(n, o, 1)));
    }
    if let Some(b) = js_body_expr(n) {
        out.push_str(&format!("{i1}body: {b},\n"));
    }
    if !o.follow_redirects {
        out.push_str(&format!("{i1}redirect: \"manual\",\n"));
    }
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!("{i1}signal: AbortSignal.timeout({ms}),\n"));
    }
    out.push_str("};\n\n");
    out.push_str(&format!(
        "fetch({}, options)\n{i1}.then((response) => response.text())\n{i1}.then((text) => console.log(text))\n{i1}.catch((error) => console.error(error));\n",
        s(&n.url)
    ));
    out
}

/// JavaScript `axios`.
pub(crate) fn js_axios(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let mut out = String::from("const axios = require(\"axios\");\n");
    if js_needs_fs(n) {
        out.push_str("const fs = require(\"fs\");\n");
    }
    out.push('\n');
    if n.is_multipart() {
        out.push_str(&js_formdata(n, o));
        out.push('\n');
    }
    out.push_str("const config = {\n");
    out.push_str(&format!("{i1}method: {},\n", s(&n.method.to_lowercase())));
    out.push_str(&format!("{i1}url: {},\n", s(&n.url)));
    if !n.headers.is_empty() {
        out.push_str(&format!("{i1}headers: {},\n", js_headers(n, o, 1)));
    }
    if let Some(b) = js_body_expr(n) {
        out.push_str(&format!("{i1}data: {b},\n"));
    }
    if !o.follow_redirects {
        out.push_str(&format!("{i1}maxRedirects: 0,\n"));
    }
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!("{i1}timeout: {ms},\n"));
    }
    out.push_str("};\n\n");
    out.push_str(&format!(
        "axios\n{i1}.request(config)\n{i1}.then((response) => console.log(typeof response.data === \"string\" ? response.data : JSON.stringify(response.data)))\n{i1}.catch((error) => console.error(error));\n"
    ));
    out
}

/// Node.js built-in `https`/`http` module.
pub(crate) fn node_https(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let (scheme, host, port, path) = split_url(&n.url);
    let module = if scheme == "https" { "https" } else { "http" };
    let mut out = format!("const {module} = require(\"{module}\");\n");
    if js_needs_fs(n) {
        out.push_str("const fs = require(\"fs\");\n");
    }
    out.push('\n');
    let mut headers = n.headers.clone();
    let mut data = None;
    match &n.body {
        NBody::Multipart(parts) => {
            out.push_str(
                "const boundary = \"----RigelFormBoundary7MA4YWxkTrZu0gW\";\nconst chunks = [];\n",
            );
            for p in parts {
                let name = disp(&p.key);
                match &p.kind {
                    PartKind::Text(v) => out.push_str(&format!(
                        "chunks.push(Buffer.from(\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"\\r\\n\\r\\n\" + {} + \"\\r\\n\", \"utf8\"));\n",
                        s(&name),
                        s(v)
                    )),
                    PartKind::File(path) => out.push_str(&format!(
                        "chunks.push(Buffer.from(\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"; filename=\\\"\" + {} + \"\\\"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n\", \"utf8\"));\nchunks.push(fs.readFileSync({}));\nchunks.push(Buffer.from(\"\\r\\n\"));\n",
                        s(&name),
                        s(&disp(path)),
                        s(path)
                    )),
                }
            }
            out.push_str("chunks.push(Buffer.from(\"--\" + boundary + \"--\\r\\n\"));\nconst postData = Buffer.concat(chunks);\n\n");
            headers.push((
                "Content-Type".into(),
                "multipart/form-data; boundary=----RigelFormBoundary7MA4YWxkTrZu0gW".into(),
            ));
            data = Some("postData".to_string());
        }
        NBody::Text(t) => {
            out.push_str(&format!(
                "const postData = Buffer.from({}, \"utf8\");\n\n",
                s(t)
            ));
            data = Some("postData".into());
        }
        NBody::Binary => {
            out.push_str(&format!(
                "const postData = fs.readFileSync({});\n\n",
                s(BODY_FILE)
            ));
            data = Some("postData".into());
        }
        NBody::None => {}
    }
    let hdr_items: Vec<String> = headers
        .iter()
        .map(|(k, v)| format!("{i2}{}: {}", s(k), s(v)))
        .collect();
    out.push_str("const options = {\n");
    out.push_str(&format!("{i1}method: {},\n", s(&n.method)));
    out.push_str(&format!("{i1}hostname: {},\n", s(&host)));
    if let Some(p) = port {
        out.push_str(&format!("{i1}port: {p},\n"));
    }
    out.push_str(&format!("{i1}path: {},\n", s(&path)));
    if !hdr_items.is_empty() {
        out.push_str(&format!(
            "{i1}headers: {{\n{}\n{i1}}},\n",
            hdr_items.join(",\n")
        ));
    }
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!("{i1}timeout: {ms},\n"));
    }
    out.push_str("};\n\n");
    out.push_str(&format!(
        "const req = {module}.request(options, (res) => {{\n{i1}const parts = [];\n{i1}res.on(\"data\", (chunk) => parts.push(chunk));\n{i1}res.on(\"end\", () => console.log(Buffer.concat(parts).toString()));\n{i1}res.on(\"error\", (error) => console.error(error));\n}});\n\nreq.on(\"error\", (error) => console.error(error));\n"
    ));
    if !o.follow_redirects {
        out.push_str("// Note: the https module never follows redirects automatically.\n");
    }
    match data {
        Some(d) => out.push_str(&format!("req.end({d});\n")),
        None => out.push_str("req.end();\n"),
    }
    out
}
