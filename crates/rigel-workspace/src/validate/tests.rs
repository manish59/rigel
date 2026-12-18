use super::*;

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A small, valid project: one collection with an HTTP item, a db item and a message item.
fn good(root: &Path) {
    write(
        root,
        "rigel-project.toml",
        "name = \"Shop\"\nid = \"abc\"\nenvironment = \"local\"\n",
    );
    for env in ["local", "staging"] {
        write(
            root,
            &format!("environments/{env}.toml"),
            &format!(
                "name = \"{env}\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://localhost\"\n\n\
                 [[variables]]\nkey = \"api_token\"\nvalue = \"\"\nsecret = true\n"
            ),
        );
    }
    write(
        root,
        "connections/databases/orders-db.toml",
        "kind = \"postgres\"\nhost = \"localhost\"\ndatabase = \"orders\"\nuser = \"app\"\npassword_var = \"ORDERS_DB_PASSWORD\"\n",
    );
    write(
        root,
        "connections/messaging/events.toml",
        "kind = \"kafka\"\nbrokers = \"localhost:9092\"\n",
    );
    write(root, "collections/orders/rigel.toml", "name = \"Orders\"\n");
    write(
        root,
        "collections/orders/checkout/01-create.req.toml",
        r#"name = "Create order"
seq = 1
method = "POST"
url = "{{base_url}}/orders"

[auth]
type = "bearer"
token = "{{api_token}}"

[body]
type = "json"
text = '{"sku": "B-2"}'

[scripts.tests]
lang = "python"
code = '''
pm.test("created", lambda: pm.expect(pm.response.code).to.equal(201))
pm.environment.set("order_id", pm.response.json()["id"])
'''
"#,
    );
    write(
        root,
        "collections/orders/checkout/02-row.req.toml",
        r#"name = "Order row"
seq = 2
kind = "db"

[db]
connection = "orders-db"
sql = "SELECT status FROM orders WHERE id = $1"
params = ["{{order_id}}"]
"#,
    );
    write(
        root,
        "collections/orders/checkout/03-event.req.toml",
        r#"name = "Order event"
seq = 3
kind = "message"

[message]
source = "kafka:order-events"
connection = "events"

[message.wait]
from = "earliest"
timeout_ms = 10000

[message.wait.filter]
json_path = "$.order_id"
json_value = '"{{order_id}}"'
"#,
    );
}

fn codes(r: &Report) -> Vec<(&str, &str, Option<usize>)> {
    r.problems
        .iter()
        .map(|p| (p.code, p.file.as_str(), p.line))
        .collect()
}

#[test]
fn a_good_project_has_no_problems() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    let r = validate(d.path());
    assert!(r.problems.is_empty(), "{:#?}", r.problems);
    assert_eq!(r.files, 9);
    // The collection alone, and one file, validate the same way.
    assert!(validate(&d.path().join("collections/orders")).ok());
    let one = validate(&d.path().join("collections/orders/checkout/02-row.req.toml"));
    assert!(one.problems.is_empty(), "{:#?}", one.problems);
    assert_eq!(one.files, 1);
    // A folder inside the project reports only its own files.
    write(
        d.path(),
        "collections/orders/other/x.req.toml",
        "name = \"X\"\nkind = \"db\"\n[db]\nconnection = \"nope\"\nsql = \"SELECT 1\"\n",
    );
    let folder = validate(&d.path().join("collections/orders/checkout"));
    assert!(folder.problems.is_empty(), "{:#?}", folder.problems);
    assert_eq!(folder.files, 3);
    let other = validate(&d.path().join("collections/orders/other"));
    assert_eq!(other.errors, 1, "{:#?}", other.problems);
    assert_eq!(other.problems[0].code, code::MISSING_CONNECTION);
}

