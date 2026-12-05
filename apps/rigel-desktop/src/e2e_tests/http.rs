//! HTTP requests in the app window: send, response, tests tab, auth, bodies,
//! environments, settings. Pairs of `_passes` / `_fails_correctly`.

use gpui::TestAppContext;
use rigel_script::TestStatus;
use rigel_testkit::fixture::{Fixture, multipart};

use super::{Collection, Shown, open_app, send, test_counts};

const STATUS_200: &str = "pm.test('check', () => pm.response.to.have.status(200));";

fn run_one(
    cx: &mut TestAppContext,
    app: &Fixture,
    mk: impl FnOnce(&mut Collection) -> String,
) -> Shown {
    let mut c = Collection::new();
    c.env("dev", &[("base", &app.url())]);
    let path = mk(&mut c);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    send(&view, vcx, &path)
}

/// The response is green: one passed test, none failed.
fn assert_green(s: &Shown) {
    let r = s.response();
    assert_eq!(test_counts(r), (1, 0), "tests: {:?}", r.tests);
}

/// The window shows a red test with `msg` in its failure text.
fn assert_red(s: &Shown, msg: &str) {
    let r = s.response();
    assert_eq!(test_counts(r), (0, 1), "tests: {:?}", r.tests);
    let t = &r.tests[0];
    assert_eq!(t.status, TestStatus::Failed);
    assert!(
        t.error.as_deref().unwrap_or("").contains(msg),
        "failure text {:?} lacks {msg:?}",
        t.error
    );
}

#[gpui::test]
async fn http_status_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request("status", "GET", "/status/200", "", STATUS_200)
    });
    assert_green(&s);
    let r = s.response();
    assert_eq!(r.status, 200);
    assert_eq!(app.requests().len(), 1);
}

#[gpui::test]
async fn http_status_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request("status", "GET", "/status/500", "", STATUS_200)
    });
    assert_eq!(s.response().status, 500);
    assert_red(&s, "but got 500");
}

#[gpui::test]
async fn http_json_body_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "json",
            "POST",
            "/echo",
            "[body]\ntype = \"json\"\ntext = '{\"a\": [1, 2]}'\n",
            "pm.test('check', () => pm.expect(pm.response.json().json.a).to.eql([1, 2]));",
        )
    });
    assert_green(&s);
    assert_eq!(app.last().text(), "{\"a\": [1, 2]}");
    assert!(
        s.response().doc.text.contains("\"method\""),
        "the viewer has the pretty body"
    );
}

#[gpui::test]
async fn http_json_body_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "json",
            "POST",
            "/echo",
            "[body]\ntype = \"json\"\ntext = '{\"a\": [1, 3]}'\n",
            "pm.test('check', () => pm.expect(pm.response.json().json.a).to.eql([1, 2]));",
        )
    });
    assert_red(&s, "expected");
}

#[gpui::test]
async fn http_multipart_files_pass(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let bytes: Vec<u8> = (0..=255u8).collect();
    let b2 = bytes.clone();
    let s = run_one(cx, &app, move |c| {
        c.file("up/a.txt", "first file\n");
        c.file("up/b.bin", &b2);
        c.request("multipart", "POST", "/echo",
            "[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"title\"\nvalue = \"report\"\n[[body.parts]]\nkey = \"meta\"\nvalue = '{\"k\": 1}'\n[[body.parts]]\nkey = \"a\"\nfile = \"up/a.txt\"\n[[body.parts]]\nkey = \"b\"\nfile = \"up/b.bin\"\n",
            "pm.test('check', () => { const p = pm.response.json().parts; pm.expect(p.length).to.equal(4); pm.expect(p[3].size).to.equal(256); });")
    });
    assert_green(&s);
    let req = app.last();
    let boundary = req
        .header("content-type")
        .unwrap()
        .split("boundary=")
        .nth(1)
        .unwrap()
        .to_owned();
    let parts = multipart(&req.body, &boundary);
    let b = parts.iter().find(|p| p["name"] == "b").unwrap();
    assert_eq!(b["size"], 256);
    assert_eq!(
        parts.iter().find(|p| p["name"] == "a").unwrap()["text"],
        "first file\n"
    );
}

#[gpui::test]
async fn http_multipart_files_fail_correctly(cx: &mut TestAppContext) {
    // A missing file part: the send fails and the window shows the reason.
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request("multipart", "POST", "/echo",
            "[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"a\"\nfile = \"up/missing.txt\"\n", STATUS_200)
    });
    let e = s.error().to_lowercase();
    assert!(
        e.contains("missing.txt") || e.contains("no such file") || e.contains("read"),
        "{e}"
    );
    assert!(
        app.requests().is_empty(),
        "nothing is sent when a file cannot be read"
    );
}

