use std::path::{Path, PathBuf};
use std::process::Command;

use rigel_model::fs::{save_collection_meta, save_request};
use rigel_model::{Auth, CollectionMeta, Request, Scripts};
use rigel_vcs::github::{RepoFilter, Token, list_repos};
use rigel_vcs::{
    ChangeKind, CloneOpts, CollectionKind, PullOpts, PullResult, Repo, Strategy, VcsError, clone,
    discover, expand_repo_url,
};

fn have_git() -> bool {
    tool_present(Command::new("git").arg("--version").output().is_ok(), "git")
}

/// Whether `tool` can run (`found`). A missing tool fails the test when `RIGEL_REQUIRE_TOOLS`
/// names it (CI lists the tools its runners have); otherwise it prints a skip note that
/// `cargo test` shows, so a missing tool is never a silent pass (RIGEL-AUDIT-056).
fn tool_present(found: bool, tool: &str) -> bool {
    if found {
        return true;
    }
    let required = std::env::var("RIGEL_REQUIRE_TOOLS").unwrap_or_default();
    assert!(
        !required.split([' ', ',']).any(|t| t == tool),
        "{tool} is not installed, but RIGEL_REQUIRE_TOOLS lists it"
    );
    // Straight to the stderr handle: libtest hides `eprintln!` output of passing tests.
    use std::io::Write as _;
    let _ = writeln!(
        std::io::stderr(),
        "SKIPPED, not run: {tool} is not installed"
    );
    false
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn identity(dir: &Path) {
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

fn req(name: &str, method: &str, url: &str) -> Request {
    Request::new(name, method, url)
}

fn meta(name: &str) -> CollectionMeta {
    CollectionMeta {
        network: Default::default(),
        git: Default::default(),
        name: name.into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Scripts::default(),
    }
}

struct World {
    _tmp: tempfile::TempDir,
    origin: PathBuf,
    a: Repo,
    b: Repo,
}

/// Bare "GitHub" origin seeded with one collection `api/`, cloned twice.
fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.git");
    std::fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "--bare", "--initial-branch=main"]);
    let seed = tmp.path().join("seed");
    std::fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "--initial-branch=main"]);
    identity(&seed);
    // The repository root is the project; the collection sits below it (ADR 0030).
    rigel_model::project::create_project(&seed, "Team").unwrap();
    let api = seed.join("api");
    save_collection_meta(&api, &meta("Team API")).unwrap();
    save_request(
        &api.join("list.req.toml"),
        &req("List", "GET", "{{u}}/items"),
    )
    .unwrap();
    save_request(
        &api.join("get.req.toml"),
        &req("Get", "GET", "{{u}}/items/1"),
    )
    .unwrap();
    save_request(
        &api.join("del.req.toml"),
        &req("Del", "DELETE", "{{u}}/items/1"),
    )
    .unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-m", "seed"]);
    git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&seed, &["push", "-u", "origin", "main"]);
    let mk = |n: &str| {
        let r = clone(
            origin.to_str().unwrap(),
            &tmp.path().join(n),
            &CloneOpts::default(),
        )
        .unwrap();
        identity(r.root());
        r
    };
    let a = mk("a");
    let b = mk("b");
    World {
        _tmp: tmp,
        origin,
        a,
        b,
    }
}

#[test]
fn clone_discover_and_status_groups_by_collection() {
    if !have_git() {
        return;
    }
    let w = world();
    let found = discover(w.a.root()).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].kind, CollectionKind::Rigel);
    assert_eq!(found[0].path, "api");
    assert_eq!(found[0].name, "Team API");

    let api = w.a.root().join("api");
    save_request(&api.join("new.req.toml"), &req("New", "GET", "/n")).unwrap();
    std::fs::write(w.a.root().join("README.md"), "hi").unwrap();
    let st = w.a.status().unwrap();
    assert_eq!(st.branch.as_deref(), Some("main"));
    assert_eq!(st.upstream.as_deref(), Some("origin/main"));
    assert_eq!(st.collections.len(), 1);
    assert_eq!(st.collections[0].collection, "api");
    assert_eq!(st.collections[0].files[0].kind, ChangeKind::Untracked);
    assert_eq!(st.other.len(), 1);
    assert!(!st.is_clean());
}

