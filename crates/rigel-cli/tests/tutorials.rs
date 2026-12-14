//! The tutorial collections (`examples/tutorials/`) must keep passing, so the docs in
//! `docs/tutorials/` never rot. Each one runs against its own local mock
//! (`rigel mock --from api.yaml`); no network. Tutorial 05 needs the Docker stack and is
//! covered by `RIGEL_TEST_SERVICES=1` only.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};

use serde_json::Value;

fn examples() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/tutorials")
}

/// Copy a tutorial into a temp dir, so runs never write into the repository.
fn copy_tutorial(name: &str) -> tempfile::TempDir {
    fn copy(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let target = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy(&e.path(), &target);
            } else {
                std::fs::copy(e.path(), &target).unwrap();
            }
        }
    }
    let dir = tempfile::tempdir().unwrap();
    copy(&examples().join(name), dir.path());
    dir
}

/// A running `rigel mock`; killed on drop.
struct Mock {
    child: Child,
    base: String,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `rigel mock <args> --port 0`, waiting for its "mocking ... on http://" line.
fn mock(args: &[&str]) -> Mock {
    let mut child = Command::new(env!("CARGO_BIN_EXE_rigel"))
        .arg("mock")
        .args(args)
        .args(["--port", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let addr = loop {
        let line = lines.next().expect("mock exited early").unwrap();
        if line.starts_with("mocking ")
            && let Some(rest) = line.split("http://").nth(1)
        {
            break rest.trim().to_owned();
        }
    };
    // Keep draining stderr so the mock never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    Mock {
        child,
        base: format!("http://{addr}"),
    }
}

fn rigel(dir: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_rigel"));
    cmd.args(args)
        .current_dir(dir)
        .env_remove("HTTP_PROXY")
        .env_remove("HTTPS_PROXY")
        .env_remove("ALL_PROXY")
        .env_remove("http_proxy")
        .env_remove("https_proxy")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("RIGEL_TRUST_FILE", dir.join(".trusted-store.toml"));
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// `rigel --json run . -e local --trust --env-var base=<mock> ...`: the run summary.
fn run(dir: &Path, base: &str, extra: &[&str], envs: &[(&str, &str)]) -> Value {
    let base_var = format!("base={base}");
    let mut args = vec![
        "--json",
        "run",
        ".",
        "-e",
        "local",
        "--trust",
        "--env-var",
        &base_var,
    ];
    args.extend_from_slice(extra);
    let out = rigel(dir, &args, envs);
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(&out)));
    doc
}

/// Every request and every test of the run passed, and there were `min_tests` or more.
fn assert_green(doc: &Value, min_tests: u64) {
    let pretty = serde_json::to_string_pretty(doc).unwrap();
    assert_eq!(doc["exit_code"], 0, "{pretty}");
    let mut tests = 0;
    for r in doc["data"]["results"].as_array().expect("results") {
        for t in r["tests"].as_array().into_iter().flatten() {
            tests += 1;
            assert_eq!(t["status"], "passed", "{}: {t}", r["name"]);
        }
    }
    assert!(tests >= min_tests, "only {tests} tests ran: {pretty}");
}

/// The console lines a request's scripts printed.
fn console(doc: &Value, name: &str) -> String {
    let r = doc["data"]["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name)
        .unwrap_or_else(|| panic!("no result {name}"));
    r["console"].to_string()
}

#[test]
fn tutorial_01_getting_started() {
    let dir = copy_tutorial("01-getting-started");
    let m = spec_mock(dir.path(), &["--validate"]);
    let doc = run(
        dir.path(),
        &m.base,
        &[],
        &[("RIGEL_SECRET_API_KEY", "tutorial-key")],
    );
    assert_green(&doc, 6);
}

fn spec_mock(dir: &Path, extra: &[&str]) -> Mock {
    let spec = dir.join("api.yaml").to_string_lossy().into_owned();
    let mut args = vec!["--from", spec.as_str()];
    args.extend_from_slice(extra);
    mock(&args)
}

#[test]
fn tutorial_02_templates() {
    let dir = copy_tutorial("02-templates");
    let m = spec_mock(dir.path(), &[]);
    assert_green(&run(dir.path(), &m.base, &[], &[]), 15);
}

#[test]
fn tutorial_03_fake_data_and_seeds() {
    let dir = copy_tutorial("03-fake-data");
    let m = spec_mock(dir.path(), &[]);
    let a = run(dir.path(), &m.base, &["--seed", "42"], &[]);
    assert_green(&a, 15);
    // The same seed sends the same fake person; another seed does not.
    let b = run(dir.path(), &m.base, &["--seed", "42"], &[]);
    let c = run(dir.path(), &m.base, &["--seed", "43"], &[]);
    // The script prints the person without its clock-based fields.
    let person = |d: &Value| console(d, "01 Sign up a random person");
    assert!(person(&a).contains("@example."), "{}", person(&a));
    assert_eq!(person(&a), person(&b));
    assert_ne!(person(&a), person(&c));
}

#[test]
fn tutorial_04_scripts_tests_data_and_history() {
    let dir = copy_tutorial("04-scripts-and-tests");
    let m = spec_mock(dir.path(), &[]);
    let secret = [("RIGEL_SECRET_PASSWORD", "pw")];
    assert_green(&run(dir.path(), &m.base, &[], &secret), 10);

    // Data-driven: three rows, three iterations.
    let doc = run(dir.path(), &m.base, &["-d", "data/notes.csv"], &secret);
    assert_green(&doc, 20);
    assert_eq!(doc["data"]["stats"]["iterations"], 3, "{doc}");

    // Run history: store a run, pin it as the baseline, compare the next one.
    let base_var = format!("base={}", m.base);
    let stored = |extra: &[&str]| {
        let mut args = vec![
            "run",
            "--config",
            "runs/smoke.run.toml",
            "--trust",
            "--env-var",
            &base_var,
        ];
        args.extend_from_slice(extra);
        rigel(dir.path(), &args, &secret)
    };
    let out = stored(&[]);
    assert!(out.status.success(), "{}", text(&out));
    let out = rigel(dir.path(), &["runs", "baseline", "latest"], &[]);
    assert!(out.status.success(), "{}", text(&out));
    let out = stored(&["--against-baseline"]);
    assert!(out.status.success(), "{}", text(&out));
    let out = rigel(dir.path(), &["runs", "diff", "baseline", "latest"], &[]);
    assert!(out.status.success(), "{}", text(&out));
}

/// Needs the Docker stack: `scripts/test-services.sh up && scripts/test-services.sh seed`,
/// then `RIGEL_TEST_SERVICES=1`. Ignored otherwise; asked for without the stack, it fails.
#[test]
#[ignore = "needs the testenv stack; run with scripts/test-services.sh exec cargo test -p rigel-cli --test tutorials tutorial_05 -- --ignored"]
fn tutorial_05_end_to_end_services_live() {
    assert!(
        std::env::var("RIGEL_TEST_SERVICES").as_deref() == Ok("1"),
        "set RIGEL_TEST_SERVICES=1 with the testenv stack running"
    );
    let dir = copy_tutorial("05-end-to-end-services");
    let out = rigel(
        dir.path(),
        &[
            "--json",
            "run",
            ".",
            "-e",
            "testenv",
            "--capture",
            "--trust",
        ],
        &[
            ("RIGEL_SECRET_PG_PASSWORD", "rigel"),
            ("RIGEL_SECRET_S3_ACCESS_KEY", "rigelminio"),
            ("RIGEL_SECRET_S3_SECRET_KEY", "rigelminio-secret"),
        ],
    );
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(&out)));
    assert_green(&doc, 13);
}

