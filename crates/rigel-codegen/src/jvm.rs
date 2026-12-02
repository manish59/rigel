//! Java and Kotlin targets.

use crate::esc::{Ctl, disp, dq};
use crate::{BODY_FILE, CodegenOptions, NBody, Norm, PartKind};

/// Headers `java.net.http` refuses to set.
const JAVA_RESTRICTED: [&str; 5] = ["host", "content-length", "connection", "expect", "upgrade"];

/// Java `java.net.http` (JDK 11+).
pub(crate) fn java_http(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let i3 = o.ind(3);
    let s = |v: &str| dq(v, Ctl::U4, false);
    let mut out = String::from(
        "import java.net.URI;\nimport java.net.http.HttpClient;\nimport java.net.http.HttpRequest;\nimport java.net.http.HttpResponse;\n",
    );
    let mut body_code = String::new();
    let publisher = match &n.body {
        NBody::None => "HttpRequest.BodyPublishers.noBody()".to_string(),
        NBody::Text(t) => format!("HttpRequest.BodyPublishers.ofString({})", s(t)),
        NBody::Binary => {
            out.push_str("import java.nio.file.Path;\n");
            format!(
                "HttpRequest.BodyPublishers.ofFile(Path.of({}))",
                s(BODY_FILE)
            )
        }
        NBody::Multipart(parts) => {
            out.push_str("import java.io.ByteArrayOutputStream;\nimport java.nio.charset.StandardCharsets;\nimport java.nio.file.Files;\nimport java.nio.file.Path;\n");
            body_code.push_str(&format!(
                "{i2}String boundary = \"----RigelFormBoundary7MA4YWxkTrZu0gW\";\n{i2}ByteArrayOutputStream out = new ByteArrayOutputStream();\n"
            ));
            for p in parts {
                let name = disp(&p.key);
                match &p.kind {
                    PartKind::Text(v) => body_code.push_str(&format!(
                        "{i2}out.write((\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"\\r\\n\\r\\n\" + {} + \"\\r\\n\").getBytes(StandardCharsets.UTF_8));\n",
                        s(&name),
                        s(v)
                    )),
                    PartKind::File(path) => body_code.push_str(&format!(
                        "{i2}out.write((\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"; filename=\\\"\" + {} + \"\\\"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n\").getBytes(StandardCharsets.UTF_8));\n{i2}out.write(Files.readAllBytes(Path.of({})));\n{i2}out.write(\"\\r\\n\".getBytes(StandardCharsets.UTF_8));\n",
                        s(&name),
                        s(&disp(path)),
                        s(path)
                    )),
                }
            }
            body_code.push_str(&format!(
                "{i2}out.write((\"--\" + boundary + \"--\\r\\n\").getBytes(StandardCharsets.UTF_8));\n"
            ));
            "HttpRequest.BodyPublishers.ofByteArray(out.toByteArray())".into()
        }
    };
    if o.timeout_ms.is_some() {
        out.push_str("import java.time.Duration;\n");
    }
    out.push_str(&format!(
        "\npublic class Main {{\n{i1}public static void main(String[] args) throws Exception {{\n"
    ));
    out.push_str(&body_code);
    let redirect = if o.follow_redirects {
        "NORMAL"
    } else {
        "NEVER"
    };
    out.push_str(&format!(
        "{i2}HttpClient client = HttpClient.newBuilder()\n{i3}.followRedirects(HttpClient.Redirect.{redirect})\n{i3}.build();\n"
    ));
    out.push_str(&format!(
        "{i2}HttpRequest request = HttpRequest.newBuilder()\n{i3}.uri(URI.create({}))\n",
        s(&n.url)
    ));
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!("{i3}.timeout(Duration.ofMillis({ms}))\n"));
    }
    for (k, v) in &n.headers {
        if JAVA_RESTRICTED.iter().any(|r| k.eq_ignore_ascii_case(r)) {
            out.push_str(&format!(
                "{i3}// restricted by java.net.http, set by the client: {k}\n"
            ));
        } else {
            out.push_str(&format!("{i3}.header({}, {})\n", s(k), s(v)));
        }
    }
    if n.is_multipart() {
        out.push_str(&format!(
            "{i3}.header(\"Content-Type\", \"multipart/form-data; boundary=\" + boundary)\n"
        ));
    }
    out.push_str(&format!(
        "{i3}.method({}, {publisher})\n{i3}.build();\n",
        s(&n.method)
    ));
    out.push_str(&format!(
        "{i2}HttpResponse<String> response = client.send(request, HttpResponse.BodyHandlers.ofString());\n{i2}System.out.println(response.body());\n{i1}}}\n}}\n"
    ));
    out
}