#[test]
fn pull_reports_request_level_changes() {
    if !have_git() {
        return;
    }
    let w = world();
    let api = w.a.root().join("api");
    // modify, add, delete, rename
    save_request(
        &api.join("list.req.toml"),
        &req("List", "GET", "{{u}}/items?limit=5"),
    )
    .unwrap();
    save_request(
        &api.join("create.req.toml"),
        &req("Create", "POST", "{{u}}/items"),
    )
    .unwrap();
    std::fs::remove_file(api.join("del.req.toml")).unwrap();
    std::fs::rename(api.join("get.req.toml"), api.join("show.req.toml")).unwrap();
    w.a.commit("edit api", None).unwrap();
    let pr = w.a.push(false).unwrap();
    assert_eq!(pr.branch, "main");

    match w.b.pull(PullOpts::default()).unwrap() {
        PullResult::Updated {
            commits, changes, ..
        } => {
            assert_eq!(commits, 1);
            assert!(changes.warnings.is_empty(), "{:?}", changes.warnings);
            let c = &changes.collections[0];
            assert_eq!(c.collection, "api");
            assert_eq!(c.added.len(), 1);
            assert_eq!(c.added[0].path, "create.req.toml");
            assert_eq!(c.removed.len(), 1);
            assert_eq!(c.removed[0].path, "del.req.toml");
            assert_eq!(c.modified.len(), 1);
            assert_eq!(c.modified[0].fields, vec!["url"]);
            assert_eq!(c.renamed.len(), 1);
            assert_eq!(c.renamed[0].from, "get.req.toml");
            assert_eq!(c.renamed[0].to, "show.req.toml");
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert!(matches!(
        w.b.pull(PullOpts::default()).unwrap(),
        PullResult::UpToDate
    ));
}

#[test]
fn diverged_is_reported_and_integrate_works() {
    if !have_git() {
        return;
    }
    let w = world();
    let (pa, pb) = (w.a.root().join("api"), w.b.root().join("api"));
    save_request(&pa.join("a.req.toml"), &req("A", "GET", "/a")).unwrap();
    w.a.commit("a", None).unwrap();
    w.a.push(false).unwrap();
    save_request(&pb.join("b.req.toml"), &req("B", "GET", "/b")).unwrap();
    w.b.commit("b", None).unwrap();
    match w.b.pull(PullOpts::default()).unwrap() {
        PullResult::Diverged {
            ahead,
            behind,
            incoming,
        } => {
            assert_eq!((ahead, behind), (1, 1));
            assert_eq!(incoming.collections[0].added[0].path, "a.req.toml");
        }
        other => panic!("expected Diverged, got {other:?}"),
    }
    w.b.integrate(Strategy::Rebase).unwrap();
    assert!(pb.join("a.req.toml").exists() && pb.join("b.req.toml").exists());
    w.b.push(false).unwrap();
}

#[test]
fn dirty_tree_refused_and_autostash_restores() {
    if !have_git() {
        return;
    }
    let w = world();
    let (pa, pb) = (w.a.root().join("api"), w.b.root().join("api"));
    save_request(&pa.join("a.req.toml"), &req("A", "GET", "/a")).unwrap();
    w.a.commit("a", None).unwrap();
    w.a.push(false).unwrap();

    save_request(&pb.join("list.req.toml"), &req("List", "GET", "/local")).unwrap();
    match w.b.pull(PullOpts::default()) {
        Err(VcsError::Dirty(files)) => assert_eq!(files, vec!["api/list.req.toml"]),
        other => panic!("expected Dirty, got {other:?}"),
    }
    match w.b.pull(PullOpts { autostash: true }).unwrap() {
        PullResult::Updated {
            stashed,
            stash_conflict,
            ..
        } => {
            assert!(stashed && !stash_conflict);
        }
        other => panic!("expected Updated, got {other:?}"),
    }
    assert!(pb.join("a.req.toml").exists());
    let text = std::fs::read_to_string(pb.join("list.req.toml")).unwrap();
    assert!(text.contains("/local"));
}

#[test]
fn branch_push_returns_without_pr_url_for_plain_remote() {
    if !have_git() {
        return;
    }
    let w = world();
    w.a.create_branch("feature/x").unwrap();
    save_request(&w.a.root().join("api/x.req.toml"), &req("X", "GET", "/x")).unwrap();
    w.a.commit("x", None).unwrap();
    let r = w.a.push(true).unwrap();
    assert_eq!(r.branch, "feature/x");
    assert!(r.pull_request_url.is_none());
    assert_eq!(
        w.a.status().unwrap().upstream.as_deref(),
        Some("origin/feature/x")
    );
    w.a.checkout("main").unwrap();
    assert!(matches!(
        w.a.commit("nothing", None),
        Err(VcsError::NothingToCommit)
    ));
    assert!(w.origin.exists());
}

#[test]
fn option_injection_is_rejected() {
    if !have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("d");
    for url in ["--upload-pack=evil", "-c", "ext::sh -c touch% /tmp/pwned"] {
        let e = clone(url, &dest, &CloneOpts::default()).unwrap_err();
        assert!(matches!(e, VcsError::Invalid { .. }), "{url}: {e:?}");
    }
    let e = clone(
        "https://example.com/x.git",
        &dest,
        &CloneOpts {
            branch: Some("--evil".into()),
            depth: None,
        },
    )
    .unwrap_err();
    assert!(matches!(e, VcsError::Invalid { .. }));
    assert!(!dest.exists());
    let w = world();
    assert!(matches!(
        w.a.create_branch("-x"),
        Err(VcsError::Invalid { .. })
    ));
    assert!(matches!(
        w.a.checkout("a..b"),
        Err(VcsError::Invalid { .. })
    ));
}

#[test]
fn compare_accepts_revision_expressions() {
    if !have_git() {
        return;
    }
    let w = world();
    let api = w.a.root().join("api");
    save_request(
        &api.join("list.req.toml"),
        &req("List", "GET", "{{u}}/items?limit=5"),
    )
    .unwrap();
    w.a.commit("edit list", None).unwrap();
    for (old, new) in [
        ("HEAD~1", "HEAD"),
        ("HEAD^", "main"),
        ("main~1", "HEAD@{0}"),
    ] {
        let s = w.a.diff_revs(old, new).unwrap();
        assert!(s.warnings.is_empty(), "{old}..{new}: {:?}", s.warnings);
        assert_eq!(s.collections.len(), 1, "{old}..{new}");
        assert_eq!(s.collections[0].modified[0].fields, vec!["url"]);
    }
    for bad in ["-HEAD", "HEAD~1..HEAD", "HEAD:api/list.req.toml", "HEAD 1"] {
        assert!(
            matches!(w.a.diff_revs(bad, "HEAD"), Err(VcsError::Invalid { .. })),
            "{bad}"
        );
    }
    // Branch names stay strict.
    assert!(matches!(
        w.a.create_branch("HEAD~1"),
        Err(VcsError::Invalid { .. })
    ));
}

#[test]
fn discovery_finds_all_kinds_and_skips_ignored_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let w = |rel: &str, body: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    };
    w("rigel.toml", "name = \"Root\"\nformat = 1\n");
    w("svc/rigel.toml", "name = \"Svc\"\n");
    w(
        "exports/team.json",
        r#"{"info":{"name":"Pm One","schema":"https://schema.getpostman.com/json/collection/v2.1.0/collection.json"},"item":[]}"#,
    );
    w("exports/x.postman_collection.json", "{}");
    w("docs/openapi.yaml", "openapi: 3.0.0\n");
    w("docs/pets.yml", "# c\nswagger: \"2.0\"\n");
    w("docs/other.json", "{\"hello\": 1}");
    w(".git/rigel.toml", "name = \"no\"");
    w("node_modules/a/rigel.toml", "name = \"no\"");
    w("target/b/openapi.json", "{}");
    let found = discover(root).unwrap();
    let got: Vec<(CollectionKind, &str)> =
        found.iter().map(|f| (f.kind, f.path.as_str())).collect();
    assert_eq!(
        got,
        vec![
            (CollectionKind::Rigel, "."),
            (CollectionKind::OpenApi, "docs/openapi.yaml"),
            (CollectionKind::OpenApi, "docs/pets.yml"),
            (CollectionKind::Postman, "exports/team.json"),
            (CollectionKind::Postman, "exports/x.postman_collection.json"),
            (CollectionKind::Rigel, "svc"),
        ]
    );
    assert_eq!(found[3].name, "Pm One");
}

