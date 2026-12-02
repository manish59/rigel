//! curl (bash, cmd, PowerShell), HTTPie and wget.

use crate::esc;
use crate::{BODY_FILE, CodegenOptions, NBody, Norm, PartKind, secs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavor {
    Bash,
    Cmd,
    PowerShell,
}

impl Flavor {
    fn quote(self, s: &str) -> String {
        match self {
            Flavor::Bash => esc::sh(s),
            Flavor::Cmd => esc::cmd(s),
            Flavor::PowerShell => esc::ps(s),
        }
    }
    fn cont(self) -> &'static str {
        match self {
            Flavor::Bash => " \\",
            Flavor::Cmd => " ^",
            Flavor::PowerShell => " `",
        }
    }
    fn bin(self) -> &'static str {
        match self {
            Flavor::PowerShell => "curl.exe",
            _ => "curl",
        }
    }
}

fn join_lines(first: String, args: Vec<String>, cont: &str, o: &CodegenOptions) -> String {
    let mut out = first;
    for a in args {
        out.push_str(cont);
        out.push('\n');
        out.push_str(&o.ind(1));
        out.push_str(&a);
    }
    out.push('\n');
    out
}

/// curl command line.
pub(crate) fn curl(n: &Norm, o: &CodegenOptions, f: Flavor) -> String {
    let q = |s: &str| f.quote(s);
    let mut first = f.bin().to_owned();
    if o.follow_redirects {
        first.push_str(" --location");
    }
    if let Some(ms) = o.timeout_ms {
        first.push_str(&format!(" --max-time {}", secs(ms)));
    }
    let m = n.method.as_str();
    let omit_method = (m == "GET" && !n.has_body()) || (m == "POST" && n.has_body());
    if m == "HEAD" {
        first.push_str(" --head");
    } else if !omit_method {
        first.push_str(&format!(" --request {}", q(m)));
    }
    first.push(' ');
    first.push_str(&q(&n.url));
    let mut args = Vec::new();
    for (k, v) in &n.headers {
        if v.is_empty() {
            args.push(format!("--header {}", q(&format!("{k};"))));
        } else {
            args.push(format!("--header {}", q(&format!("{k}: {v}"))));
        }
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => args.push(format!("--data-raw {}", q(t))),
        NBody::Binary => args.push(format!("--data-binary {}", q(&format!("@{BODY_FILE}")))),
        NBody::Multipart(parts) => {
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        args.push(format!("--form-string {}", q(&format!("{}={}", p.key, v))))
                    }
                    PartKind::File(path) => {
                        let path = path.replace('\\', "\\\\").replace('"', "\\\"");
                        args.push(format!("--form {}", q(&format!("{}=@\"{path}\"", p.key))));
                    }
                }
            }
        }
    }
    join_lines(first, args, f.cont(), o)
}

/// HTTPie command line.
pub(crate) fn httpie(n: &Norm, o: &CodegenOptions) -> String {
    let q = esc::sh;
    let mut first = String::from("http --ignore-stdin");
    if o.follow_redirects {
        first.push_str(" --follow");
    }
    if let Some(ms) = o.timeout_ms {
        first.push_str(&format!(" --timeout={}", secs(ms)));
    }
    if n.is_multipart() {
        first.push_str(" --multipart");
    }
    if matches!(&n.body, NBody::Text(_)) {
        first.push_str(" --raw");
    }
    let mut args = Vec::new();
    if let NBody::Text(t) = &n.body {
        // --raw takes its value as the next argument.
        let last = format!("{} {}", first, q(t));
        first = last;
    }
    first.push_str(&format!(" {} {}", n.method, q(&n.url)));
    let item_esc = |s: &str| {
        let mut o = String::new();
        for c in s.chars() {
            if matches!(c, '\\' | '=' | '@' | ':' | ';') {
                o.push('\\');
            }
            o.push(c);
        }
        o
    };
    for (k, v) in &n.headers {
        if v.is_empty() {
            args.push(q(&format!("{k};")));
        } else {
            args.push(q(&format!("{k}:{v}")));
        }
    }
    if let NBody::Multipart(parts) = &n.body {
        for p in parts {
            match &p.kind {
                PartKind::Text(v) => args.push(q(&format!("{}={}", item_esc(&p.key), v))),
                PartKind::File(path) => args.push(q(&format!("{}@{}", item_esc(&p.key), path))),
            }
        }
    }
    let mut out = join_lines(first, args, " \\", o);
    if matches!(n.body, NBody::Binary) {
        out.pop();
        out.push_str(&format!(" < {BODY_FILE}\n"));
        out = out.replacen("--ignore-stdin ", "", 1);
    }
    out
}

/// wget command line.
pub(crate) fn wget(n: &Norm, o: &CodegenOptions) -> String {
    let q = esc::sh;
    if n.is_multipart() {
        return "# wget cannot send multipart/form-data; use the cURL snippet instead.\n".into();
    }
    let mut first = String::from("wget --quiet");
    first.push_str(&format!(" --method {}", q(&n.method)));
    if !o.follow_redirects {
        first.push_str(" --max-redirect=0");
    }
    if let Some(ms) = o.timeout_ms {
        first.push_str(&format!(" --timeout={}", secs(ms)));
    }
    let mut args = Vec::new();
    for (k, v) in &n.headers {
        args.push(format!("--header {}", q(&format!("{k}: {v}"))));
    }
    match &n.body {
        NBody::Text(t) => args.push(format!("--body-data {}", q(t))),
        NBody::Binary => args.push(format!("--body-file {BODY_FILE}")),
        _ => {}
    }
    args.push("-O -".into());
    args.push(q(&n.url));
    join_lines(first, args, " \\", o)
}