/// OkHttp from Java or Kotlin.
pub(crate) fn okhttp(n: &Norm, o: &CodegenOptions, kotlin: bool) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let i3 = o.ind(3);
    let s = |v: &str| dq(v, Ctl::U4, kotlin);
    let semi = if kotlin { "" } else { ";" };
    let mut out = String::new();
    out.push_str("import okhttp3.*");
    out.push_str(if kotlin { "\n" } else { ";\n" });
    if kotlin {
        out.push_str("import okhttp3.MediaType.Companion.toMediaTypeOrNull\nimport okhttp3.RequestBody.Companion.toRequestBody\nimport okhttp3.RequestBody.Companion.asRequestBody\nimport java.io.File\nimport java.util.concurrent.TimeUnit\n\nfun main() {\n");
    } else {
        out.push_str("import java.io.File;\nimport java.nio.charset.StandardCharsets;\nimport java.util.concurrent.TimeUnit;\n\npublic class Main {\n");
        out.push_str(&format!(
            "{i1}public static void main(String[] args) throws Exception {{\n"
        ));
    }
    // Body indentation level: Java is nested one deeper than Kotlin.
    let (b, bi) = if kotlin {
        (i1.clone(), i2.clone())
    } else {
        (i2.clone(), i3.clone())
    };
    let ct = n.header("Content-Type").map(str::to_owned);
    let media = |ct: &Option<String>| match ct {
        Some(c) if kotlin => format!("{}.toMediaTypeOrNull()", s(c)),
        Some(c) => format!("MediaType.parse({})", s(c)),
        None => "null".to_string(),
    };
    let mut builder = vec![];
    if !o.follow_redirects {
        builder.push(".followRedirects(false)".to_string());
        builder.push(".followSslRedirects(false)".to_string());
    }
    if let Some(ms) = o.timeout_ms {
        builder.push(format!(".callTimeout({ms}, TimeUnit.MILLISECONDS)"));
    }
    let new_client = if kotlin {
        "OkHttpClient.Builder()"
    } else {
        "new OkHttpClient.Builder()"
    };
    let decl = if kotlin { "val" } else { "OkHttpClient" };
    out.push_str(&format!("{b}{decl} client = {new_client}\n"));
    for x in &builder {
        out.push_str(&format!("{bi}{x}\n"));
    }
    out.push_str(&format!("{bi}.build(){semi}\n"));
    let bytes_of = |t: &str| {
        if kotlin {
            format!("{}.toByteArray(Charsets.UTF_8)", s(t))
        } else {
            format!("{}.getBytes(StandardCharsets.UTF_8)", s(t))
        }
    };
    let body_decl = if kotlin {
        "val body: RequestBody?"
    } else {
        "RequestBody body"
    };
    let needs_body = matches!(n.method.as_str(), "POST" | "PUT" | "PATCH");
    match &n.body {
        NBody::None => {
            let v = if needs_body {
                if kotlin {
                    "ByteArray(0).toRequestBody(null)".to_string()
                } else {
                    "RequestBody.create(new byte[0], null)".to_string()
                }
            } else {
                "null".to_string()
            };
            out.push_str(&format!("{b}{body_decl} = {v}{semi}\n"));
        }
        NBody::Text(t) => {
            let v = if kotlin {
                format!("{}.toRequestBody({})", bytes_of(t), media(&ct))
            } else {
                format!("RequestBody.create({}, {})", bytes_of(t), media(&ct))
            };
            out.push_str(&format!("{b}{body_decl} = {v}{semi}\n"));
        }
        NBody::Binary => {
            let v = if kotlin {
                format!("File({}).asRequestBody({})", s(BODY_FILE), media(&ct))
            } else {
                format!(
                    "RequestBody.create(new File({}), {})",
                    s(BODY_FILE),
                    media(&ct)
                )
            };
            out.push_str(&format!("{b}{body_decl} = {v}{semi}\n"));
        }
        NBody::Multipart(parts) => {
            let nb = if kotlin {
                "MultipartBody.Builder()"
            } else {
                "new MultipartBody.Builder()"
            };
            out.push_str(&format!(
                "{b}{body_decl} = {nb}\n{bi}.setType(MultipartBody.FORM)\n"
            ));
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        out.push_str(&format!("{bi}.addFormDataPart({}, {})\n", s(&p.key), s(v)))
                    }
                    PartKind::File(path) => {
                        let mt = if kotlin {
                            "\"application/octet-stream\".toMediaTypeOrNull()".to_string()
                        } else {
                            "MediaType.parse(\"application/octet-stream\")".to_string()
                        };
                        let rb = if kotlin {
                            format!("File({}).asRequestBody({mt})", s(path))
                        } else {
                            format!("RequestBody.create(new File({}), {mt})", s(path))
                        };
                        out.push_str(&format!(
                            "{bi}.addFormDataPart({}, {}, {rb})\n",
                            s(&p.key),
                            s(path)
                        ));
                    }
                }
            }
            out.push_str(&format!("{bi}.build(){semi}\n"));
        }
    }
    let new_req = if kotlin {
        "Request.Builder()"
    } else {
        "new Request.Builder()"
    };
    let rdecl = if kotlin { "val" } else { "Request" };
    out.push_str(&format!(
        "{b}{rdecl} request = {new_req}\n{bi}.url({})\n",
        s(&n.url)
    ));
    out.push_str(&format!("{bi}.method({}, body)\n", s(&n.method)));
    for (k, v) in &n.headers {
        out.push_str(&format!("{bi}.addHeader({}, {})\n", s(k), s(v)));
    }
    out.push_str(&format!("{bi}.build(){semi}\n"));
    if kotlin {
        out.push_str(&format!(
            "{b}client.newCall(request).execute().use {{ response ->\n{bi}println(response.body?.string())\n{b}}}\n}}\n"
        ));
    } else {
        out.push_str(&format!(
            "{b}try (Response response = client.newCall(request).execute()) {{\n{bi}System.out.println(response.body().string());\n{b}}}\n{i1}}}\n}}\n"
        ));
    }
    out
}
