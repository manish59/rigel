use std::path::{Path, PathBuf};
use std::process::Command;

use rigel_model::fs::{load_collection, save_collection_meta, save_environment, save_request};
use rigel_model::{
    Auth, CollectionMeta, Environment, GitSettings, PublishPolicy, Request, Scripts, Variable,
};
use rigel_vcs::github::Token;
use rigel_vcs::publish::{
    Decision, NewPullRequest, PublishMode, PublishRequest, base_protected, decide, execute,
    open_pull_request, prepare,
};
use rigel_vcs::{ChangeSummary, CloneOpts, CollectionChanges, Repo, RequestRef, VcsError, clone};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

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

fn git(dir: &Path, args: &[&str]) -> String {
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
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn identity(dir: &Path) {
    git(dir, &["config", "user.name", "Test"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
}

fn meta() -> CollectionMeta {
    CollectionMeta {
        network: Default::default(),
        name: "Team API".into(),
        format: 1,
        description: None,
        auth: Auth::None,
        scripts: Scripts::default(),
        git: GitSettings::default(),
    }
}

struct World {
    _tmp: tempfile::TempDir,
    origin: PathBuf,
    repo: Repo,
}

fn world() -> World {
    let tmp = tempfile::tempdir().unwrap();
    let origin = tmp.path().join("origin.git");
    std::fs::create_dir(&origin).unwrap();
    git(&origin, &["init", "--bare", "--initial-branch=main"]);
    let seed = tmp.path().join("seed");
    std::fs::create_dir(&seed).unwrap();
    git(&seed, &["init", "--initial-branch=main"]);
    identity(&seed);
    let api = seed.join("api");
    // The collection folder is its own project, so its environments sit beside it.
    rigel_model::project::create_project(&api, "Team API").unwrap();
    // No `.gitignore`: drafts and `.env` must be excluded even when git would show them.
    std::fs::remove_file(api.join(".gitignore")).unwrap();
    save_collection_meta(&api, &meta()).unwrap();
    save_request(
        &api.join("list.req.toml"),
        &Request::new("List users", "GET", "{{u}}/users"),
    )
    .unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-m", "seed"]);
    git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&seed, &["push", "-u", "origin", "main"]);
    let repo = clone(
        origin.to_str().unwrap(),
        &tmp.path().join("work"),
        &CloneOpts::default(),
    )
    .unwrap();
    identity(repo.root());
    World {
        _tmp: tmp,
        origin,
        repo,
    }
}

/// Add one request, modify another, and drop files that must never publish.
fn edit(w: &World) {
    let api = w.repo.root().join("api");
    save_request(
        &api.join("create.req.toml"),
        &Request::new("Create user", "POST", "{{u}}/users"),
    )
    .unwrap();
    save_request(
        &api.join("list.req.toml"),
        &Request::new("List users", "GET", "{{u}}/v2/users"),
    )
    .unwrap();
    std::fs::write(api.join(".env"), "TOKEN=abc").unwrap();
    std::fs::create_dir_all(api.join(".rigel/drafts")).unwrap();
    std::fs::write(api.join(".rigel/drafts/x.req.toml"), "name = 'draft'").unwrap();
}

#[test]
fn prepare_generates_message_and_excludes_drafts_and_secrets() {
    if !have_git() {
        return;
    }
    let w = world();
    edit(&w);
    // A hand-edited environment with a secret value must not be published.
    let env = Environment {
        color: Default::default(),
        name: "prod".into(),
        variables: vec![Variable {
            description: Default::default(),
            key: "api_key".into(),
            value: "hunter2".into(),
            secret: true,
            enabled: true,
        }],
        hosts: Default::default(),
    };
    let env_path = save_environment(&w.repo.root().join("api"), &env).unwrap();
    // save_environment blanks secrets, so write the value back by hand.
    let text = std::fs::read_to_string(&env_path).unwrap();
    assert!(text.contains("secret = true"), "{text}");
    std::fs::write(
        &env_path,
        text.replace("value = \"\"", "value = \"hunter2\""),
    )
    .unwrap();

    let plan = prepare(&w.repo, &PublishRequest::default()).unwrap();
    assert_eq!(
        plan.message,
        "Add POST Create user; update GET List users URL"
    );
    let files: Vec<String> = plan
        .files
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    assert!(
        files.contains(&"api/create.req.toml".to_string()),
        "{files:?}"
    );
    assert!(files.contains(&"api/list.req.toml".to_string()));
    assert!(
        !files
            .iter()
            .any(|f| f.contains(".env") || f.contains("drafts") || f.contains("environments"))
    );
    let ex: Vec<&str> = plan.excluded.iter().map(|e| e.path.as_str()).collect();
    assert!(ex.contains(&"api/.env"), "{ex:?}");
    assert!(ex.iter().any(|p| p.contains("drafts")), "{ex:?}");
    assert!(
        ex.iter().any(|p| p.starts_with("api/environments/")),
        "secret env must be excluded: {ex:?}"
    );
    assert_eq!(plan.base, "main");
    // Preparing must not stage anything.
    assert!(git(w.repo.root(), &["diff", "--cached", "--name-only"]).is_empty());
}

#[test]
fn only_drafts_means_nothing_to_publish() {
    if !have_git() {
        return;
    }
    let w = world();
    let api = w.repo.root().join("api");
    std::fs::create_dir_all(api.join(".rigel/drafts")).unwrap();
    std::fs::write(api.join(".rigel/drafts/x.req.toml"), "name = 'draft'").unwrap();
    assert!(matches!(
        prepare(&w.repo, &PublishRequest::default()),
        Err(VcsError::NothingToCommit)
    ));
}

#[test]
fn pr_mode_pushes_a_branch_and_leaves_base_alone() {
    if !have_git() {
        return;
    }
    let w = world();
    edit(&w);
    let plan = prepare(&w.repo, &PublishRequest::default()).unwrap();
    let out = execute(&w.repo, &plan, PublishMode::Pr, "Manish").unwrap();
    assert_eq!(out.mode, PublishMode::Pr);
    assert!(
        out.branch.starts_with("rigel/manish/add-post-create-user"),
        "{}",
        out.branch
    );
    let branches = git(&w.origin, &["branch", "--list"]);
    assert!(branches.contains(&out.branch), "{branches}");
    let main_files = git(&w.origin, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(!main_files.contains("create.req.toml"));
    let pr_files = git(&w.origin, &["ls-tree", "-r", "--name-only", &out.branch]);
    assert!(pr_files.contains("api/create.req.toml"));
    assert!(
        !pr_files.contains(".env") && !pr_files.contains("drafts"),
        "{pr_files}"
    );
}

#[test]
fn direct_mode_pushes_to_base() {
    if !have_git() {
        return;
    }
    let w = world();
    edit(&w);
    let plan = prepare(&w.repo, &PublishRequest::default()).unwrap();
    let out = execute(&w.repo, &plan, PublishMode::Direct, "m").unwrap();
    assert_eq!(out.branch, "main");
    assert!(!out.fell_back);
    let files = git(&w.origin, &["ls-tree", "-r", "--name-only", "main"]);
    assert!(files.contains("api/create.req.toml"));
    assert!(!files.contains(".env"));
    let log = git(&w.origin, &["log", "-1", "--format=%s", "main"]);
    assert_eq!(
        log.trim(),
        "Add POST Create user; update GET List users URL"
    );
}

#[test]
fn direct_on_wrong_branch_is_refused() {
    if !have_git() {
        return;
    }
    let w = world();
    edit(&w);
    git(w.repo.root(), &["switch", "-c", "feature"]);
    let plan = prepare(
        &w.repo,
        &PublishRequest {
            base: Some("main".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(matches!(
        execute(&w.repo, &plan, PublishMode::Direct, "m"),
        Err(VcsError::Invalid { .. })
    ));
}

#[cfg(unix)]
#[test]
fn rejected_direct_push_falls_back_to_a_branch() {
    use std::os::unix::fs::PermissionsExt;
    if !have_git() {
        return;
    }
    let w = world();
    let hook = w.origin.join("hooks/pre-receive");
    std::fs::write(
        &hook,
        "#!/bin/sh\nwhile read old new ref; do\n  if [ \"$ref\" = refs/heads/main ]; then\n    echo \"remote: error: GH006: Protected branch update failed for refs/heads/main.\" >&2\n    exit 1\n  fi\ndone\n",
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    edit(&w);
    let plan = prepare(&w.repo, &PublishRequest::default()).unwrap();
    let before = git(&w.origin, &["rev-parse", "main"]);
    let out = execute(&w.repo, &plan, PublishMode::Direct, "m").unwrap();
    assert!(out.fell_back);
    assert_eq!(out.mode, PublishMode::Pr);
    assert!(out.branch.starts_with("rigel/m/"), "{}", out.branch);
    // Remote main untouched, local main restored to the remote's commit.
    assert_eq!(git(&w.origin, &["rev-parse", "main"]), before);
    assert_eq!(git(w.repo.root(), &["rev-parse", "main"]), before);
    assert!(git(&w.origin, &["branch", "--list"]).contains(&out.branch));
}

#[test]
fn git_settings_round_trip_and_default_is_omitted() {
    let tmp = tempfile::tempdir().unwrap();
    rigel_model::project::create_project(tmp.path(), "Team API").unwrap();
    save_collection_meta(tmp.path(), &meta()).unwrap();
    let text = std::fs::read_to_string(tmp.path().join("rigel.toml")).unwrap();
    assert!(!text.contains("[git]"), "{text}");

    let mut m = meta();
    m.git = GitSettings {
        publish: PublishPolicy::Pr,
        base: Some("develop".into()),
    };
    save_collection_meta(tmp.path(), &m).unwrap();
    let text = std::fs::read_to_string(tmp.path().join("rigel.toml")).unwrap();
    assert!(
        text.contains("[git]") && text.contains("publish = \"pr\""),
        "{text}"
    );
    let back = load_collection(tmp.path()).unwrap();
    assert_eq!(back.meta.git, m.git);
    assert_eq!(GitSettings::default().publish, PublishPolicy::Ask);
}

#[tokio::test]
async fn protection_check_drives_the_policy() {
    let server = MockServer::start().await;
    for (branch, protected) in [("main", true), ("dev", false)] {
        Mock::given(method("GET"))
            .and(path(format!("/api/v3/repos/o/r/branches/{branch}")))
            .and(header("authorization", "Bearer tok"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"name": branch, "protected": protected})),
            )
            .mount(&server)
            .await;
    }
    let api = format!("{}/api/v3", server.uri());
    let tok = Token::new("tok");
    let main = base_protected(&tok, &api, "o", "r", "main").await.unwrap();
    let dev = base_protected(&tok, &api, "o", "r", "dev").await.unwrap();
    assert!(main && !dev);
    assert_eq!(
        decide(PublishPolicy::Direct, main),
        Decision::Pr { fallback: true }
    );
    assert_eq!(decide(PublishPolicy::Direct, dev), Decision::Direct);
    assert!(base_protected(&tok, &api, "o", "r", "--x").await.is_err());
    assert!(
        base_protected(&tok, &api, "o/../x", "r", "main")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn pull_request_body_carries_the_request_diff() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/repos/o/r/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(
            serde_json::json!({"html_url": "https://github.com/o/r/pull/7", "number": 7}),
        ))
        .mount(&server)
        .await;
    let summary = ChangeSummary {
        collections: vec![CollectionChanges {
            collection: "api".into(),
            added: vec![RequestRef {
                path: "c.req.toml".into(),
                name: "Create user".into(),
                method: "POST".into(),
            }],
            ..Default::default()
        }],
        warnings: vec![],
    };
    let pr = open_pull_request(
        &Token::new("tok"),
        &server.uri(),
        &NewPullRequest {
            owner: "o",
            repo: "r",
            head: "rigel/m/add",
            base: "main",
            title: "Add POST Create user",
            summary: &summary,
        },
    )
    .await
    .unwrap();
    assert_eq!(pr.number, 7);
    let reqs = server.received_requests().await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&reqs[0].body).unwrap();
    assert_eq!(body["head"], "rigel/m/add");
    assert_eq!(body["base"], "main");
    assert!(
        body["body"]
            .as_str()
            .unwrap()
            .contains("Added `POST` Create user")
    );
}
