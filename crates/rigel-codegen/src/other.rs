//! C#, PHP, Ruby, Swift, Dart and PowerShell targets.

use crate::esc::{Ctl, disp, dq, ps, sq};
use crate::{BODY_FILE, CodegenOptions, NBody, Norm, PartKind, secs, split_url};

fn is_content_header(k: &str) -> bool {
    k.as_bytes()
        .get(..8)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"content-"))
        && k.len() > 8
}

/// C# `HttpClient`.
pub(crate) fn csharp(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let s = |v: &str| dq(v, Ctl::U4, false);
    let mut out = String::from(
        "using System;\nusing System.IO;\nusing System.Net.Http;\nusing System.Text;\n\n",
    );
    let mut handler = String::new();
    if !o.follow_redirects {
        handler = "new HttpClientHandler { AllowAutoRedirect = false }".into();
    }
    let ctor = match (handler.is_empty(), o.timeout_ms) {
        (true, None) => "new HttpClient()".to_string(),
        (true, Some(ms)) => {
            format!("new HttpClient() {{ Timeout = TimeSpan.FromMilliseconds({ms}) }}")
        }
        (false, None) => format!("new HttpClient({handler})"),
        (false, Some(ms)) => {
            format!("new HttpClient({handler}) {{ Timeout = TimeSpan.FromMilliseconds({ms}) }}")
        }
    };
    out.push_str(&format!("using var client = {ctor};\n"));
    out.push_str(&format!(
        "var request = new HttpRequestMessage(new HttpMethod({}), {});\n",
        s(&n.method),
        s(&n.url)
    ));
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => out.push_str(&format!(
            "request.Content = new StringContent({}, Encoding.UTF8);\n",
            s(t)
        )),
        NBody::Binary => out.push_str(&format!(
            "request.Content = new ByteArrayContent(File.ReadAllBytes({}));\n",
            s(BODY_FILE)
        )),
        NBody::Multipart(parts) => {
            out.push_str("var content = new MultipartFormDataContent();\n");
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => out.push_str(&format!(
                        "content.Add(new StringContent({}), {});\n",
                        s(v),
                        s(&p.key)
                    )),
                    PartKind::File(path) => out.push_str(&format!(
                        "content.Add(new ByteArrayContent(File.ReadAllBytes({})), {}, {});\n",
                        s(path),
                        s(&p.key),
                        s(path)
                    )),
                }
            }
            out.push_str("request.Content = content;\n");
        }
    }
    for (k, v) in &n.headers {
        if is_content_header(k) && n.has_body() {
            out.push_str(&format!(
                "request.Content.Headers.Remove({});\nrequest.Content.Headers.TryAddWithoutValidation({}, {});\n",
                s(k),
                s(k),
                s(v)
            ));
        } else {
            out.push_str(&format!(
                "request.Headers.TryAddWithoutValidation({}, {});\n",
                s(k),
                s(v)
            ));
        }
    }
    let _ = i1;
    out.push_str(
        "var response = await client.SendAsync(request);\nConsole.WriteLine(await response.Content.ReadAsStringAsync());\n",
    );
    out
}