#[test]
fn every_problem_has_file_line_and_hint() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    good(root);
    let item = "collections/orders/checkout/04-bad.req.toml";
    write(
        root,
        item,
        r#"name = "Bad"
kind = "db"

[db]
connection = "nope"
sql = "SELECT * FROM orders WHERE id = {{order_id}}"
query = "typo"

[scripts.tests]
lang = "ruby"
code = "x"
"#,
    );
    write(
        root,
        "collections/orders/checkout/05-params.req.toml",
        "name = \"P\"\nkind = \"db\"\n[db]\nconnection = \"orders-db\"\nsql = \"SELECT 1 FROM t WHERE a = $1 AND b = $2\"\nparams = [\"1\"]\n",
    );
    write(
        root,
        "collections/orders/checkout/06-secret.req.toml",
        "name = \"S\"\nmethod = \"GET\"\nurl = \"{{base_url}}/x/{{undefined_var}}\"\n[auth]\ntype = \"basic\"\nusername = \"bob\"\npassword = \"hunter2-literal\"\n",
    );
    write(
        root,
        "collections/orders/checkout/07-broken.req.toml",
        "name = \"x\nurl = 1\n",
    );
    let r = validate(root);
    let c = codes(&r);
    let has = |code: &str, file: &str, line: Option<usize>| {
        c.iter()
            .any(|(cc, f, l)| *cc == code && f.ends_with(file) && *l == line)
    };
    assert!(
        has(code::SCRIPT_LANG, "04-bad.req.toml", Some(10)),
        "{c:#?}"
    );
    // With an unknown language the rest of the file is not typed-checked; fix it and look again.
    std::fs::write(
        root.join(item),
        std::fs::read_to_string(root.join(item))
            .unwrap()
            .replace("ruby", "python"),
    )
    .unwrap();
    let r = validate(root);
    let c = codes(&r);
    let has = |code: &str, file: &str, line: Option<usize>| {
        c.iter()
            .any(|(cc, f, l)| *cc == code && f.ends_with(file) && *l == line)
    };
    assert!(
        has(code::MISSING_CONNECTION, "04-bad.req.toml", Some(5)),
        "{c:#?}"
    );
    assert!(
        has(code::SQL_VARIABLE, "04-bad.req.toml", Some(6)),
        "{c:#?}"
    );
    assert!(has(code::UNKNOWN_KEY, "04-bad.req.toml", Some(7)), "{c:#?}");
    assert!(
        has(code::PARAMS_COUNT, "05-params.req.toml", Some(6)),
        "{c:#?}"
    );
    assert!(has(code::SECRET, "06-secret.req.toml", Some(7)), "{c:#?}");
    assert!(
        has(code::MISSING_VARIABLE, "06-secret.req.toml", Some(3)),
        "{c:#?}"
    );
    assert!(has(code::TOML, "07-broken.req.toml", Some(1)), "{c:#?}");
    assert!(!r.ok());
    for p in &r.problems {
        assert!(!p.hint.is_empty(), "{p}");
        assert!(!p.message.contains("hunter2-literal"), "{p}");
        assert!(!p.hint.contains("hunter2-literal"), "{p}");
    }
    // `order_id` is set by step 1's script: not reported as missing.
    assert!(
        !r.problems
            .iter()
            .any(|p| p.code == code::MISSING_VARIABLE && p.message.contains("order_id")),
        "{:#?}",
        r.problems
    );
    let text = r.problems.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    assert!(
        text.iter()
            .any(|t| t.contains("04-bad.req.toml:6: error[sql-variable]")),
        "{text:#?}"
    );
}

#[test]
fn environments_and_connections() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    good(root);
    // A secret value in an environment, a credential-named literal, a missing key in one env.
    write(
        root,
        "environments/staging.toml",
        "name = \"staging\"\n\n[[variables]]\nkey = \"api_token\"\nvalue = \"live-value-123\"\nsecret = true\n\n\
         [[variables]]\nkey = \"db_password\"\nvalue = \"pw-literal\"\n\n\
         [[variables]]\nkey = \"session\"\nvalue = \"plain\"\nsecret = false\n",
    );
    write(
        root,
        "connections/databases/legacy.toml",
        "kind = \"postgres\"\nhost = \"h\"\npassword = \"pw\"\n",
    );
    write(
        root,
        "rigel-project.toml",
        "name = \"Shop\"\nenvironment = \"prod\"\n",
    );
    let r = validate(root);
    let c = codes(&r);
    assert!(
        c.contains(&(code::SECRET, "environments/staging.toml", Some(4))),
        "{c:#?}"
    );
    assert!(
        c.contains(&(code::SECRET, "environments/staging.toml", Some(9))),
        "{c:#?}"
    );
    // `secret = false` written by the user is respected.
    assert!(
        !c.contains(&(code::SECRET, "environments/staging.toml", Some(13))),
        "{c:#?}"
    );
    assert!(
        r.problems.iter().any(|p| p.code == code::MISSING_VARIABLE
            && p.level == Level::Warning
            && p.message.contains("base_url")
            && p.message.contains("staging")),
        "{:#?}",
        r.problems
    );
    assert!(
        c.iter()
            .any(|(cc, f, _)| *cc == code::SECRET && *f == "connections/databases/legacy.toml"),
        "{c:#?}"
    );
    assert!(
        c.contains(&(code::PROJECT, "rigel-project.toml", Some(2))),
        "{c:#?}"
    );
    for p in &r.problems {
        let s = p.to_string();
        assert!(
            !s.contains("live-value-123") && !s.contains("pw-literal"),
            "{s}"
        );
    }
}