#[test]
fn shorthand_expansion() {
    assert_eq!(
        expand_repo_url("acme/api-tests"),
        "https://github.com/acme/api-tests.git"
    );
    assert_eq!(
        expand_repo_url("https://ghe.corp/a/b.git"),
        "https://ghe.corp/a/b.git"
    );
    assert_eq!(
        expand_repo_url("git@github.com:a/b.git"),
        "git@github.com:a/b.git"
    );
}

fn out(dir: &Path, args: &[&str]) -> String {
    let o = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(o.status.success(), "git {args:?}");
    String::from_utf8_lossy(&o.stdout).trim().to_owned()
}

#[test]
fn credentials_in_urls_are_rejected_and_never_echoed() {
    if !have_git() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    for url in [
        "https://user:s3cr3t@127.0.0.1:1/x",
        "https://s3cr3t@127.0.0.1:1/x",
        "https://user:pa/ss@127.0.0.1:1/x",
        "ssh://user:s3cr3t@127.0.0.1:1/x",
    ] {
        let e = clone(url, &tmp.path().join("d"), &CloneOpts::default()).unwrap_err();
        assert!(matches!(e, VcsError::Invalid { .. }), "{url}");
        assert!(!e.to_string().contains("s3cr3t"));
    }
    // ssh with a plain user is allowed (it fails later, for connection reasons).
    let e = clone(
        "ssh://git@127.0.0.1:1/x",
        &tmp.path().join("d"),
        &CloneOpts::default(),
    );
    assert!(!matches!(e, Err(VcsError::Invalid { .. })));
}