/// PHP with the cURL extension.
pub(crate) fn php_curl(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let mut out = String::from("<?php\n\n$curl = curl_init();\n\ncurl_setopt_array($curl, [\n");
    out.push_str(&format!("{i1}CURLOPT_URL => {},\n", sq(&n.url)));
    out.push_str(&format!("{i1}CURLOPT_RETURNTRANSFER => true,\n"));
    out.push_str(&format!(
        "{i1}CURLOPT_FOLLOWLOCATION => {},\n",
        o.follow_redirects
    ));
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!("{i1}CURLOPT_TIMEOUT_MS => {ms},\n"));
    }
    if n.method == "HEAD" {
        out.push_str(&format!("{i1}CURLOPT_NOBODY => true,\n"));
    } else {
        out.push_str(&format!(
            "{i1}CURLOPT_CUSTOMREQUEST => {},\n",
            sq(&n.method)
        ));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => out.push_str(&format!("{i1}CURLOPT_POSTFIELDS => {},\n", sq(t))),
        NBody::Binary => out.push_str(&format!(
            "{i1}CURLOPT_POSTFIELDS => file_get_contents({}),\n",
            sq(BODY_FILE)
        )),
        NBody::Multipart(parts) => {
            out.push_str(&format!("{i1}CURLOPT_POSTFIELDS => [\n"));
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        out.push_str(&format!("{i2}{} => {},\n", sq(&p.key), sq(v)))
                    }
                    PartKind::File(path) => out.push_str(&format!(
                        "{i2}{} => new CURLFile({}, '', {}),\n",
                        sq(&p.key),
                        sq(path),
                        sq(path)
                    )),
                }
            }
            out.push_str(&format!("{i1}],\n"));
        }
    }
    if !n.headers.is_empty() {
        out.push_str(&format!("{i1}CURLOPT_HTTPHEADER => [\n"));
        for (k, v) in &n.headers {
            let line = if v.is_empty() {
                format!("{k};")
            } else {
                format!("{k}: {v}")
            };
            out.push_str(&format!("{i2}{},\n", sq(&line)));
        }
        out.push_str(&format!("{i1}],\n"));
    }
    out.push_str("]);\n\n$response = curl_exec($curl);\ncurl_close($curl);\n\necho $response;\n");
    out
}

/// PHP with Guzzle.
pub(crate) fn php_guzzle(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let mut out = String::from(
        "<?php\n\nrequire 'vendor/autoload.php';\n\nuse GuzzleHttp\\Client;\nuse GuzzleHttp\\Psr7\\Request;\n\n",
    );
    let mut opts = Vec::new();
    if !o.follow_redirects {
        opts.push("'allow_redirects' => false".to_string());
    }
    if let Some(ms) = o.timeout_ms {
        opts.push(format!("'timeout' => {}", secs(ms)));
    }
    out.push_str(&format!("$client = new Client([{}]);\n", opts.join(", ")));
    if n.headers.is_empty() {
        out.push_str("$headers = [];\n");
    } else {
        out.push_str("$headers = [\n");
        for (k, v) in &n.headers {
            out.push_str(&format!("{i1}{} => {},\n", sq(k), sq(v)));
        }
        out.push_str("];\n");
    }
    let mut call_opts = String::new();
    let body = match &n.body {
        NBody::None => "null".to_string(),
        NBody::Text(t) => sq(t),
        NBody::Binary => format!("file_get_contents({})", sq(BODY_FILE)),
        NBody::Multipart(parts) => {
            out.push_str("$options = [\n");
            out.push_str(&format!("{i1}'multipart' => [\n"));
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => out.push_str(&format!(
                        "{i2}['name' => {}, 'contents' => {}],\n",
                        sq(&p.key),
                        sq(v)
                    )),
                    PartKind::File(path) => out.push_str(&format!(
                        "{i2}['name' => {}, 'contents' => fopen({}, 'r'), 'filename' => {}],\n",
                        sq(&p.key),
                        sq(path),
                        sq(path)
                    )),
                }
            }
            out.push_str(&format!("{i1}],\n];\n"));
            call_opts = ", $options".into();
            "null".to_string()
        }
    };
    out.push_str(&format!(
        "$request = new Request({}, {}, $headers, {body});\n$response = $client->send($request{call_opts});\necho $response->getBody();\n",
        sq(&n.method),
        sq(&n.url)
    ));
    out
}

/// Elixir string literal; `#{` would interpolate, so it is escaped.
fn ex(v: &str) -> String {
    dq(v, Ctl::U4, false).replace("#{", "\\#{")
}