#[gpui::test]
async fn http_urlencoded_and_binary_bodies_pass(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request("form", "POST", "/echo",
            "[body]\ntype = \"form_urlencoded\"\n[[body.fields]]\nkey = \"q\"\nvalue = \"a b&c=d\"\n",
            "pm.test('check', () => pm.expect(pm.response.json().form.q).to.eql(['a b&c=d']));")
    });
    assert_green(&s);
    let s = run_one(cx, &app, |c| {
        c.file("blob.bin", [0u8, 255, 1, 254, 2]);
        c.request(
            "binary",
            "POST",
            "/echo",
            "[body]\ntype = \"binary\"\npath = \"blob.bin\"\n",
            "pm.test('check', () => pm.expect(pm.response.json().body_len).to.equal(5));",
        )
    });
    assert_green(&s);
    assert_eq!(app.last().body, [0u8, 255, 1, 254, 2]);
}

#[gpui::test]
async fn http_urlencoded_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s =
        run_one(cx, &app, |c| {
            c.request("form", "POST", "/echo",
            "[body]\ntype = \"form_urlencoded\"\n[[body.fields]]\nkey = \"q\"\nvalue = \"sent\"\n",
            "pm.test('check', () => pm.expect(pm.response.json().form.q).to.eql(['expected']));")
        });
    assert_red(&s, "expected");
}

#[gpui::test]
async fn http_graphql_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "gql",
            "POST",
            "/graphql",
            "[body]\ntype = \"graphql\"\nquery = '{ me }'\nvariables = '{\"id\": 7}'\n",
            "pm.test('check', () => pm.expect(pm.response.json().data.variables.id).to.equal(7));",
        )
    });
    assert_green(&s);
}

#[gpui::test]
async fn http_graphql_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "gql",
            "POST",
            "/graphql",
            "[body]\ntype = \"graphql\"\nquery = '{ me }'\nvariables = '{\"id\": 8}'\n",
            "pm.test('check', () => pm.expect(pm.response.json().data.variables.id).to.equal(7));",
        )
    });
    assert_red(&s, "expected");
}

macro_rules! auth_pair {
    ($pass:ident, $fail:ident, $path:expr, $ok:expr, $bad:expr, $bad_status:expr) => {
        #[gpui::test]
        async fn $pass(cx: &mut TestAppContext) {
            let app = Fixture::start();
            let s = run_one(cx, &app, |c| {
                c.request("auth", "GET", $path, $ok, STATUS_200)
            });
            assert_green(&s);
        }
        #[gpui::test]
        async fn $fail(cx: &mut TestAppContext) {
            let app = Fixture::start();
            let s = run_one(cx, &app, |c| {
                c.request("auth", "GET", $path, $bad, STATUS_200)
            });
            assert_red(&s, $bad_status);
        }
    };
}

auth_pair!(
    http_auth_basic_passes,
    http_auth_basic_fails_correctly,
    "/auth/basic",
    "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"s3cret\"\n",
    "[auth]\ntype = \"basic\"\nusername = \"admin\"\npassword = \"bad\"\n",
    "but got 401"
);
auth_pair!(
    http_auth_bearer_passes,
    http_auth_bearer_fails_correctly,
    "/auth/bearer",
    "[auth]\ntype = \"bearer\"\ntoken = \"tkn-123\"\n",
    "[auth]\ntype = \"bearer\"\ntoken = \"x\"\n",
    "but got 401"
);
auth_pair!(
    http_auth_api_key_passes,
    http_auth_api_key_fails_correctly,
    "/auth/apikey",
    "[auth]\ntype = \"api_key\"\nkey = \"X-API-Key\"\nvalue = \"k-123\"\n",
    "[auth]\ntype = \"api_key\"\nkey = \"X-API-Key\"\nvalue = \"no\"\n",
    "but got 401"
);
auth_pair!(
    http_auth_digest_passes,
    http_auth_digest_fails_correctly,
    "/auth/digest",
    "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"digest-pass\"\n",
    "[auth]\ntype = \"digest\"\nusername = \"digest-user\"\npassword = \"wrong\"\n",
    "but got 401"
);
auth_pair!(
    http_auth_jwt_passes,
    http_auth_jwt_fails_correctly,
    "/auth/jwt",
    "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"jwt-secret\"\npayload = '{}'\n",
    "[auth]\ntype = \"jwt\"\nalgorithm = \"HS256\"\nsecret = \"nope\"\npayload = '{}'\n",
    "but got 401"
);
auth_pair!(
    http_auth_sigv4_passes,
    http_auth_sigv4_fails_correctly,
    "/auth/sigv4",
    "[auth]\ntype = \"aws_sigv4\"\naccess_key = \"AKIDEXAMPLE\"\nsecret_key = \"wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY\"\nregion = \"us-east-1\"\nservice = \"s3\"\n",
    "[auth]\ntype = \"aws_sigv4\"\naccess_key = \"AKIDEXAMPLE\"\nsecret_key = \"bad\"\nregion = \"us-east-1\"\nservice = \"s3\"\n",
    "but got 403"
);