#[test]
fn fetch_errors_redact_remote_credentials() {
    if !have_git() {
        return;
    }
    let w = world();
    out(
        w.a.root(),
        &[
            "remote",
            "set-url",
            "origin",
            "http://user:s3cr3t@127.0.0.1:1/x.git",
        ],
    );
    let e = w.a.pull(PullOpts::default()).unwrap_err();
    assert!(!e.to_string().contains("s3cr3t"), "{e}");
}

#[test]
fn autostash_never_pops_a_users_own_stash() {
    if !have_git() {
        return;
    }
    let w = world();
    let pb = w.b.root().join("api");
    // The user's own, older stash.
    save_request(&pb.join("list.req.toml"), &req("List", "GET", "/mine")).unwrap();
    out(w.b.root(), &["stash", "push", "-m", "mine"]);
    // Untracked content inside a submodule shows as dirty to plain `status`,
    // yet `stash push` stashes nothing; the old stash must stay untouched.
    let sub = w.a.root().parent().unwrap().join("subsrc");
    std::fs::create_dir(&sub).unwrap();
    out(&sub, &["init", "--initial-branch=main"]);
    identity(&sub);
    std::fs::write(sub.join("f"), "x").unwrap();
    out(&sub, &["add", "-A"]);
    out(&sub, &["commit", "-m", "s"]);
    out(
        w.b.root(),
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            sub.to_str().unwrap(),
            "vendor",
        ],
    );
    w.b.commit("add submodule", None).unwrap();
    w.b.push(false).unwrap();
    std::fs::write(w.b.root().join("vendor/untracked.txt"), "u").unwrap();

    w.a.pull(PullOpts::default()).unwrap();
    save_request(&w.a.root().join("api/n.req.toml"), &req("N", "GET", "/n")).unwrap();
    w.a.commit("n", None).unwrap();
    w.a.push(false).unwrap();
    let before = out(w.b.root(), &["stash", "list"]);
    assert!(before.contains("mine"));
    match w.b.pull(PullOpts { autostash: true }).unwrap() {
        PullResult::Updated { stashed, .. } => assert!(!stashed),
        other => panic!("{other:?}"),
    }
    assert_eq!(out(w.b.root(), &["stash", "list"]), before);
    let text = std::fs::read_to_string(pb.join("list.req.toml")).unwrap();
    assert!(!text.contains("/mine"), "user's stash was applied");
}

#[test]
fn autostash_keeps_older_stashes_and_drops_its_own() {
    if !have_git() {
        return;
    }
    let w = world();
    let pb = w.b.root().join("api");
    save_request(&pb.join("get.req.toml"), &req("Get", "GET", "/old")).unwrap();
    out(w.b.root(), &["stash", "push", "-m", "mine"]);
    save_request(&w.a.root().join("api/n.req.toml"), &req("N", "GET", "/n")).unwrap();
    w.a.commit("n", None).unwrap();
    w.a.push(false).unwrap();
    save_request(&pb.join("list.req.toml"), &req("List", "GET", "/local")).unwrap();
    match w.b.pull(PullOpts { autostash: true }).unwrap() {
        PullResult::Updated {
            stashed,
            stash_conflict,
            ..
        } => assert!(stashed && !stash_conflict),
        other => panic!("{other:?}"),
    }
    let list = out(w.b.root(), &["stash", "list"]);
    assert_eq!(list.lines().count(), 1);
    assert!(list.contains("mine"));
}