/// Elixir with `Req`.
pub(crate) fn elixir_req(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let i2 = o.ind(2);
    let mut out = String::from("Mix.install([:req])\n\n");
    let method = match n.method.as_str() {
        m @ ("GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS") => {
            format!(":{}", m.to_lowercase())
        }
        m => ex(m),
    };
    let mut opts = vec![format!("method: {method}"), format!("url: {}", ex(&n.url))];
    if !n.headers.is_empty() {
        let items: Vec<String> = n
            .headers
            .iter()
            .map(|(k, v)| format!("{i2}{{{}, {}}}", ex(k), ex(v)))
            .collect();
        opts.push(format!("headers: [\n{}\n{i1}]", items.join(",\n")));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => opts.push(format!("body: {}", ex(t))),
        NBody::Binary => opts.push(format!("body: File.read!({})", ex(BODY_FILE))),
        NBody::Multipart(parts) => {
            let items: Vec<String> = parts
                .iter()
                .map(|p| {
                    let value = match &p.kind {
                        PartKind::Text(v) => ex(v),
                        PartKind::File(path) => {
                            let kind = p
                                .content_type
                                .as_deref()
                                .map(|c| format!(", content_type: {}", ex(c)))
                                .unwrap_or_default();
                            format!("{{File.read!({0}), filename: {0}{kind}}}", ex(path))
                        }
                    };
                    format!("{i2}{{{}, {value}}}", ex(&p.key))
                })
                .collect();
            opts.push(format!("form_multipart: [\n{}\n{i1}]", items.join(",\n")));
        }
    }
    if !o.follow_redirects {
        opts.push("redirect: false".into());
    }
    if let Some(ms) = o.timeout_ms {
        opts.push(format!("receive_timeout: {ms}"));
    }
    // One attempt, and the body as received so that it can be printed.
    opts.push("retry: false".into());
    opts.push("decode_body: false".into());
    let lines: Vec<String> = opts.iter().map(|l| format!("{i1}{l}")).collect();
    out.push_str(&format!(
        "response = Req.request!(\n{}\n)\n\nIO.puts(response.body)\n",
        lines.join(",\n")
    ));
    out
}

/// Ruby `Net::HTTP`.
pub(crate) fn ruby(n: &Norm, o: &CodegenOptions) -> String {
    let (scheme, ..) = split_url(&n.url);
    let mut out = String::from("require 'uri'\nrequire 'net/http'\n\n");
    out.push_str(&format!("url = URI({})\n", sq(&n.url)));
    out.push_str("http = Net::HTTP.new(url.host, url.port)\n");
    if scheme == "https" {
        out.push_str("http.use_ssl = true\n");
    }
    if let Some(ms) = o.timeout_ms {
        out.push_str(&format!(
            "http.open_timeout = {0}\nhttp.read_timeout = {0}\n",
            secs(ms)
        ));
    }
    if o.follow_redirects {
        out.push_str(
            "# Net::HTTP does not follow redirects by itself; check response['location'].\n",
        );
    }
    out.push('\n');
    let has_body = !matches!(n.body, NBody::None);
    match n.method.as_str() {
        m @ ("GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS") => {
            let mut c = m.to_lowercase();
            c[..1].make_ascii_uppercase();
            out.push_str(&format!("request = Net::HTTP::{c}.new(url)\n"));
        }
        m => out.push_str(&format!(
            "request = Net::HTTPGenericRequest.new({}, {has_body}, true, url)\n",
            sq(m)
        )),
    }
    for (k, v) in &n.headers {
        out.push_str(&format!("request[{}] = {}\n", sq(k), sq(v)));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => out.push_str(&format!("request.body = {}\n", sq(t))),
        NBody::Binary => out.push_str(&format!("request.body = File.binread({})\n", sq(BODY_FILE))),
        NBody::Multipart(parts) => {
            out.push_str("form_data = [\n");
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        out.push_str(&format!("{}[{}, {}],\n", o.ind(1), sq(&p.key), sq(v)))
                    }
                    PartKind::File(path) => out.push_str(&format!(
                        "{}[{}, File.open({}), {{ filename: {} }}],\n",
                        o.ind(1),
                        sq(&p.key),
                        sq(path),
                        sq(path)
                    )),
                }
            }
            out.push_str("]\nrequest.set_form(form_data, 'multipart/form-data')\n");
        }
    }
    out.push_str("\nresponse = http.request(request)\nputs response.read_body\n");
    out
}

