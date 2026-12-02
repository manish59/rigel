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
            // curl.exe parses its command line with the MSVCRT rules, and
            // Windows PowerShell does not escape embedded quotes for it.
            Flavor::PowerShell => esc::ps(&esc::msvcrt(s)),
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
    let mut cmd_body_file = false;
    if f == Flavor::Cmd {
        // cmd.exe cannot quote `"` or line breaks safely (`" & calc & "`
        // would run a command), so such values are refused; a text body is
        // read from a file instead.
        let mut bad = !esc::cmd_safe(&n.method) || !esc::cmd_safe(&n.url);
        for (k, v) in &n.headers {
            bad |= !esc::cmd_safe(k) || !esc::cmd_safe(v);
        }
        match &n.body {
            NBody::Text(t) => cmd_body_file = !esc::cmd_safe(t),
            NBody::Multipart(parts) => {
                for p in parts {
                    bad |= !esc::cmd_safe(&form_key(&p.key));
                    match &p.kind {
                        PartKind::Text(v) => bad |= !esc::cmd_safe(v),
                        PartKind::File(path) => {
                            bad |= !esc::cmd_safe(path) || path.contains([';', ',']);
                        }
                    }
                }
            }
            _ => {}
        }
        if bad {
            return "REM This request has values with quotes or line breaks that cmd.exe cannot\nREM quote safely. Use the PowerShell or bash cURL snippet instead.\n".into();
        }
    }
    let quoted = std::cell::Cell::new(false);
    let q = |s: &str| {
        if s.contains('"') {
            quoted.set(true);
        }
        f.quote(s)
    };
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
    if n.url.starts_with('-') {
        first.push_str(" --url");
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
        NBody::Text(_) if cmd_body_file => {
            args.push(format!("--data-binary {}", q("@body.txt")));
        }
        NBody::Text(t) => args.push(format!("--data-raw {}", q(t))),
        NBody::Binary => args.push(format!("--data-binary {}", q(&format!("@{BODY_FILE}")))),
        NBody::Multipart(parts) => {
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => match &p.content_type {
                        Some(ct) => args.push(format!(
                            "--form {}",
                            q(&format!(
                                "{}=\"{}\";type={ct}",
                                form_key(&p.key),
                                v.replace('\\', "\\\\").replace('"', "\\\"")
                            ))
                        )),
                        None => args.push(format!(
                            "--form-string {}",
                            q(&format!("{}={}", form_key(&p.key), v))
                        )),
                    },
                    PartKind::File(path) if f == Flavor::Cmd => {
                        args.push(format!(
                            "--form {}",
                            q(&format!("{}=@{path}{}", form_key(&p.key), type_opt(p)))
                        ));
                    }
                    PartKind::File(path) => {
                        let path = path.replace('\\', "\\\\").replace('"', "\\\"");
                        args.push(format!(
                            "--form {}",
                            q(&format!("{}=@\"{path}\"{}", form_key(&p.key), type_opt(p)))
                        ));
                    }
                }
            }
        }
    }
    let mut out = join_lines(first, args, f.cont(), o);
    if cmd_body_file {
        out = format!(
            "REM The body has quotes or line breaks cmd.exe cannot quote: save it to body.txt.\n{out}"
        );
    }
    if f == Flavor::PowerShell && quoted.get() {
        out = format!(
            "# Embedded quotes are escaped for curl.exe. If you run PowerShell 7.3+, first set\n# $PSNativeCommandArgumentPassing = 'Legacy' so they are not escaped twice.\n{out}"
        );
    }
    out
}

/// Multipart field name made safe for curl's `--form` syntax, where
/// `=`, `;`, `@`, `<` and `"` (and line breaks) have special meaning.
fn form_key(k: &str) -> String {
    let mut o = String::with_capacity(k.len());
    for c in k.chars() {
        match c {
            '=' | ';' | '@' | '<' | '"' | '\r' | '\n' | '\0' => {
                o.push_str(&format!("%{:02X}", c as u32));
            }
            c => o.push(c),
        }
    }
    o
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
    let dashes = if n.url.starts_with('-') { " --" } else { "" };
    first.push_str(&format!(" {}{dashes} {}", n.method, q(&n.url)));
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
                PartKind::File(path) => args.push(q(&format!(
                    "{}@{}{}",
                    item_esc(&p.key),
                    item_esc(path),
                    type_opt(p)
                ))),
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
    if n.url.starts_with('-') {
        args.push(format!("-- {}", q(&n.url)));
    } else {
        args.push(q(&n.url));
    }
    join_lines(first, args, " \\", o)
}

/// `;type=...` suffix for a form part, when it has an explicit content type.
fn type_opt(p: &crate::Part) -> String {
    p.content_type
        .as_deref()
        .map(|ct| format!(";type={ct}"))
        .unwrap_or_default()
}