#[gpui::test]
async fn http_oauth2_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let url = app.url();
    let s = run_one(cx, &app, |c| {
        c.request("oauth", "GET", "/auth/oauth2",
            &format!("[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{url}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"csecret\"\n"), STATUS_200)
    });
    assert_green(&s);
    assert_eq!(app.requests_to("/oauth/token").len(), 1);
}

#[gpui::test]
async fn http_oauth2_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let url = app.url();
    let s = run_one(cx, &app, |c| {
        c.request("oauth", "GET", "/auth/oauth2",
            &format!("[auth]\ntype = \"oauth2\"\ngrant = \"client_credentials\"\ntoken_url = \"{url}/oauth/token\"\nclient_id = \"cid\"\nclient_secret = \"WRONG\"\n"), STATUS_200)
    });
    // The token fetch is refused: the window shows an error, not a green response.
    match &s {
        Shown::Error(e) => assert!(!e.is_empty()),
        Shown::Response(r) => assert_eq!(
            test_counts(r).1,
            1,
            "a response must at least be red: {:?}",
            r.tests
        ),
    }
    assert!(app.requests_to("/auth/oauth2").iter().all(|r| {
        !r.header("authorization")
            .unwrap_or("")
            .starts_with("Bearer at-")
    }));
}

#[gpui::test]
async fn http_environment_switch_passes(cx: &mut TestAppContext) {
    let (a, b) = (Fixture::start(), Fixture::start());
    let mut c = Collection::new();
    c.env("a", &[("base", &a.url())]);
    c.env("b", &[("base", &b.url())]);
    let p = c.request("env", "GET", "/echo?who=me", "", STATUS_200);
    let (view, vcx) = open_app(cx, &c.dir);
    let ix = |v: &crate::app::AppView, n: &str| {
        v.ws.as_ref()
            .unwrap()
            .envs
            .iter()
            .position(|e| e.name == n)
            .unwrap()
    };
    let (ia, ib) = view.read_with(vcx, |v, _| (ix(v, "a"), ix(v, "b")));
    view.update(vcx, |v, cx| v.set_env(Some(ia), cx));
    assert_green(&send(&view, vcx, &p));
    assert_eq!((a.requests().len(), b.requests().len()), (1, 0));
    view.update(vcx, |v, cx| v.set_env(Some(ib), cx));
    assert_green(&send(&view, vcx, &p));
    assert_eq!(
        (a.requests().len(), b.requests().len()),
        (1, 1),
        "switching the environment retargets the request"
    );
}

/// A value a script sets with `pm.environment.set` is there for the next request, as a
/// login saving its token needs (QA C1.12 / D3.8: the second request said
/// "Variables item_id are not set").
#[gpui::test]
async fn http_script_variables_carry_to_the_next_request_passes(cx: &mut TestAppContext) {
    let a = Fixture::start();
    let mut c = Collection::new();
    c.env("local", &[("base", &a.url())]);
    let create = c.request(
        "create",
        "GET",
        "/echo?step=create",
        "",
        "pm.environment.set('item_id', '42');",
    );
    let read = c.request("read", "GET", "/echo?id={{item_id}}", "", STATUS_200);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let _ = send(&view, vcx, &create);
    assert_green(&send(&view, vcx, &read));
    let last = a
        .requests()
        .last()
        .map(|r| r.query_pairs())
        .unwrap_or_default();
    assert!(
        last.contains(&("id".to_owned(), "42".to_owned())),
        "{last:?}"
    );
}

/// Every file under `dir` with its bytes.
fn snapshot(dir: &std::path::Path) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
    let mut out = std::collections::BTreeMap::new();
    let mut stack = vec![dir.to_owned()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap().filter_map(Result::ok) {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.insert(p.clone(), std::fs::read(&p).unwrap());
            }
        }
    }
    out
}

/// A script's `pm.environment.set` / `pm.collectionVariables.set` / `pm.globals.set` stay
/// in memory: the environment holds the value, and no file of the collection changes
/// (the Scripts tab says so). QA decision 7.
#[gpui::test]
async fn http_script_variables_are_never_written_to_files(cx: &mut TestAppContext) {
    let a = Fixture::start();
    let mut c = Collection::new();
    c.env("local", &[("base", &a.url())]);
    let set = c.request(
        "set",
        "GET",
        "/echo?step=set",
        "",
        "pm.environment.set('token', 'from-script'); \
         pm.collectionVariables.set('cv', '1'); \
         pm.globals.set('g', '2');",
    );
    let before = snapshot(&c.dir);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let _ = send(&view, vcx, &set);
    let token = view.read_with(vcx, |v, _| {
        v.ws.as_ref()
            .and_then(|w| w.envs.first())
            .and_then(|e| e.variables.iter().find(|x| x.key == "token"))
            .map(|x| x.value.clone())
    });
    assert_eq!(token.as_deref(), Some("from-script"), "held in memory");
    let after = snapshot(&c.dir);
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        after.keys().collect::<Vec<_>>(),
        "no file was added or removed"
    );
    for (p, bytes) in &before {
        assert!(after[p] == *bytes, "{} changed", p.display());
    }
    assert!(crate::panels::request::scripts::SCRIPT_VARS_NOTE.contains("never saved"));
}