/// Swift `URLSession`.
pub(crate) fn swift(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let s = |v: &str| dq(v, Ctl::UBrace, false);
    let mut out = String::from(
        "import Foundation\n#if canImport(FoundationNetworking)\nimport FoundationNetworking\n#endif\n\n",
    );
    if !o.follow_redirects {
        out.push_str(&format!(
            "final class NoRedirect: NSObject, URLSessionTaskDelegate {{\n{i1}func urlSession(_ session: URLSession, task: URLSessionTask, willPerformHTTPRedirection response: HTTPURLResponse, newRequest request: URLRequest, completionHandler: @escaping (URLRequest?) -> Void) {{\n{i1}{i1}completionHandler(nil)\n{i1}}}\n}}\n\n"
        ));
    }
    let timeout = o
        .timeout_ms
        .map(|ms| format!(", timeoutInterval: {}", secs(ms)))
        .unwrap_or_default();
    out.push_str(&format!(
        "var request = URLRequest(url: URL(string: {})!{timeout})\nrequest.httpMethod = {}\n",
        s(&n.url),
        s(&n.method)
    ));
    for (k, v) in &n.headers {
        out.push_str(&format!(
            "request.addValue({}, forHTTPHeaderField: {})\n",
            s(v),
            s(k)
        ));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => out.push_str(&format!("request.httpBody = Data({}.utf8)\n", s(t))),
        NBody::Binary => out.push_str(&format!(
            "request.httpBody = try? Data(contentsOf: URL(fileURLWithPath: {}))\n",
            s(BODY_FILE)
        )),
        NBody::Multipart(parts) => {
            out.push_str(
                "let boundary = \"----RigelFormBoundary7MA4YWxkTrZu0gW\"\nvar body = Data()\n",
            );
            for p in parts {
                let name = disp(&p.key);
                match &p.kind {
                    PartKind::Text(v) => out.push_str(&format!(
                        "body.append(Data((\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"\\r\\n\\r\\n\" + {} + \"\\r\\n\").utf8))\n",
                        s(&name),
                        s(v)
                    )),
                    PartKind::File(path) => out.push_str(&format!(
                        "body.append(Data((\"--\" + boundary + \"\\r\\nContent-Disposition: form-data; name=\\\"\" + {} + \"\\\"; filename=\\\"\" + {} + \"\\\"\\r\\nContent-Type: application/octet-stream\\r\\n\\r\\n\").utf8))\nbody.append((try? Data(contentsOf: URL(fileURLWithPath: {}))) ?? Data())\nbody.append(Data(\"\\r\\n\".utf8))\n",
                        s(&name),
                        s(&disp(path)),
                        s(path)
                    )),
                }
            }
            out.push_str("body.append(Data((\"--\" + boundary + \"--\\r\\n\").utf8))\nrequest.addValue(\"multipart/form-data; boundary=\" + boundary, forHTTPHeaderField: \"Content-Type\")\nrequest.httpBody = body\n");
        }
    }
    let session = if o.follow_redirects {
        "URLSession.shared".to_string()
    } else {
        "URLSession(configuration: .default, delegate: NoRedirect(), delegateQueue: nil)"
            .to_string()
    };
    out.push_str(&format!(
        "\nlet semaphore = DispatchSemaphore(value: 0)\nlet task = {session}.dataTask(with: request) {{ data, response, error in\n{i1}if let data = data {{\n{i1}{i1}print(String(decoding: data, as: UTF8.self))\n{i1}}} else {{\n{i1}{i1}print(String(describing: error))\n{i1}}}\n{i1}semaphore.signal()\n}}\ntask.resume()\nsemaphore.wait()\n"
    ));
    out
}