#[test]
fn document_statements_and_legacy_variables() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    good(root);
    write(
        root,
        "connections/databases/cache.toml",
        "kind = \"redis\"\nhost = \"localhost\"\n",
    );
    write(
        root,
        "collections/orders/checkout/04-cache.req.toml",
        "name = \"Cache\"\nkind = \"db\"\n[db]\nconnection = \"cache\"\nsql = 'SELECT {\"op\": \"get\", \"target\": \"order:{{order_id}}\"}'\n",
    );
    write(
        root,
        "collections/orders/rigel.toml",
        "name = \"Orders\"\n[[variables]]\nkey = \"x\"\nvalue = \"1\"\n",
    );
    let r = validate(root);
    let c = codes(&r);
    assert!(
        !c.iter().any(|(_, f, _)| f.ends_with("04-cache.req.toml")),
        "{c:#?}"
    );
    let legacy = r
        .problems
        .iter()
        .find(|p| p.code == code::UNKNOWN_KEY && p.file.ends_with("rigel.toml"))
        .unwrap();
    assert_eq!(legacy.line, Some(2));
    assert!(legacy.hint.contains("environments/"), "{legacy}");
}

#[test]
fn not_a_project() {
    let d = tempfile::tempdir().unwrap();
    let r = validate(d.path());
    assert!(!r.ok());
    write(d.path(), "c/rigel.toml", "name = \"C\"\n");
    let r = validate(&d.path().join("c"));
    assert!(
        r.problems[0].message.contains("no project"),
        "{:#?}",
        r.problems
    );
}

#[test]
fn check_item_text_before_writing() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    let coll = d.path().join("collections/orders");
    let file = coll.join("checkout/09-new.req.toml");
    let ok = "name = \"N\"\nkind = \"db\"\n[db]\nconnection = \"orders-db\"\nsql = \"SELECT 1 FROM t WHERE id = $1\"\nparams = [\"{{order_id}}\"]\n";
    assert!(check_item_text(&coll, &file, ok).is_empty());
    let bad = ok.replace("orders-db", "missing");
    let p = check_item_text(&coll, &file, &bad);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert_eq!(p[0].file, "collections/orders/checkout/09-new.req.toml");
    assert_eq!(p[0].code, code::MISSING_CONNECTION);
}

#[test]
fn a_known_table_holding_only_unknown_keys_is_reported() {
    // `[scripts] test = "..."` used to pass: the scripts table had no known key, serialized
    // back as nothing, and the whole table was taken for a known key. The tests never ran.
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    write(
        d.path(),
        "collections/orders/checkout/09-wrong-scripts.req.toml",
        "name = \"Wrong\"\nmethod = \"GET\"\nurl = \"{{base_url}}/x\"\n\n[scripts]\ntest = '''\nrigel.test(\"x\", () => {});\n'''\n",
    );
    // A table that is wholly unknown is still reported once, as the table.
    write(
        d.path(),
        "collections/orders/checkout/10-unknown-table.req.toml",
        "name = \"Odd\"\nmethod = \"GET\"\nurl = \"{{base_url}}/x\"\n\n[extra]\na = 1\nb = 2\n",
    );
    let r = validate(d.path());
    let unknown: Vec<_> = r
        .problems
        .iter()
        .filter(|p| p.code == code::UNKNOWN_KEY)
        .map(|p| {
            (
                p.file.rsplit('/').next().unwrap().to_owned(),
                p.message.clone(),
                p.line,
                p.hint.clone(),
            )
        })
        .collect();
    assert!(
        unknown
            .iter()
            .any(|(f, m, l, h)| f == "09-wrong-scripts.req.toml"
                && m.contains("`scripts.test`")
                && *l == Some(6)
                && h.contains("[scripts.tests]")),
        "{unknown:#?}"
    );
    let odd: Vec<_> = unknown
        .iter()
        .filter(|u| u.0 == "10-unknown-table.req.toml")
        .collect();
    assert_eq!(odd.len(), 1, "{unknown:#?}");
    assert!(odd[0].1.contains("`extra`"), "{unknown:#?}");
}