#[test]
fn gitlinks_and_huge_blobs_cannot_corrupt_the_diff() {
    if !have_git() {
        return;
    }
    let w = world();
    let head = out(w.a.root(), &["rev-parse", "HEAD"]);
    // A gitlink masquerading as a request file, pointing at an in-repo commit.
    out(
        w.a.root(),
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},api/ghost.req.toml"),
        ],
    );
    out(w.a.root(), &["commit", "-m", "ghost"]);
    save_request(
        &w.a.root().join("api/real.req.toml"),
        &req("Real", "GET", "/r"),
    )
    .unwrap();
    std::fs::write(
        w.a.root().join("api/huge.req.toml"),
        "#".repeat(2 * 1024 * 1024),
    )
    .unwrap();
    w.a.commit("real + huge", None).unwrap();
    w.a.push(false).unwrap();
    match w.b.pull(PullOpts::default()).unwrap() {
        PullResult::Updated { changes, .. } => {
            let c = &changes.collections[0];
            let added: Vec<_> = c.added.iter().map(|r| r.path.as_str()).collect();
            assert_eq!(added, ["real.req.toml"]);
            assert!(
                changes.warnings.iter().any(|w| w.contains("larger")),
                "{:?}",
                changes.warnings
            );
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn push_is_not_confused_by_a_same_named_tag() {
    if !have_git() {
        return;
    }
    let w = world();
    out(w.a.root(), &["tag", "rel"]);
    w.a.create_branch("rel").unwrap();
    save_request(&w.a.root().join("api/t.req.toml"), &req("T", "GET", "/t")).unwrap();
    w.a.commit("t", None).unwrap();
    let r = w.a.push(true).unwrap();
    assert_eq!(r.branch, "rel");
    out(&w.origin, &["rev-parse", "--verify", "refs/heads/rel"]);
}

#[tokio::test]
async fn github_listing_paginates_and_supports_ghe_base_url() {
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let repo = |n: &str| {
        serde_json::json!({
            "full_name": format!("acme/{n}"),
            "clone_url": format!("https://ghe.corp/acme/{n}.git"),
            "private": true
        })
    };
    let next = format!(
        "<{}/api/v3/user/repos?per_page=100&page=2>; rel=\"next\", <{}/x>; rel=\"last\"",
        server.uri(),
        server.uri()
    );
    Mock::given(method("GET"))
        .and(path("/api/v3/user/repos"))
        .and(header("authorization", "Bearer tok"))
        .and(query_param("page", "2"))
        .respond_with(ResponseTemplate::new(200).set_body_json(vec![repo("two")]))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/user/repos"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("link", next.as_str())
                .set_body_json(vec![repo("one")]),
        )
        .mount(&server)
        .await;
    let base = format!("{}/api/v3", server.uri());
    let repos = list_repos(&Token::new("tok"), &base, &RepoFilter::default())
        .await
        .unwrap();
    let names: Vec<_> = repos.iter().map(|r| r.full_name.as_str()).collect();
    assert_eq!(names, ["acme/one", "acme/two"]);

    let filtered = list_repos(
        &Token::new("tok"),
        &base,
        &RepoFilter {
            org: None,
            query: Some("TWO".into()),
        },
    )
    .await
    .unwrap();
    assert_eq!(filtered.len(), 1);
}

#[tokio::test]
async fn github_org_listing_and_errors_hide_token() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/orgs/acme/repos"))
        .respond_with(ResponseTemplate::new(401).set_body_string("Bad credentials"))
        .mount(&server)
        .await;
    let err = list_repos(
        &Token::new("supersecret"),
        &server.uri(),
        &RepoFilter {
            org: Some("acme".into()),
            query: None,
        },
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("401"));
    assert!(!err.to_string().contains("supersecret"));
    assert_eq!(format!("{:?}", Token::new("supersecret")), "Token(***)");
    let bad = list_repos(
        &Token::new("t"),
        &server.uri(),
        &RepoFilter {
            org: Some("a/../b".into()),
            query: None,
        },
    )
    .await;
    assert!(matches!(bad, Err(VcsError::Invalid { .. })));
}