#[gpui::test]
async fn http_environment_unreachable_fails_correctly(cx: &mut TestAppContext) {
    let mut c = Collection::new();
    c.env("down", &[("base", "http://127.0.0.1:1")]);
    let p = c.request("env", "GET", "/echo", "", STATUS_200);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let s = send(&view, vcx, &p);
    assert!(
        s.error().to_lowercase().contains("connect"),
        "{}",
        s.error()
    );
}

#[gpui::test]
async fn http_timeout_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "slow",
            "GET",
            "/delay/50",
            "[settings]\ntimeout_ms = 5000\n",
            STATUS_200,
        )
    });
    assert_green(&s);
}

#[gpui::test]
async fn http_timeout_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "slow",
            "GET",
            "/delay/3000",
            "[settings]\ntimeout_ms = 300\n",
            STATUS_200,
        )
    });
    assert!(s.error().to_lowercase().contains("time"), "{}", s.error());
}

#[gpui::test]
async fn http_redirect_setting_passes(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request("r", "GET", "/redirect/2", "", STATUS_200)
    });
    assert_green(&s);
}

#[gpui::test]
async fn http_redirect_setting_fails_correctly(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let s = run_one(cx, &app, |c| {
        c.request(
            "r",
            "GET",
            "/redirect/2",
            "[settings]\nfollow_redirects = false\n",
            STATUS_200,
        )
    });
    assert_eq!(s.response().status, 302);
    assert_red(&s, "but got 302");
}

#[gpui::test]
async fn http_tls_verification_passes_and_fails_correctly(cx: &mut TestAppContext) {
    let pki = rigel_testkit::tls::Pki::new();
    let app = Fixture::start_tls(pki.acceptor_self_signed());
    // Verification on: the self-signed certificate is refused and the window says so.
    let s = run_one(cx, &app, |c| {
        c.request("tls", "GET", "/tls-info", "", STATUS_200)
    });
    assert!(!s.error().is_empty());
    assert!(app.requests().is_empty());
    // Verification off: green.
    let s = run_one(cx, &app, |c| {
        c.request(
            "tls",
            "GET",
            "/tls-info",
            "[settings]\nverify_tls = false\n",
            STATUS_200,
        )
    });
    assert_green(&s);
}

#[gpui::test]
async fn http_every_request_panel_renders_a_fully_populated_request(cx: &mut TestAppContext) {
    let app = Fixture::start();
    let mut c = Collection::new();
    c.env("dev", &[("base", &app.url())]);
    c.file("up/f.txt", "x");
    let p = c.request("everything", "POST", "/echo/:id",
        "[[params]]\nkey = \"q\"\nvalue = \"1\"\n[[path_vars]]\nkey = \"id\"\nvalue = \"7\"\n[[headers]]\nkey = \"X-A\"\nvalue = \"1\"\n[auth]\ntype = \"bearer\"\ntoken = \"t\"\n[body]\ntype = \"multipart\"\n[[body.parts]]\nkey = \"f\"\nfile = \"up/f.txt\"\n[[body.parts]]\nkey = \"t\"\nvalue = \"v\"\n[scripts.pre_request]\ncode = \"pm.variables.set('a','1')\"\n[settings]\ntimeout_ms = 3000\n",
        STATUS_200);
    let (view, vcx) = open_app(cx, &c.dir);
    view.update(vcx, |v, cx| v.set_env(Some(0), cx));
    let pp = p.clone();
    vcx.update(|w, app| view.update(app, |v, cx| v.open_request(&pp, w, cx)));
    for ix in 0..crate::panels::request::PANELS.len() {
        vcx.update(|w, app| view.update(app, |v, cx| v.set_panel(ix, w, cx)));
        vcx.run_until_parked();
        vcx.update(|w, _| w.refresh());
        vcx.run_until_parked();
        assert_eq!(
            view.read_with(vcx, |v, _| v.active_live().unwrap().panel_ix),
            ix
        );
    }
    assert_green(&send(&view, vcx, &p));
    assert_eq!(app.last().path, "/echo/7");
    assert_eq!(app.last().query, "q=1");
}