#[test]
fn oauth2_signing_key_is_named_by_a_secret_variable() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    good(root);
    // `ENTRA_APP_CERT` is secret in local, plain in staging; `MISSING` is defined nowhere.
    write(
        root,
        "environments/local.toml",
        "name = \"local\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://localhost\"\n\n\
         [[variables]]\nkey = \"api_token\"\nvalue = \"\"\nsecret = true\n\n\
         [[variables]]\nkey = \"ENTRA_APP_CERT\"\nvalue = \"\"\nsecret = true\n",
    );
    write(
        root,
        "environments/staging.toml",
        "name = \"staging\"\n\n[[variables]]\nkey = \"base_url\"\nvalue = \"http://localhost\"\n\n\
         [[variables]]\nkey = \"api_token\"\nvalue = \"\"\nsecret = true\n\n\
         [[variables]]\nkey = \"ENTRA_APP_CERT\"\nvalue = \"cert.p12\"\nsecret = false\n",
    );
    let item = |var_line: &str| {
        format!(
            "name = \"Graph\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/me\"\n\n[auth]\n\
             type = \"oauth2\"\ntoken_url = \"https://login.example/token\"\nclient_id = \"app\"\n\
             client_auth = \"private_key_jwt\"\n{var_line}scope = \"https://graph.example/.default\"\n"
        )
    };
    write(
        root,
        "collections/orders/checkout/10-plain.req.toml",
        &item("client_key_var = \"ENTRA_APP_CERT\"\n"),
    );
    write(
        root,
        "collections/orders/checkout/11-none.req.toml",
        &item(""),
    );
    write(
        root,
        "collections/orders/checkout/12-braces.req.toml",
        &item("client_key_var = \"{{ENTRA_APP_CERT}}\"\nclient_key_password_var = \"MISSING\"\n"),
    );
    let r = validate(root);
    let got = codes(&r);
    let has = |file: &str, needle: &str, level: Level| {
        r.problems
            .iter()
            .any(|p| p.file.ends_with(file) && p.message.contains(needle) && p.level == level)
    };
    assert!(
        has(
            "10-plain.req.toml",
            "not marked secret in environment(s): staging",
            Level::Error
        ),
        "{got:?}"
    );
    assert!(
        has("11-none.req.toml", "needs `client_key_var`", Level::Error),
        "{got:?}"
    );
    assert!(
        has(
            "12-braces.req.toml",
            "must be the name of a secret",
            Level::Error
        ),
        "{got:?}"
    );
    assert!(
        has(
            "12-braces.req.toml",
            "`MISSING` (auth.client_key_password_var) is not a secret variable",
            Level::Warning
        ),
        "{got:?}"
    );
    // A key written into the item instead is refused by the scanner and as an unknown key.
    write(
        root,
        "collections/orders/checkout/13-literal.req.toml",
        &item(
            "client_key = \"-----BEGIN PRIVATE KEY-----\\nMIIEvQ\"\nclient_key_var = \"ENTRA_APP_CERT\"\n",
        ),
    );
    let r = validate(root);
    assert!(
        r.problems
            .iter()
            .any(|p| p.file.ends_with("13-literal.req.toml")
                && p.level == Level::Error
                && p.message.contains("private_key")),
        "{:?}",
        codes(&r)
    );
}
/// ADR 0048: a paging cursor under a "token" name is not a credential; a real-looking token
/// under the same name still is.
#[test]
fn paging_cursors_pass_and_real_tokens_still_flag() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    let item = |value: &str| {
        format!(
            "name = \"Page\"\nmethod = \"GET\"\nurl = \"{{{{base_url}}}}/runs?continuationToken={value}\"\n\n[[params]]\nkey = \"nextPageToken\"\nvalue = \"{value}\"\n"
        )
    };
    write(
        d.path(),
        "collections/orders/paging/list.req.toml",
        &item("2026-12-03%7C1"),
    );
    let r = validate(d.path());
    assert!(
        !r.problems.iter().any(|p| p.code == code::SECRET),
        "{:#?}",
        r.problems
    );
    write(
        d.path(),
        "collections/orders/paging/list.req.toml",
        &item("x9Qm2LpZ7vRt4KwB8nYc"),
    );
    let r = validate(d.path());
    let secrets: Vec<_> = r
        .problems
        .iter()
        .filter(|p| p.code == code::SECRET)
        .collect();
    assert_eq!(secrets.len(), 2, "{secrets:#?}");
}

