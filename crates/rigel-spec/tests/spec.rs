//! Fixture-driven tests for the model, lint rules, output formats, docs site
//! and editor backend.

use std::path::{Path, PathBuf};
use std::time::Instant;

use rigel_spec::diag::{Diagnostic, Severity};
use rigel_spec::docs::{self, DocsOptions};
use rigel_spec::lint::{self, LintConfig, RuleSetting};
use rigel_spec::model::{Dialect, Spec};
use rigel_spec::{editor, lint_text};

fn fx(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

fn lint_file(name: &str, cfg: &LintConfig) -> Vec<Diagnostic> {
    let path = fx(name);
    let text = std::fs::read_to_string(&path).unwrap();
    lint_text(&text, path.parent(), cfg)
}

fn rules(d: &[Diagnostic]) -> Vec<&str> {
    let mut r: Vec<&str> = d.iter().map(|d| d.rule.as_str()).collect();
    r.sort_unstable();
    r.dedup();
    r
}

fn show(d: &[Diagnostic]) -> String {
    d.iter()
        .map(|d| {
            format!(
                "{}:{} {} {} {}",
                d.line,
                d.column,
                d.severity.as_str(),
                d.rule,
                d.message
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Compare with a snapshot file; `UPDATE_SNAPSHOTS=1` rewrites it.
fn snapshot(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/snapshots")
        .join(name);
    if std::env::var_os("UPDATE_SNAPSHOTS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("missing snapshot {name}; run with UPDATE_SNAPSHOTS=1"));
    assert!(
        expected == actual,
        "snapshot {name} differs (run with UPDATE_SNAPSHOTS=1 to update)"
    );
}

// ------------------------------------------------------------ dialects --

#[test]
fn petstore_30_31_and_swagger_20_are_clean() {
    for (name, dialect) in [
        ("petstore30.yaml", Dialect::Oas30),
        ("petstore31.json", Dialect::Oas31),
        ("swagger2.json", Dialect::Swagger20),
    ] {
        let spec = Spec::load(&fx(name)).unwrap();
        assert_eq!(spec.dialect, dialect, "{name}");
        let d = lint::lint(&spec, &LintConfig::default());
        assert!(d.is_empty(), "{name}:\n{}", show(&d));
        assert!(!spec.operations().is_empty());
    }
}

#[test]
fn typed_views() {
    let spec = Spec::load(&fx("petstore30.yaml")).unwrap();
    assert_eq!(spec.title(), Some("Petstore"));
    assert_eq!(spec.servers()[0].url, "https://petstore.example.com/v1");
    let ops = spec.operations();
    assert_eq!(ops.len(), 3);
    let get = ops
        .iter()
        .find(|o| o.method == "get" && o.path == "/pets/{petId}")
        .unwrap();
    assert_eq!(
        spec.parameters_of(get).len(),
        1,
        "path-level parameter is inherited"
    );
    assert_eq!(spec.components().len(), 3);

    let sw = Spec::load(&fx("swagger2.json")).unwrap();
    assert_eq!(sw.servers()[0].url, "https://petstore.example.com/v1");
    assert_eq!(sw.components().len(), 1);
}

// -------------------------------------------------------------- broken --

#[test]
fn broken_spec_violates_each_rule() {
    let mut cfg = LintConfig::default();
    cfg.set(
        "path-case",
        RuleSetting {
            enabled: Some(true),
            ..RuleSetting::default()
        },
    );
    cfg.set(
        "operation-id-case",
        RuleSetting {
            enabled: Some(true),
            style: Some("pascal".into()),
            ..RuleSetting::default()
        },
    );
    let d = lint_file("broken.yaml", &cfg);
    let got = rules(&d);
    for want in [
        "component-name",
        "duplicate-operation-id",
        "duplicate-parameter",
        "duplicate-path",
        "duplicate-tag",
        "example-schema-mismatch",
        "info-contact",
        "info-description",
        "invalid-parameter-location",
        "invalid-response-code",
        "invalid-type",
        "operation-description",
        "operation-id-case",
        "operation-operationId",
        "operation-success-response",
        "operation-summary",
        "operation-tag-defined",
        "operation-tags",
        "parameter-description",
        "path-case",
        "path-format",
        "path-param-not-in-template",
        "path-param-required",
        "path-param-undeclared",
        "required-field",
        "security-scheme-undefined",
        "servers-not-empty",
        "unknown-path-item-key",
        "unresolved-ref",
        "unused-component",
    ] {
        assert!(
            got.contains(&want),
            "missing {want}; got {got:?}\n{}",
            show(&d)
        );
    }
    // positions point at the offending lines
    let at = |rule: &str| d.iter().find(|d| d.rule == rule).unwrap();
    assert_eq!((at("invalid-type").line, at("invalid-type").column), (4, 3));
    assert_eq!(at("servers-not-empty").line, 5);
    assert_eq!(at("duplicate-tag").line, 8);
    assert_eq!(at("path-format").line, 55);
    assert_eq!(at("example-schema-mismatch").line, 76);
    assert!(
        at("example-schema-mismatch")
            .message
            .contains("expected integer")
    );
    assert!(d.iter().all(|d| d.line >= 1 && d.column >= 1));
}

#[test]
fn config_disables_and_regrades_rules() {
    let cfg = LintConfig::parse(
        "[rules]\noperation-summary = \"off\"\ninfo-contact = \"error\"\n[rules.unused-component]\nenabled = false\n",
    )
    .unwrap();
    let d = lint_file("broken.yaml", &cfg);
    assert!(!rules(&d).contains(&"operation-summary"));
    assert!(!rules(&d).contains(&"unused-component"));
    assert_eq!(
        d.iter()
            .find(|d| d.rule == "info-contact")
            .unwrap()
            .severity,
        Severity::Error
    );
}

#[test]
fn version_and_syntax_problems() {
    let cfg = LintConfig::default();
    let d = lint_text("{\"a\": }", None, &cfg);
    assert_eq!(rules(&d), vec!["parse-error"]);
    let d = lint_text("title: x\n", None, &cfg);
    assert!(rules(&d).contains(&"spec-version"));
    let d = lint_text(
        "openapi: 4.0.0\ninfo: {title: t, version: '1'}\npaths: {}\n",
        None,
        &cfg,
    );
    assert!(show(&d).contains("unsupported OpenAPI version"));
}

// ------------------------------------------------------------- cycles --

#[test]
fn cyclic_refs_are_detected_without_hanging() {
    let spec = Spec::load(&fx("cyclic.yaml")).unwrap();
    let cycles = spec.ref_cycles();
    assert!(cycles.iter().any(|c| !c.alias), "recursive Node");
    assert!(cycles.iter().any(|c| c.alias), "A <-> B");
    let d = lint::lint(&spec, &LintConfig::default());
    assert!(rules(&d).contains(&"ref-alias-cycle"), "{}", show(&d));
    assert!(rules(&d).contains(&"circular-ref"));
    // example generation and docs must terminate on cycles too
    let files = docs::render(&spec, &DocsOptions::default());
    assert!(files[0].contents.contains("Node"));
}

// ------------------------------------------------------- confined refs --

#[test]
fn refs_outside_the_directory_and_urls_are_refused() {
    let path = fx("escape/spec/main.yaml");
    let spec = Spec::load(&path).unwrap();
    assert_eq!(
        spec.external_files().count(),
        0,
        "nothing outside was loaded"
    );
    let d = lint::lint(&spec, &LintConfig::default());
    let unresolved: Vec<&Diagnostic> = d.iter().filter(|d| d.rule == "unresolved-ref").collect();
    assert_eq!(unresolved.len(), 3, "{}", show(&d));
    assert!(
        unresolved
            .iter()
            .any(|d| d.message.contains("leaves the spec directory"))
    );
    assert!(
        unresolved
            .iter()
            .any(|d| d.message.contains("remote reference"))
    );
}

#[cfg(unix)]
#[test]
fn symlinks_cannot_escape() {
    let dir = tempfile::tempdir().unwrap();
    let spec_dir = dir.path().join("spec");
    std::fs::create_dir(&spec_dir).unwrap();
    std::fs::write(dir.path().join("secret.yaml"), "S:\n  type: string\n").unwrap();
    std::os::unix::fs::symlink(dir.path().join("secret.yaml"), spec_dir.join("link.yaml")).unwrap();
    std::fs::write(
        spec_dir.join("main.yaml"),
        "openapi: 3.0.3\ninfo: {title: t, version: '1'}\npaths:\n  /a:\n    get:\n      responses:\n        '200':\n          description: ok\n          content:\n            application/json:\n              schema:\n                $ref: 'link.yaml#/S'\n",
    )
    .unwrap();
    let spec = Spec::load(&spec_dir.join("main.yaml")).unwrap();
    assert_eq!(spec.external_files().count(), 0);
    let d = lint::lint(&spec, &LintConfig::default());
    assert!(d.iter().any(|d| d.rule == "unresolved-ref"), "{}", show(&d));
}

#[test]
fn relative_file_refs_resolve_inside_the_directory() {
    let spec = Spec::load(&fx("refs/main.yaml")).unwrap();
    let files: Vec<&str> = spec.external_files().collect();
    assert_eq!(files, vec!["schemas/owner.yaml", "schemas/pet.yaml"]);
    let r = spec.resolve("", "schemas/pet.yaml#/Pet").unwrap();
    assert_eq!(r.file, "schemas/pet.yaml");
    let owner = spec
        .resolve("schemas/pet.yaml", "owner.yaml#/Owner")
        .unwrap();
    assert_eq!(owner.file, "schemas/owner.yaml");
    let d = lint::lint(&spec, &LintConfig::default());
    let bad: Vec<_> = d.iter().filter(|d| d.rule == "unresolved-ref").collect();
    assert_eq!(bad.len(), 1, "{}", show(&d));
    assert_eq!(bad[0].line, 21);
}

// -------------------------------------------------------------- output --

#[test]
fn sarif_snapshot() {
    let path = "specs/small.yaml";
    let text = "openapi: 3.0.3\ninfo:\n  title: Small\n  version: '1'\npaths:\n  /things/{id}:\n    get:\n      summary: Get\n      responses:\n        '200':\n          description: ok\n";
    let d = lint_text(text, None, &LintConfig::default());
    let sarif = lint::render_sarif(path, &d);
    let v: serde_json::Value = serde_json::from_str(&sarif).unwrap();
    assert_eq!(v["version"], "2.1.0");
    assert!(v["runs"][0]["results"].as_array().unwrap().len() >= 3);
    let r0 = &v["runs"][0]["results"][0]["locations"][0]["physicalLocation"];
    assert_eq!(r0["artifactLocation"]["uri"], path);
    assert!(r0["region"]["startLine"].as_u64().unwrap() >= 1);
    snapshot("small.sarif.json", &sarif);
}

#[test]
fn human_and_json_output() {
    let d = lint_file("broken.yaml", &LintConfig::default());
    let human = lint::render_human("broken.yaml", &d);
    assert!(human.contains("broken.yaml:4:3  error"));
    let j = lint::render_json("broken.yaml", &d);
    assert_eq!(
        j["summary"]["errors"].as_u64().unwrap() as usize,
        d.iter().filter(|d| d.severity == Severity::Error).count()
    );
    let clean = lint::render_human("x.yaml", &[]);
    assert!(clean.contains("no problems"));
}

// ---------------------------------------------------------------- docs --

#[test]
fn docs_snapshot_petstore31() {
    let spec = Spec::load(&fx("petstore31.json")).unwrap();
    let files = docs::render(&spec, &DocsOptions::default());
    let html = &files[0].contents;
    assert!(html.contains("curl"), "snippets present");
    assert!(
        html.contains("requests.get") || html.contains("requests."),
        "python snippet"
    );
    assert!(html.contains("fetch("), "js snippet");
    assert!(
        !html.contains("src=\"http") && !html.contains("href=\"http"),
        "no external assets"
    );
    snapshot("petstore31.index.html", html);
}

#[test]
fn docs_escape_hostile_text() {
    let spec = Spec::load(&fx("hostile.yaml")).unwrap();
    let files = docs::render(&spec, &DocsOptions::default());
    let html = &files[0].contents;
    // Only the site's own inline <script> exists.
    assert_eq!(
        html.matches("<script").count(),
        1,
        "unescaped <script> leaked"
    );
    for needle in [
        "<img src=x",
        "<svg onload",
        "<iframe",
        "<b>bold</b>",
        "\"><script",
        "onerror=alert(1)>",
    ] {
        assert!(!html.contains(needle), "unescaped {needle:?}");
    }
    assert!(html.contains("&lt;script&gt;alert(&quot;title&quot;)&lt;/script&gt;"));
    assert!(html.contains("&lt;img src=x onerror=alert(2)&gt;"));
    assert!(html.contains("<code>&lt;b&gt;code&lt;/b&gt;</code>"));
}

#[test]
fn docs_site_is_written_and_collections_are_supported() {
    let dir = tempfile::tempdir().unwrap();
    let spec = docs::load_input(&fx("petstore30.yaml")).unwrap();
    let files = docs::render(&spec, &DocsOptions::default());
    docs::write_site(&files, &dir.path().join("site")).unwrap();
    assert!(dir.path().join("site/index.html").is_file());
    assert!(dir.path().join("site/openapi.json").is_file());
    let bad = [docs::SiteFile {
        path: "../x".into(),
        contents: String::new(),
    }];
    assert!(docs::write_site(&bad, dir.path()).is_err());
}

// -------------------------------------------------------------- editor --

#[test]
fn editor_diagnostics_point_at_lines() {
    let text = "openapi: 3.0.3\ninfo:\n  title: T\n";
    let d = editor::diagnostics_for_text(text, None, &LintConfig::default());
    assert!(
        d.iter()
            .any(|d| d.rule == "required-field" && d.pointer == "/info")
    );
    let d = editor::diagnostics_for_text("a: [1,\n", None, &LintConfig::default());
    assert_eq!(d[0].rule, "parse-error");
}

fn big_spec(target_bytes: usize) -> String {
    let mut s = String::from(
        "{\"openapi\":\"3.0.3\",\"info\":{\"title\":\"Big\",\"version\":\"1\",\"description\":\"d\",\"contact\":{\"name\":\"n\"}},\"servers\":[{\"url\":\"https://x.test\"}],\"tags\":[{\"name\":\"t\"}],\"paths\":{",
    );
    let mut i = 0;
    let mut schemas = String::new();
    while s.len() + schemas.len() < target_bytes {
        if i > 0 {
            s.push(',');
            schemas.push(',');
        }
        s.push_str(&format!(
            "\"/items{i}/{{id}}\":{{\"get\":{{\"tags\":[\"t\"],\"summary\":\"Get {i}\",\"description\":\"Get item {i}\",\"operationId\":\"getItem{i}\",\"parameters\":[{{\"name\":\"id\",\"in\":\"path\",\"required\":true,\"description\":\"id\",\"schema\":{{\"type\":\"string\"}}}}],\"responses\":{{\"200\":{{\"description\":\"ok\",\"content\":{{\"application/json\":{{\"schema\":{{\"$ref\":\"#/components/schemas/Item{i}\"}},\"example\":{{\"id\":\"a\",\"name\":\"b\",\"tags\":[\"x\",\"y\"]}}}}}}}}}}}}}}"
        ));
        schemas.push_str(&format!(
            "\"Item{i}\":{{\"type\":\"object\",\"required\":[\"id\"],\"properties\":{{\"id\":{{\"type\":\"string\"}},\"name\":{{\"type\":\"string\"}},\"tags\":{{\"type\":\"array\",\"items\":{{\"type\":\"string\"}}}}}}}}"
        ));
        i += 1;
    }
    s.push_str("},\"components\":{\"schemas\":{");
    s.push_str(&schemas);
    s.push_str("}}}");
    s
}

#[test]
fn editor_functions_are_fast_on_a_2mb_spec() {
    let text = big_spec(2 * 1024 * 1024);
    assert!(text.len() >= 2 * 1024 * 1024);
    let cfg = LintConfig::default();

    let t = Instant::now();
    let d = editor::diagnostics_for_text(&text, None, &cfg);
    let diag_ms = t.elapsed().as_millis();
    assert!(d.is_empty(), "{}", show(&d[..d.len().min(5)]));

    let t = Instant::now();
    let o = editor::outline(&text);
    let outline_ms = t.elapsed().as_millis();
    assert!(!o.is_empty());

    let t = Instant::now();
    let c = editor::completions(&text, 1, 40);
    let comp_ms = t.elapsed().as_millis();
    let _ = c;

    let t = Instant::now();
    let _ = editor::definition(&text, 1, 10, None);
    let def_ms = t.elapsed().as_millis();

    eprintln!(
        "2MB: diagnostics {diag_ms}ms, outline {outline_ms}ms, completions {comp_ms}ms, definition {def_ms}ms"
    );
    // Generous bounds for unoptimized test builds; release is several times faster.
    // Debug build on a shared, often busy machine: these bounds catch a pathological
    // (several-fold) regression, not normal noise. Real budgets live in the benches.
    assert!(diag_ms < 18_000, "diagnostics took {diag_ms}ms");
    assert!(outline_ms < 9_000, "outline took {outline_ms}ms");
    assert!(comp_ms < 6_000, "completions took {comp_ms}ms");
    assert!(def_ms < 6_000, "definition took {def_ms}ms");
}
