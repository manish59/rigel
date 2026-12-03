//! Go and Rust targets.

use crate::esc::{Ctl, dq};
use crate::{BODY_FILE, CodegenOptions, NBody, Norm, PartKind};

/// Go `net/http`.
pub(crate) fn go(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let s = |v: &str| dq(v, Ctl::U4, false);
    let mut imports = vec!["fmt", "io", "net/http"];
    let mut body = String::new();
    let mut body_arg = "nil".to_string();
    let mut multipart = false;
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => {
            imports.push("strings");
            body.push_str(&format!("{i1}payload := strings.NewReader({})\n", s(t)));
            body_arg = "payload".into();
        }
        NBody::Binary => {
            imports.push("os");
            body.push_str(&format!(
                "{i1}payload, err := os.Open({})\n{i1}if err != nil {{\n{i2}fmt.Println(err)\n{i2}return\n{i1}}}\n{i1}defer payload.Close()\n",
                s(BODY_FILE)
            ));
            body_arg = "payload".into();
        }
        NBody::Multipart(parts) => {
            multipart = true;
            imports.extend(["bytes", "mime/multipart"]);
            body.push_str(&format!(
                "{i1}payload := &bytes.Buffer{{}}\n{i1}writer := multipart.NewWriter(payload)\n"
            ));
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => body.push_str(&format!(
                        "{i1}_ = writer.WriteField({}, {})\n",
                        s(&p.key),
                        s(v)
                    )),
                    PartKind::File(path) => {
                        if !imports.contains(&"os") {
                            imports.push("os");
                        }
                        body.push_str(&format!(
                            "{i1}{{\n{i2}file, err := os.Open({})\n{i2}if err != nil {{\n{i2}{i1}fmt.Println(err)\n{i2}{i1}return\n{i2}}}\n{i2}defer file.Close()\n{i2}part, _ := writer.CreateFormFile({}, {})\n{i2}_, _ = io.Copy(part, file)\n{i1}}}\n",
                            s(path),
                            s(&p.key),
                            s(path)
                        ));
                    }
                }
            }
            body.push_str(&format!(
                "{i1}if err := writer.Close(); err != nil {{\n{i2}fmt.Println(err)\n{i2}return\n{i1}}}\n"
            ));
            body_arg = "payload".into();
        }
    }
    let mut client = String::new();
    let mut fields = Vec::new();
    if let Some(ms) = o.timeout_ms {
        imports.push("time");
        fields.push(format!("Timeout: {ms} * time.Millisecond"));
    }
    if !o.follow_redirects {
        fields.push(
            "CheckRedirect: func(req *http.Request, via []*http.Request) error {\n__I2__return http.ErrUseLastResponse\n__I1__}"
                .replace("__I2__", &o.ind(3))
                .replace("__I1__", &o.ind(2)),
        );
    }
    if fields.is_empty() {
        client.push_str(&format!("{i1}client := &http.Client{{}}\n"));
    } else {
        client.push_str(&format!("{i1}client := &http.Client{{\n"));
        for f in &fields {
            client.push_str(&format!("{i2}{f},\n"));
        }
        client.push_str(&format!("{i1}}}\n"));
    }
    imports.sort_unstable();
    let mut out = String::from("package main\n\nimport (\n");
    for im in &imports {
        out.push_str(&format!("{i1}\"{im}\"\n"));
    }
    out.push_str(")\n\nfunc main() {\n");
    out.push_str(&body);
    out.push_str(&client);
    out.push_str(&format!(
        "{i1}req, err := http.NewRequest({}, {}, {body_arg})\n{i1}if err != nil {{\n{i2}fmt.Println(err)\n{i2}return\n{i1}}}\n",
        s(&n.method),
        s(&n.url)
    ));
    for (k, v) in &n.headers {
        if k.eq_ignore_ascii_case("host") {
            out.push_str(&format!("{i1}req.Host = {}\n", s(v)));
        } else {
            out.push_str(&format!("{i1}req.Header.Add({}, {})\n", s(k), s(v)));
        }
    }
    if multipart {
        out.push_str(&format!(
            "{i1}req.Header.Set(\"Content-Type\", writer.FormDataContentType())\n"
        ));
    }
    out.push_str(&format!(
        "{i1}res, err := client.Do(req)\n{i1}if err != nil {{\n{i2}fmt.Println(err)\n{i2}return\n{i1}}}\n{i1}defer res.Body.Close()\n\n{i1}data, err := io.ReadAll(res.Body)\n{i1}if err != nil {{\n{i2}fmt.Println(err)\n{i2}return\n{i1}}}\n{i1}fmt.Println(string(data))\n}}\n"
    ));
    out
}