/// A reviewed `not-secret.toml` entry clears the key-name check for that file and key only,
/// and `validate` lists it; provider-format secrets stay flagged.
#[test]
fn reviewed_overrides_clear_one_field_and_are_listed() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    write(
        d.path(),
        "collections/orders/paging/list.req.toml",
        "name = \"Page\"\nmethod = \"GET\"\nurl = \"{{base_url}}/runs\"\n\n[[params]]\nkey = \"session_page\"\nvalue = \"x9Qm2LpZ7vRt4KwB8nYc\"\n\n[[params]]\nkey = \"api_token\"\nvalue = \"x9Qm2LpZ7vRt4KwB8nYd\"\n",
    );
    let before = validate(d.path());
    assert_eq!(
        before
            .problems
            .iter()
            .filter(|p| p.code == code::SECRET)
            .count(),
        2
    );
    write(
        d.path(),
        NOT_SECRET_FILE,
        "[[not_secret]]\npath = \"collections/orders/paging/list.req.toml\"\nkey = \"session_page\"\nreason = \"opaque page handle, not a credential (reviewed)\"\n\n[[not_secret]]\npath = \"collections/orders/gone.req.toml\"\nkey = \"token\"\nreason = \"old\"\n",
    );
    let r = validate(d.path());
    let secrets: Vec<_> = r
        .problems
        .iter()
        .filter(|p| p.code == code::SECRET)
        .collect();
    assert_eq!(secrets.len(), 1, "{secrets:#?}");
    assert!(secrets[0].message.contains("api_token"));
    assert_eq!(r.overrides.len(), 2);
    assert!(r.overrides[0].used && !r.overrides[1].used);
    // A provider-format secret is never overridable.
    write(
        d.path(),
        "collections/orders/paging/list.req.toml",
        "name = \"Page\"\nmethod = \"GET\"\nurl = \"{{base_url}}/runs\"\n\n[[params]]\nkey = \"session_page\"\nvalue = \"ghp_aB3dE6gH9jK2mN5pQ8sT1vW4yZ7bC0eF3hJ6\"\n",
    );
    let r = validate(d.path());
    assert!(r.problems.iter().any(|p| p.code == code::SECRET));
    // A broken entry is an error of the overrides file.
    write(
        d.path(),
        NOT_SECRET_FILE,
        "[[not_secret]]\npath = \"x\"\nkey = \"k\"\n",
    );
    let r = validate(d.path());
    assert!(
        r.problems
            .iter()
            .any(|p| p.file == NOT_SECRET_FILE && p.message.contains("reason")),
        "{:#?}",
        r.problems
    );
}

