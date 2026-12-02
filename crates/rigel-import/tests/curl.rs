use rigel_import::curl::CurlImporter;
use rigel_import::{ImportError, Importer};
use rigel_model::{Auth, Body, Item, Request};

fn reqs(input: &str) -> (Vec<Request>, Vec<String>) {
    let imp = CurlImporter.import(input).unwrap();
    let r = imp
        .collection
        .root
        .items
        .iter()
        .map(|i| match i {
            Item::Request(r) => r.request.clone(),
            Item::Folder(_) => panic!("unexpected folder"),
        })
        .collect();
    (r, imp.warnings)
}

fn one(input: &str) -> Request {
    let (mut r, _) = reqs(input);
    assert_eq!(r.len(), 1);
    r.remove(0)
}

fn header<'a>(r: &'a Request, k: &str) -> Option<&'a str> {
    r.headers
        .iter()
        .find(|h| h.key.eq_ignore_ascii_case(k))
        .map(|h| h.value.as_str())
}

#[test]
fn chrome_bash() {
    let input = "curl 'https://api.example.com/v1/users?x=1' \\\n  -H 'accept: application/json' \\\n  -H 'content-type: application/json' \\\n  -b 'a=b; c=d' \\\n  --data-raw $'{\"name\":\"O\\'Neil\",\"bio\":\"line1\\nline2 \\u00e9 \\x41\"}' \\\n  --compressed";
    let r = one(input);
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "https://api.example.com/v1/users");
    assert_eq!(r.name, "POST /v1/users");
    assert_eq!(r.params[0].key, "x");
    assert_eq!(header(&r, "cookie"), Some("a=b; c=d"));
    match r.body {
        Body::Json { text } => {
            assert!(text.contains("O'Neil"));
            assert!(text.contains("line1\nline2 \u{e9} A"));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn cmd_style_carets() {
    let input = "curl \"https://example.com/api\" ^\r\n  -H \"Content-Type: application/json\" ^\r\n  --data-raw ^\"{^\\^\"a^\\^\":1}^\"";
    let r = one(input);
    assert_eq!(r.method, "POST");
    assert_eq!(r.url, "https://example.com/api");
    assert_eq!(
        r.body,
        Body::Json {
            text: "{\"a\":1}".into()
        }
    );
}

#[test]
fn powershell_backtick() {
    let r = one("curl -X PUT `\n  https://e.com/a `\n  -H 'X: y'");
    assert_eq!(r.method, "PUT");
    assert_eq!(header(&r, "x"), Some("y"));
}

#[test]
fn flag_table() {
    let r = one(
        "curl -XPATCH -HAccept:x -sSLk -m 1.5 -u bob https://h.io/p -A ua -e http://ref -H 'Empty;' -o out.txt --compressed",
    );
    assert_eq!(r.method, "PATCH");
    assert_eq!(header(&r, "accept"), Some("x"));
    assert_eq!(header(&r, "empty"), Some(""));
    assert_eq!(header(&r, "user-agent"), Some("ua"));
    assert_eq!(header(&r, "referer"), Some("http://ref"));
    assert!(!r.settings.verify_tls);
    assert_eq!(r.settings.timeout_ms, Some(1500));
    assert_eq!(
        r.auth,
        Auth::Basic {
            username: "bob".into(),
            password: "".into()
        }
    );
    let r = one("curl --user a:b:c --url https://h.io --request delete --insecure");
    assert_eq!(r.method, "DELETE");
    assert_eq!(
        r.auth,
        Auth::Basic {
            username: "a".into(),
            password: "b:c".into()
        }
    );
    assert_eq!(one("curl -I https://h.io").method, "HEAD");
    assert_eq!(one("curl --head https://h.io").name, "HEAD /");
}

#[test]
fn body_selection() {
    let r = one("curl -d 'a=1&b=%20x' https://h.io");
    assert_eq!(r.method, "POST");
    match r.body {
        Body::FormUrlencoded { fields } => {
            assert_eq!(fields.len(), 2);
            assert_eq!(fields[1].value, " x");
        }
        o => panic!("{o:?}"),
    }
    assert!(matches!(
        one("curl -d '[1,2]' https://h.io").body,
        Body::Json { .. }
    ));
    assert!(matches!(
        one("curl -d 'plain text' https://h.io").body,
        Body::Raw { .. }
    ));
    assert!(matches!(
        one("curl -H 'Content-Type: application/vnd.api+json' -d 'x' https://h.io").body,
        Body::Json { .. }
    ));
    // repeated -d joined with &
    match one("curl -d a=1 --data b=2 https://h.io").body {
        Body::FormUrlencoded { fields } => assert_eq!(fields.len(), 2),
        o => panic!("{o:?}"),
    }
    assert_eq!(
        one("curl -X PUT --data-binary @f.bin https://h.io").body,
        Body::Binary {
            path: "f.bin".into(),
            content_type: None,
        }
    );
    let (r, w) = reqs("curl -d @data.txt https://h.io");
    assert_eq!(r[0].body, Body::None);
    assert!(!w.is_empty());
}

#[test]
fn json_flag() {
    let r = one("curl --json '{\"a\":1}' https://h.io");
    assert_eq!(r.method, "POST");
    assert_eq!(header(&r, "content-type"), Some("application/json"));
    assert_eq!(header(&r, "accept"), Some("application/json"));
    let r = one("curl -H 'Accept: text/plain' --json '{}' https://h.io");
    assert_eq!(header(&r, "accept"), Some("text/plain"));
}

#[test]
fn multipart() {
    let (r, w) = reqs("curl -F a=b -F 'f=@/tmp/x.png;type=image/png' -F 'g=<in.txt' https://h.io");
    match &r[0].body {
        Body::Multipart { parts } => {
            assert_eq!(parts.len(), 3);
            assert_eq!(parts[0].value, "b");
            assert_eq!(parts[1].file.as_deref(), Some("/tmp/x.png"));
            assert_eq!(parts[1].content_type.as_deref(), Some("image/png"));
            assert_eq!(parts[2].file.as_deref(), Some("in.txt"));
        }
        o => panic!("{o:?}"),
    }
    assert_eq!(r[0].method, "POST");
    assert!(w.is_empty());
}

#[test]
fn multipart_options_and_many_files() {
    let r = one(
        "curl -F 'f=@a.png;type=image/png;filename=x.png' -F 'm=@1.txt,2.txt' \
         -F 'j={\"a\":1};type=application/json' https://h.io",
    );
    let Body::Multipart { parts } = r.body else {
        panic!()
    };
    assert_eq!(parts[0].file.as_deref(), Some("a.png"));
    assert_eq!(parts[0].file_name.as_deref(), Some("x.png"));
    assert_eq!(parts[0].content_type.as_deref(), Some("image/png"));
    assert_eq!(parts[1].more_files, ["2.txt"]);
    assert_eq!(parts[2].value, "{\"a\":1}");
    assert_eq!(parts[2].content_type.as_deref(), Some("application/json"));
}

#[test]
fn get_with_data_and_urlencode() {
    let r = one("curl -G -d 'a=1&b=%2F' https://h.io/s?q=%7B%7Bv%7D%7D");
    assert_eq!(r.method, "GET");
    assert_eq!(r.body, Body::None);
    let kv: Vec<_> = r
        .params
        .iter()
        .map(|p| (p.key.as_str(), p.value.as_str()))
        .collect();
    assert_eq!(kv, [("q", "%7B%7Bv%7D%7D"), ("a", "1"), ("b", "%2F")]);

    let r = one(
        "curl --data-urlencode 'n=a b' --data-urlencode '=lone' --data-urlencode raw https://h.io",
    );
    assert_eq!(r.method, "POST");
    match r.body {
        Body::FormUrlencoded { fields } => {
            assert_eq!(fields[0].key, "n");
            assert_eq!(fields[0].value, "a b");
            assert_eq!(fields[1].key, "");
            assert_eq!(fields[2].value, "raw");
        }
        o => panic!("{o:?}"),
    }
    let r = one("curl -G --data-urlencode 'q=a b' https://h.io");
    assert_eq!(r.params[0].value, "a%20b");
}

#[test]
fn multiple_commands_in_order() {
    let (r, _) = reqs("$ curl https://a.io/one\n\n# comment\ncurl -X POST \\\n https://b.io/two\n");
    assert_eq!(r.len(), 2);
    assert_eq!(r[0].name, "GET /one");
    assert_eq!(r[1].name, "POST /two");
    assert_eq!((r[0].seq, r[1].seq), (0, 1));
}

#[test]
fn unknown_flag_warns() {
    let (r, w) = reqs("curl --foo https://h.io");
    assert_eq!(r.len(), 1);
    assert_eq!(w, ["ignored option --foo"]);
}

#[test]
fn garbage_is_invalid() {
    for s in ["", "hello world", "wget http://x"] {
        assert!(matches!(
            CurlImporter.import(s),
            Err(ImportError::Invalid { format: "curl", .. })
        ));
    }
}

#[test]
fn auto_detect() {
    let imp = rigel_import::import("curl https://h.io/x", None).unwrap();
    assert_eq!(imp.collection.root.items.len(), 1);
    assert!(CurlImporter.detect("$ curl https://h.io"));
}

#[test]
fn query_params_stay_wire_form() {
    let r = one("curl 'https://x/cb?redirect=https%3A%2F%2Fa%2F%3Fx%3D1%26y%3D2'");
    assert_eq!(r.params[0].value, "https%3A%2F%2Fa%2F%3Fx%3D1%26y%3D2");
    let r = one("curl -G --data-urlencode 'q=a&b' https://x/s");
    assert_eq!(r.params[0].value, "a%26b");
}

#[test]
fn form_body_plus_is_space() {
    match one("curl -d 'q=hello+world&r=a%2Bb' https://h.io").body {
        Body::FormUrlencoded { fields } => {
            assert_eq!(fields[0].value, "hello world");
            assert_eq!(fields[1].value, "a+b");
        }
        o => panic!("{o:?}"),
    }
}

#[test]
fn unknown_value_options_do_not_swallow_url() {
    let r = one("curl --max-redirs 3 --retry-delay 2 -x http://p:8 https://api/x");
    assert_eq!(r.url, "https://api/x");
    let r = one("curl --weird 3 https://api/x");
    assert_eq!(r.url, "https://api/x");
}