/// Dart `package:http`.
pub(crate) fn dart(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let s = |v: &str| dq(v, Ctl::UBrace, true);
    let mut out = String::new();
    if matches!(n.body, NBody::Binary) {
        out.push_str("import 'dart:io';\n");
    }
    out.push_str("import 'package:http/http.dart' as http;\n\nFuture<void> main() async {\n");
    let multipart = n.is_multipart();
    let class = if multipart {
        "MultipartRequest"
    } else {
        "Request"
    };
    out.push_str(&format!(
        "{i1}var request = http.{class}({}, Uri.parse({}));\n",
        s(&n.method),
        s(&n.url)
    ));
    for (k, v) in &n.headers {
        out.push_str(&format!("{i1}request.headers[{}] = {};\n", s(k), s(v)));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => out.push_str(&format!("{i1}request.body = {};\n", s(t))),
        NBody::Binary => out.push_str(&format!(
            "{i1}request.bodyBytes = File({}).readAsBytesSync();\n",
            s(BODY_FILE)
        )),
        NBody::Multipart(parts) => {
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => {
                        out.push_str(&format!("{i1}request.fields[{}] = {};\n", s(&p.key), s(v)))
                    }
                    PartKind::File(path) => out.push_str(&format!(
                        "{i1}request.files.add(await http.MultipartFile.fromPath({}, {}));\n",
                        s(&p.key),
                        s(path)
                    )),
                }
            }
        }
    }
    if !o.follow_redirects {
        out.push_str(&format!("{i1}request.followRedirects = false;\n"));
    }
    let timeout = o
        .timeout_ms
        .map(|ms| format!(".timeout(const Duration(milliseconds: {ms}))"))
        .unwrap_or_default();
    out.push_str(&format!(
        "\n{i1}http.StreamedResponse response = await request.send(){timeout};\n{i1}print(await response.stream.bytesToString());\n}}\n"
    ));
    out
}

/// PowerShell `Invoke-RestMethod`.
pub(crate) fn powershell(n: &Norm, o: &CodegenOptions) -> String {
    let i1 = o.ind(1);
    let mut out = String::new();
    let mut content_type = None;
    let mut hdrs = Vec::new();
    for (k, v) in &n.headers {
        if k.eq_ignore_ascii_case("content-type") && n.has_body() && !n.is_multipart() {
            content_type = Some(v.clone());
        } else {
            hdrs.push(format!("{i1}{} = {}", ps(k), ps(v)));
        }
    }
    if !hdrs.is_empty() {
        out.push_str(&format!("$headers = @{{\n{}\n}}\n\n", hdrs.join("\n")));
    }
    let mut args = vec![format!("-Uri {}", ps(&n.url))];
    match n.method.as_str() {
        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" | "TRACE" => {
            let mut c = n.method.to_lowercase();
            c[..1].make_ascii_uppercase();
            args.push(format!("-Method {c}"));
        }
        m => args.push(format!("-CustomMethod {}", ps(m))),
    }
    if !hdrs.is_empty() {
        args.push("-Headers $headers".into());
    }
    if let Some(ct) = content_type {
        args.push(format!("-ContentType {}", ps(&ct)));
    }
    match &n.body {
        NBody::None => {}
        NBody::Text(t) => {
            out.push_str(&format!("$body = {}\n\n", ps(t)));
            args.push("-Body $body".into());
        }
        NBody::Binary => args.push(format!("-InFile {}", ps(BODY_FILE))),
        NBody::Multipart(parts) => {
            out.push_str("$form = [ordered]@{\n");
            for p in parts {
                match &p.kind {
                    PartKind::Text(v) => out.push_str(&format!("{i1}{} = {}\n", ps(&p.key), ps(v))),
                    PartKind::File(path) => out.push_str(&format!(
                        "{i1}{} = Get-Item -LiteralPath {}\n",
                        ps(&p.key),
                        ps(path)
                    )),
                }
            }
            out.push_str("}\n\n");
            args.push("-Form $form".into());
        }
    }
    if !o.follow_redirects {
        args.push("-MaximumRedirection 0".into());
    }
    if let Some(ms) = o.timeout_ms {
        args.push(format!("-TimeoutSec {}", ms.div_ceil(1000)));
    }
    out.push_str(&format!(
        "$response = Invoke-RestMethod {}\n$response | ConvertTo-Json\n",
        args.join(" ")
    ));
    out
}