/// `[[fixtures]]` in folder.toml: kinds, keys, sources inside the project, ports, services.
#[test]
fn fixtures_are_validated() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    write(d.path(), "mocks/api/rigel.toml", "name = \"Mock\"\n");
    write(
        d.path(),
        "collections/orders/flow/folder.toml",
        "name = \"Flow\"\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = 4010\nfaults = [\"GET /items=status:429@1\"]\n\n[[fixtures]]\nkind = \"service\"\nname = \"mail\"\n",
    );
    let r = validate(d.path());
    assert!(r.ok(), "{:#?}", r.problems);
    write(
        d.path(),
        "collections/orders/flow/folder.toml",
        "name = \"Flow\"\n\n[[fixtures]]\nkind = \"program\"\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"../outside\"\nport = 80\nfaults = [\"nonsense\"]\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/missing\"\n\n[[fixtures]]\nkind = \"service\"\nname = \"shell\"\nport = 1\n\n[[fixtures]]\nkind = \"mock\"\nsource = \"mocks/api\"\nport = 4011\ncommand = \"rm -rf /\"\n",
    );
    let r = validate(d.path());
    let msgs: Vec<&str> = r
        .problems
        .iter()
        .filter(|p| p.file.ends_with("folder.toml"))
        .map(|p| p.message.as_str())
        .collect();
    for want in [
        "unknown fixture kind",
        "inside the project",
        "below 1024",
        "is not `[METHOD ]PATH",
        "does not exist",
        "needs `port`",
        "unknown service",
        "does not apply",
        "unknown key `fixtures",
    ] {
        assert!(msgs.iter().any(|m| m.contains(want)), "{want}: {msgs:#?}");
    }
}


/// ADR 0046: a Python script that imports a module the sandbox does not provide, or calls
/// `open(`, is reported with its file line before anything runs; JavaScript is not scanned.
#[test]
fn python_scripts_with_refused_imports_or_open() {
    let d = tempfile::tempdir().unwrap();
    good(d.path());
    write(
        d.path(),
        "collections/orders/checkout/04-py.req.toml",
        r#"name = "Py"
seq = 4
method = "GET"
url = "{{base_url}}/x"

[scripts.pre_request]
lang = "js"
code = "const os = require('os'); // import os"

[scripts.tests]
lang = "python"
code = '''
import re, hmac
import random
x = "import os"  # import socket
data = open("secrets.txt").read()
'''
"#,
    );
    write(
        d.path(),
        "collections/orders/checkout/folder.toml",
        "[scripts.setup]\nlang = \"python\"\ncode = \"from subprocess import run\"\n",
    );
    write(
        d.path(),
        "collections/orders/scripts/lib/helpers.py",
        "import json\nfrom datetime import datetime\n\nimport os.path\n",
    );
    let r = validate(d.path());
    let got: Vec<_> = codes(&r)
        .into_iter()
        .filter(|(c, _, _)| c.starts_with("script-"))
        .collect();
    assert_eq!(
        got,
        vec![
            (
                code::SCRIPT_IMPORT,
                "collections/orders/checkout/04-py.req.toml",
                Some(14)
            ),
            (
                code::SCRIPT_OPEN,
                "collections/orders/checkout/04-py.req.toml",
                Some(16)
            ),
            (
                code::SCRIPT_IMPORT,
                "collections/orders/checkout/folder.toml",
                Some(3)
            ),
            (
                code::SCRIPT_IMPORT,
                "collections/orders/scripts/lib/helpers.py",
                Some(4)
            ),
        ],
        "{:#?}",
        r.problems
    );
    let random = r
        .problems
        .iter()
        .find(|p| p.code == code::SCRIPT_IMPORT && p.line == Some(14))
        .unwrap();
    assert!(random.message.contains("`random`"), "{}", random.message);
    assert!(random.hint.contains("rigel.faker"), "{}", random.hint);
    assert!(
        r.problems
            .iter()
            .all(|p| p.level == Level::Error || !p.code.starts_with("script-"))
    );
    // One file, and the library file alone, report the same.
    let one = validate(&d.path().join("collections/orders/checkout/04-py.req.toml"));
    assert_eq!(one.errors, 2, "{:#?}", one.problems);
    let lib = validate(&d.path().join("collections/orders/scripts/lib/helpers.py"));
    assert_eq!(
        codes(&lib),
        vec![(
            code::SCRIPT_IMPORT,
            "collections/orders/scripts/lib/helpers.py",
            Some(4)
        )]
    );
    // An agent's new item with a refused import is refused before it is written.
    let coll = d.path().join("collections/orders");
    let file = coll.join("checkout/09-new.req.toml");
    let item = "name = \"N\"\nmethod = \"GET\"\nurl = \"{{base_url}}/\"\n[scripts.tests]\nlang = \"python\"\ncode = \"import socket\"\n";
    let p = check_item_text(&coll, &file, item);
    assert_eq!(p.len(), 1, "{p:#?}");
    assert_eq!(p[0].line, Some(6));
    assert!(blocks_write(&p[0]));
}
