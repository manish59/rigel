//! `rigel services up|down|status|init` and `rigel run --capture` attaching to them.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Command, Output};

use rigel_model::fs::save_request;
use rigel_model::{Request, Script, ScriptLang};

fn rigel(cfg: &Path, args: &[&str]) -> Output {
    rigel_isolated()
        .args(args)
        .env("RIGEL_TRUST", "1")
        .env("RIGEL_CONFIG_DIR", cfg)
        .output()
        .unwrap()
}

fn text(o: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}

fn get(addr: &str, path: &str) -> (u16, String) {
    let mut s = TcpStream::connect(addr).unwrap();
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).unwrap();
    let status = buf.split_whitespace().nth(1).unwrap().parse().unwrap();
    (status, buf)
}

/// Stops the services even when an assertion fails.
struct Down<'a>(&'a Path, &'a str);

impl Drop for Down<'_> {
    fn drop(&mut self) {
        let _ = rigel(self.0, &["services", "down", "--project", self.1]);
    }
}

#[test]
fn up_status_run_and_down() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config");
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(root.join("collections/api")).unwrap();
    std::fs::write(
        root.join("rigel-project.toml"),
        "name = \"shop\"\nid = \"svc-test-1\"\n",
    )
    .unwrap();
    let proj = root.to_str().unwrap();

    let o = rigel(&cfg, &["services", "init", "--project", proj]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(root.join("services/oidc.toml").is_file());
    // Free ports, OIDC on.
    std::fs::write(
        root.join("services/services.toml"),
        "[mail]\nport = 0\n[http]\nport = 0\n[oidc]\nenabled = true\nport = 0\npreset = \"google\"\n",
    )
    .unwrap();

    let o = rigel(&cfg, &["services", "status", "--project", proj, "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["running"], false);

    let o = rigel(&cfg, &["services", "up", "--project", proj]);
    let _down = Down(&cfg, proj);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("SMTP_HOST=127.0.0.1"), "{out}");
    assert!(out.contains("OIDC_CLIENT_ID=rigel-dev-client"), "{out}");
    assert!(out.contains("OIDC_ISSUER=http://127.0.0.1:"), "{out}");

    let o = rigel(&cfg, &["services", "status", "--project", proj, "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["running"], true, "{v}");
    let issuer = v["env"]["OIDC_ISSUER"].as_str().unwrap().to_owned();
    let oidc_addr = issuer
        .trim_start_matches("http://")
        .trim_end_matches("/google")
        .to_owned();
    let (status, body) = get(&oidc_addr, "/google/.well-known/openid-configuration");
    assert_eq!(status, 200);
    assert!(body.contains(&format!("\"issuer\":\"{issuer}\"")), "{body}");
    // The signing key lives in the per-user config folder, not in the project.
    assert!(cfg.join("oidc-keys/svc-test-1.der").is_file());
    assert!(
        !root.join("services").read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".der"))
    );

    // `rigel run --capture` attaches: pm.oauth and run values come from the running set.
    let coll = root.join("collections/api");
    std::fs::write(coll.join("rigel.toml"), "name = \"api\"\n").unwrap();
    let mut req = Request::new(
        "Discovery",
        "GET",
        "{{rigel_oidc_base}}/google/.well-known/openid-configuration",
    );
    req.scripts.pre_request = Some(Script {
        lang: ScriptLang::Js,
        code: "const t = await pm.oauth.login('alice', 'google'); pm.variables.set('email', t.claims.email);".into(),
    });
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('ok', () => pm.response.to.have.status(200));\n\
               pm.test('one run id', () => pm.expect(pm.run.id).to.eql(pm.variables.get('rigel_run_id')));\n\
               pm.test('email', () => pm.expect(pm.variables.get('email')).to.eql('alice@example.test'));\n\
               pm.test('token', () => pm.expect(pm.globals.get('oauth_id_token').length).to.be.above(100));"
            .into(),
    });
    save_request(&coll.join("discovery.req.toml"), &req).unwrap();
    let o = rigel(&cfg, &["run", coll.to_str().unwrap(), "--capture"]);
    let out = text(&o);
    assert!(o.status.success(), "{out}");
    assert!(out.contains("attached to `rigel services up`"), "{out}");

    let o = rigel(&cfg, &["services", "down", "--project", proj]);
    assert!(o.status.success(), "{}", text(&o));
    assert!(!root.join(".rigel/services.json").exists());
    let o = rigel(&cfg, &["services", "status", "--project", proj, "--json"]);
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(v["running"], false);
}

#[test]
fn only_and_bad_names() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config");
    let proj = tmp.path().to_str().unwrap();
    let o = rigel(
        &cfg,
        &["services", "up", "--project", proj, "--only", "fax"],
    );
    assert!(!o.status.success());
    assert!(text(&o).contains("unknown service \"fax\""), "{}", text(&o));
    let o = rigel(&cfg, &["services", "status", "--project", proj]);
    let out = text(&o);
    assert!(out.contains("not running"), "{out}");
    assert!(out.contains("SMTP_PORT=1025"), "{out}");
}

/// `rigel run --capture` without a services set: the capture run id is the script's run id.
#[test]
fn local_capture_shares_one_run_id() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = tmp.path().join("config");
    let coll = tmp.path().join("collections/api");
    std::fs::create_dir_all(&coll).unwrap();
    std::fs::write(
        tmp.path().join("rigel-project.toml"),
        "name = \"p\"\nid = \"svc-test-2\"\n",
    )
    .unwrap();
    std::fs::write(coll.join("rigel.toml"), "name = \"api\"\n").unwrap();
    let mut req = Request::new("Ping", "GET", "{{rigel_http_base}}/");
    req.scripts.tests = Some(Script {
        lang: ScriptLang::Js,
        code: "pm.test('one run id', () => pm.expect(pm.run.id).to.eql(pm.variables.get('rigel_run_id')));"
            .into(),
    });
    save_request(&coll.join("ping.req.toml"), &req).unwrap();
    let o = rigel(
        &cfg,
        &[
            "run",
            coll.to_str().unwrap(),
            "--capture",
            "--smtp",
            "127.0.0.1:0",
            "--http",
            "127.0.0.1:0",
        ],
    );
    let out = text(&o);
    assert!(o.status.success() && out.contains("one run id"), "{out}");
}

/// `rigel` with config, data and cache directories of this test process only, so tests never
/// write to the developer's trust store, history or vault (RIGEL-AUDIT-053).
fn rigel_isolated() -> Command {
    let base = std::env::temp_dir().join(format!("rigel-cli-test-{}", std::process::id()));
    let mut c = Command::new(env!("CARGO_BIN_EXE_rigel"));
    c.env("RIGEL_CONFIG_DIR", base.join("config"))
        .env("RIGEL_DATA_DIR", base.join("data"))
        .env("RIGEL_CACHE_DIR", base.join("cache"));
    c
}