/// Rust `reqwest` (async, tokio).
pub(crate) fn rust_reqwest(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let i3 = o.ind(3);
    let s = |v: &str| dq(v, Ctl::UBrace, false);
    let mut out = String::from(
        "#[tokio::main]\nasync fn main() -> Result<(), Box<dyn std::error::Error>> {\n",
    );
    let mut builder = Vec::new();
    if !o.follow_redirects {
        builder.push(".redirect(reqwest::redirect::Policy::none())".to_string());
    }
    if let Some(ms) = o.timeout_ms {
        builder.push(format!(".timeout(std::time::Duration::from_millis({ms}))"));
    }
    if builder.is_empty() {
        out.push_str(&format!("{i1}let client = reqwest::Client::new();\n"));
    } else {
        out.push_str(&format!("{i1}let client = reqwest::Client::builder()\n"));
        for b in &builder {
            out.push_str(&format!("{i2}{b}\n"));
        }
        out.push_str(&format!("{i2}.build()?;\n"));
    }
    if let NBody::Multipart(parts) = &n.body {
        out.push_str(&format!("{i1}let form = reqwest::multipart::Form::new()"));
        for p in parts {
            match &p.kind {
                PartKind::Text(v) => match &p.content_type {
                    Some(ct) => out.push_str(&format!(
                        "\n{i2}.part(\n{i3}{},\n{i3}reqwest::multipart::Part::text({}).mime_str({})?,\n{i2})",
                        s(&p.key),
                        s(v),
                        s(ct)
                    )),
                    None => out.push_str(&format!("\n{i2}.text({}, {})", s(&p.key), s(v))),
                },
                PartKind::File(path) => {
                    let mime = p
                        .content_type
                        .as_deref()
                        .map(|ct| format!(".mime_str({})?", s(ct)))
                        .unwrap_or_default();
                    out.push_str(&format!(
                        "\n{i2}.part(\n{i3}{},\n{i3}reqwest::multipart::Part::bytes(std::fs::read({})?).file_name({}){mime},\n{i2})",
                        s(&p.key),
                        s(path),
                        s(path)
                    ))
                }
            }
        }
        out.push_str(";\n");
    }
    let method = match n.method.as_str() {
        m @ ("GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS") => {
            format!("reqwest::Method::{m}")
        }
        m => format!("reqwest::Method::from_bytes({}.as_bytes())?", s(m)),
    };
    out.push_str(&format!(
        "{i1}let response = client\n{i2}.request({method}, {})\n",
        s(&n.url)
    ));
    for (k, v) in &n.headers {
        out.push_str(&format!("{i2}.header({}, {})\n", s(k), s(v)));
    }
    match &n.body {
        NBody::Text(t) => out.push_str(&format!("{i2}.body({})\n", s(t))),
        NBody::Binary => out.push_str(&format!("{i2}.body(std::fs::read({})?)\n", s(BODY_FILE))),
        NBody::Multipart(_) => out.push_str(&format!("{i2}.multipart(form)\n")),
        NBody::None => {}
    }
    out.push_str(&format!(
        "{i2}.send()\n{i2}.await?;\n{i1}println!(\"{{}}\", response.text().await?);\n{i1}Ok(())\n}}\n"
    ));
    out
}