#[test]
fn tutorial_06_mock_servers() {
    let dir = copy_tutorial("06-mock-servers");
    let m = spec_mock(dir.path(), &["--validate"]);
    assert_green(&run(dir.path(), &m.base, &[], &[]), 9);
    // The same pets, served from a Postman export and from a HAR file.
    for src in ["sources/pets.postman_collection.json", "sources/pets.har"] {
        let file = dir.path().join(src).to_string_lossy().into_owned();
        let m = mock(&["--from", file.as_str()]);
        let doc = run(
            dir.path(),
            &m.base,
            &["--folder", "01 List pets (spec example)"],
            &[],
        );
        assert_green(&doc, 2);
    }
}

#[test]
fn tutorial_07_git_collection() {
    let dir = copy_tutorial("07-git");
    let m = spec_mock(dir.path(), &[]);
    assert_green(&run(dir.path(), &m.base, &[], &[]), 4);
}

#[test]
fn tutorial_08_import_export_load() {
    let dir = copy_tutorial("08-import-export-load");
    let m = spec_mock(dir.path(), &[]);
    assert_green(&run(dir.path(), &m.base, &[], &[]), 3);

    // Imports go next to the collection, never inside it (a sub-directory is a folder).
    let work = tempfile::tempdir().unwrap();
    let to = |name: &str| work.path().join(name).to_string_lossy().into_owned();

    // Import the Postman export and run it: its tests come along.
    let out = rigel(
        dir.path(),
        &[
            "import",
            "products.postman_collection.json",
            &to("from-postman"),
        ],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out));
    let base_var = format!("base={}", m.base);
    let out = rigel(
        &work.path().join("from-postman"),
        &["--json", "run", ".", "--trust", "--env-var", &base_var],
        &[],
    );
    let doc: Value = serde_json::from_slice(&out.stdout)
        .unwrap_or_else(|e| panic!("not JSON ({e}): {}", text(&out)));
    assert_green(&doc, 3);

    // cURL and OpenAPI import.
    for (file, out_dir, n) in [
        ("create-product.curl", "from-curl", 1),
        ("api.yaml", "from-openapi", 2),
    ] {
        let out = rigel(dir.path(), &["import", file, &to(out_dir)], &[]);
        assert!(out.status.success(), "{file}: {}", text(&out));
        assert!(
            text(&out).contains(&format!("Imported {n} request(s)")),
            "{file}: {}",
            text(&out)
        );
    }

    // Postman export: exactly the collection's two requests.
    let exported_path = to("products.postman.json");
    let out = rigel(
        dir.path(),
        &["export", ".", "--format", "postman", "-o", &exported_path],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out));
    let exported: Value = serde_json::from_slice(&std::fs::read(&exported_path).unwrap()).unwrap();
    assert_eq!(
        exported["item"].as_array().map(Vec::len),
        Some(2),
        "{exported}"
    );

    // A short load test with thresholds.
    let out = rigel(
        dir.path(),
        &[
            "load",
            ".",
            "-e",
            "local",
            "--env-var",
            &base_var,
            "--request",
            "01 List products",
            "--vus",
            "2",
            "--iterations",
            "20",
            "--threshold",
            "error_rate<1%",
        ],
        &[],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("PASSED"), "{}", text(&out));
}
