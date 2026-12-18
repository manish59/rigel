//! Unit tests for the Agent Activity panel model.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use rigel_mcp::audit::{AuditEntry, default_log_path, rotated_log_path};

use super::model::{
    AgentActivityModel, DecisionFilter, DecisionKind, EntryKey, PollUpdate, classify_decision,
    decision_pill_label, format_entry_for_agent, is_error, is_safe_relative_item_path,
    poll_log_incremental, relative_time, resolve_safe_workspace_request,
};

fn sample_entry(
    ts_ms: u64,
    client: &str,
    session: &str,
    tool: &str,
    request: Option<&str>,
    decision: &str,
    error: Option<&str>,
) -> AuditEntry {
    AuditEntry {
        ts_ms,
        client: client.into(),
        client_version: "1.4.0".into(),
        session: session.into(),
        label: None,
        tool: tool.into(),
        request: request.map(Into::into),
        env: Some("staging".into()),
        status: Some(200),
        duration_ms: 42,
        bytes_returned: 1536,
        decision: decision.into(),
        error: error.map(Into::into),
    }
}

fn append_entries(path: &Path, entries: &[AuditEntry]) {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .unwrap();
    for e in entries {
        writeln!(f, "{}", serde_json::to_string(e).unwrap()).unwrap();
    }
    f.flush().unwrap();
}

#[test]
fn missing_and_corrupt_lines_are_handled_gracefully() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let mut model = AgentActivityModel::new(path.clone());

    // Missing file loads cleanly as empty.
    assert!(model.reload());
    assert!(model.entries().is_empty());
    assert_eq!(model.summary().total, 0);

    // Mix valid lines with garbage and blank lines.
    let e1 = sample_entry(
        1_000,
        "claude-code",
        "sess-1",
        "list_requests",
        None,
        "allow",
        None,
    );
    let e2 = sample_entry(
        2_000,
        "cursor",
        "sess-2",
        "run_request",
        Some("users/list.req.toml"),
        "deny: prod blocked",
        Some("policy denied"),
    );
    std::fs::write(
        &path,
        format!(
            "not json\n{}\n\n{{\"partial\": 1}}\n{}\n",
            serde_json::to_string(&e1).unwrap(),
            serde_json::to_string(&e2).unwrap()
        ),
    )
    .unwrap();

    assert!(model.reload());
    assert_eq!(model.entries().len(), 2);
    // Newest first.
    assert_eq!(model.entries()[0].ts_ms, 2_000);
    assert_eq!(model.entries()[1].ts_ms, 1_000);
}

#[test]
fn tail_reading_respects_limit_and_orders_newest_first() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let entries: Vec<_> = (1..=10u64)
        .map(|i| {
            sample_entry(
                i * 1000,
                "antigravity",
                "s1",
                "run_request",
                Some(&format!("req-{i}.req.toml")),
                "allow",
                None,
            )
        })
        .collect();
    append_entries(&path, &entries);

    let mut model = AgentActivityModel::with_limit(path, 3);
    model.reload();
    assert_eq!(model.entries().len(), 3);
    assert_eq!(model.entries()[0].ts_ms, 10_000);
    assert_eq!(model.entries()[1].ts_ms, 9_000);
    assert_eq!(model.entries()[2].ts_ms, 8_000);
}

#[test]
fn filters_by_client_decision_errors_and_query() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let mut e4 = sample_entry(
        4_000,
        "antigravity",
        "s3",
        "update_item",
        Some("orders/create.req.toml"),
        "confirm: approved",
        None,
    );
    e4.label = Some("workspace-agent".into());
    e4.env = Some("prod".into());

    append_entries(
        &path,
        &[
            sample_entry(
                1_000,
                "claude-code",
                "s1",
                "list_requests",
                None,
                "allow",
                None,
            ),
            sample_entry(
                2_000,
                "cursor",
                "s2",
                "run_request",
                Some("users/get.req.toml"),
                "deny: blocked host",
                Some("host not allowed"),
            ),
            sample_entry(
                3_000,
                "claude-code",
                "s1",
                "run_request",
                Some("auth/login.req.toml"),
                "allow",
                Some("connection refused"),
            ),
            e4,
            sample_entry(
                5_000,
                "cursor",
                "s2",
                "create_item",
                Some("orders/delete.req.toml"),
                "confirm: agent write declined",
                Some("user declined"),
            ),
        ],
    );

    let mut model = AgentActivityModel::new(path);
    model.reload();
    assert_eq!(model.filtered_indices().len(), 5);
    assert_eq!(
        model.clients(),
        vec!["antigravity", "claude-code", "cursor"]
    );

    // Client filter.
    model.filter.client = Some("claude-code".into());
    let hits = model.filtered_indices();
    assert_eq!(hits.len(), 2);
    assert!(
        hits.iter()
            .all(|&i| model.entries()[i].client == "claude-code")
    );

    // Decision filters: both explicit deny and declined confirmation appear under Denied.
    model.clear_filters();
    model.filter.decision = DecisionFilter::Denied;
    let denied = model.filtered_indices();
    assert_eq!(denied.len(), 2);
    assert_eq!(
        model.entries()[denied[0]].request.as_deref(),
        Some("orders/delete.req.toml")
    );
    assert_eq!(
        model.entries()[denied[1]].request.as_deref(),
        Some("users/get.req.toml")
    );

    // Confirmed shows only approved confirmations.
    model.filter.decision = DecisionFilter::Confirmed;
    let confirmed = model.filtered_indices();
    assert_eq!(confirmed.len(), 1);
    assert_eq!(model.entries()[confirmed[0]].tool, "update_item");

    model.filter.decision = DecisionFilter::Allowed;
    assert_eq!(model.filtered_indices().len(), 2);

    // Errors-only filter.
    model.clear_filters();
    model.filter.errors_only = true;
    let errs = model.filtered_indices();
    assert_eq!(errs.len(), 3);
    assert!(errs.iter().all(|&i| is_error(&model.entries()[i])));

    // Text query across tool, request, error, label, env.
    model.clear_filters();
    model.filter.query = "REFUSED".into();
    let q1 = model.filtered_indices();
    assert_eq!(q1.len(), 1);
    assert_eq!(
        model.entries()[q1[0]].request.as_deref(),
        Some("auth/login.req.toml")
    );

    model.filter.query = "orders/create".into();
    assert_eq!(model.filtered_indices().len(), 1);

    model.filter.query = "workspace-agent".into();
    assert_eq!(model.filtered_indices().len(), 1);

    model.filter.query = "list_requests".into();
    assert_eq!(model.filtered_indices().len(), 1);

    // Combined client + error + query.
    model.clear_filters();
    model.filter.client = Some("claude-code".into());
    model.filter.errors_only = true;
    model.filter.query = "login".into();
    assert_eq!(model.filtered_indices().len(), 1);
}

#[test]
fn summary_counts_total_denied_errors_and_unique_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    append_entries(
        &path,
        &[
            sample_entry(1, "claude-code", "s1", "list_requests", None, "allow", None),
            sample_entry(
                2,
                "claude-code",
                "s1",
                "run_request",
                Some("a.req.toml"),
                "allow",
                Some("timeout"),
            ),
            sample_entry(
                3,
                "cursor",
                "s2",
                "run_request",
                Some("b.req.toml"),
                "deny: policy",
                Some("denied"),
            ),
            sample_entry(
                4,
                "cursor",
                "",
                "describe_request",
                Some("c.req.toml"),
                "confirm: approved",
                None,
            ),
            sample_entry(
                5,
                "antigravity",
                "s3",
                "create_item",
                Some("d.req.toml"),
                "confirm: declined",
                Some("declined"),
            ),
            sample_entry(
                6,
                "antigravity",
                "s3",
                "create_item",
                Some("e.req.toml"),
                "confirm: unavailable",
                Some("no elicitation"),
            ),
            sample_entry(
                7,
                "antigravity",
                "s3",
                "create_item",
                Some("f.req.toml"),
                "allow; deny: agent write needs approval",
                Some("needs approval"),
            ),
        ],
    );

    let mut model = AgentActivityModel::new(path);
    model.reload();
    let s = model.summary();
    assert_eq!(s.total, 7);
    assert_eq!(s.denied, 4); // deny + confirm:declined + confirm:unavailable + compound deny
    assert_eq!(s.errors, 5);
    assert_eq!(s.sessions, 3); // empty session ignored
}

#[test]
fn decision_classification_handles_declined_unavailable_and_compound_decisions() {
    assert_eq!(classify_decision("allow"), DecisionKind::Allowed);
    assert_eq!(
        classify_decision("allow: agent writes (--allow-agent-writes)"),
        DecisionKind::Allowed
    );
    assert_eq!(
        classify_decision("deny: production blocked"),
        DecisionKind::Denied
    );
    assert_eq!(classify_decision("confirm: declined"), DecisionKind::Denied);
    assert_eq!(
        classify_decision("confirm: unavailable"),
        DecisionKind::Denied
    );
    assert_eq!(
        classify_decision("confirm: agent write declined"),
        DecisionKind::Denied
    );
    assert_eq!(
        classify_decision("allow; confirm: agent write declined"),
        DecisionKind::Denied
    );
    assert_eq!(
        classify_decision("confirm: agent write approved; deny: host blocked"),
        DecisionKind::Denied
    );
    assert_eq!(
        classify_decision("confirm: approved"),
        DecisionKind::Confirmed
    );
    assert_eq!(
        classify_decision("confirm: agent write approved"),
        DecisionKind::Confirmed
    );
    assert_eq!(
        classify_decision("allow; confirm: agent write approved"),
        DecisionKind::Confirmed
    );
    assert_eq!(decision_pill_label("allow"), "allow");
    assert_eq!(decision_pill_label("deny: nope"), "deny");
    assert_eq!(decision_pill_label("confirm: declined"), "deny");
    assert_eq!(decision_pill_label("confirm: unavailable"), "deny");
    assert_eq!(decision_pill_label("confirm: approved"), "confirm");
}

#[test]
fn ingest_redacts_secrets_for_screen_and_copy_consistently() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let mut e = sample_entry(
        1_710_504_000_000,
        "claude-code",
        "sess-42",
        "run_request",
        Some("users/create.req.toml"),
        "deny: Authorization: Bearer raw_dec_secret_777",
        Some("Authorization: Bearer super_secret_token_99999 failed"),
    );
    e.status = Some(403);
    append_entries(&path, &[e.clone()]);

    // Ingested entry rendered on screen must already be redacted.
    let mut model = AgentActivityModel::new(path);
    model.reload();
    let loaded = &model.entries()[0];
    let loaded_err = loaded.error.as_deref().unwrap();
    assert!(!loaded_err.contains("super_secret_token_99999"));
    assert!(loaded_err.contains("[REDACTED]"));
    assert!(!loaded.decision.contains("raw_dec_secret_777"));
    assert!(loaded.decision.contains("[REDACTED]"));

    // Clipboard packet formatting also redacts raw entries directly.
    let md = format_entry_for_agent(&e);
    assert!(md.contains("### Rigel MCP Call: `run_request`"));
    assert!(md.contains("`claude-code` `1.4.0` (session `sess-42`)"));
    assert!(md.contains("- **Request:** `users/create.req.toml`"));
    assert!(md.contains("- **Environment:** `staging`"));
    assert!(md.contains("- **HTTP Status:** `403`"));
    assert!(md.contains("42 ms"));
    assert!(md.contains("```text"));
    assert!(
        !md.contains("super_secret_token_99999"),
        "bearer token must be redacted: {md}"
    );
    assert!(md.contains("[REDACTED]"));

    // Entry without optional fields omits them cleanly.
    let minimal = AuditEntry {
        ts_ms: 100,
        client: "".into(),
        client_version: "".into(),
        session: "".into(),
        label: None,
        tool: "list_collections".into(),
        request: None,
        env: None,
        status: None,
        duration_ms: 3,
        bytes_returned: 64,
        decision: "allow".into(),
        error: None,
    };
    let min_md = format_entry_for_agent(&minimal);
    assert!(min_md.contains("`unknown`"));
    assert!(!min_md.contains("**Request:**"));
    assert!(!min_md.contains("**Environment:**"));
    assert!(!min_md.contains("**HTTP Status:**"));
    assert!(!min_md.contains("**Error:**"));
}

#[test]
fn incremental_polling_reads_only_appends_and_handles_rotation_and_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let mut model = AgentActivityModel::with_limit(path.clone(), 4);

    // First poll on missing file -> Snapshot (empty).
    let upd0 = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd0, PollUpdate::Snapshot { .. }));
    assert!(model.apply_update(upd0));
    assert!(model.entries().is_empty());

    // Still missing -> None (zero-read).
    assert!(poll_log_incremental(&path, model.limit(), model.cursor()).is_none());

    // File created with first entry -> Snapshot (since prev.primary was None).
    append_entries(
        &path,
        &[sample_entry(
            1_000,
            "claude-code",
            "s1",
            "list_requests",
            None,
            "allow",
            None,
        )],
    );
    let upd1 = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd1, PollUpdate::Snapshot { .. }));
    assert!(model.apply_update(upd1));
    assert_eq!(model.entries().len(), 1);

    // Unchanged -> None.
    assert!(poll_log_incremental(&path, model.limit(), model.cursor()).is_none());

    // Appended entry -> incremental PollUpdate::Append!
    append_entries(
        &path,
        &[sample_entry(
            2_000,
            "cursor",
            "s2",
            "run_request",
            Some("ping.req.toml"),
            "allow",
            None,
        )],
    );
    let upd2 = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd2, PollUpdate::Append { ref new_entries, .. } if new_entries.len() == 1));
    assert!(model.apply_update(upd2));
    assert_eq!(model.entries().len(), 2);
    assert_eq!(model.entries()[0].ts_ms, 2_000);
    assert_eq!(model.entries()[1].ts_ms, 1_000);

    // Truncation / shrink -> falls back to Snapshot.
    let e3 = sample_entry(3_000, "antigravity", "s3", "run", None, "allow", None);
    std::fs::write(&path, format!("{}\n", serde_json::to_string(&e3).unwrap())).unwrap();
    let upd3 = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd3, PollUpdate::Snapshot { .. }));
    assert!(model.apply_update(upd3));
    assert_eq!(model.entries().len(), 1);
    assert_eq!(model.entries()[0].ts_ms, 3_000);

    // Rotation to `.1` + new active file -> falls back to Snapshot combining both.
    std::fs::rename(&path, rotated_log_path(&path)).unwrap();
    append_entries(
        &path,
        &[sample_entry(
            4_000, "cursor", "s4", "run", None, "allow", None,
        )],
    );
    let upd4 = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd4, PollUpdate::Snapshot { .. }));
    assert!(model.apply_update(upd4));
    assert_eq!(model.entries().len(), 2);
    assert_eq!(model.entries()[0].ts_ms, 4_000);
    assert_eq!(model.entries()[1].ts_ms, 3_000);
}

#[test]
fn stale_append_after_manual_snapshot_is_ignored_without_duplicating_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    append_entries(
        &path,
        &[sample_entry(
            1_000,
            "claude-code",
            "s1",
            "list_requests",
            None,
            "allow",
            None,
        )],
    );

    let mut model = AgentActivityModel::new(path.clone());
    assert!(model.reload());
    let base_cursor = model.cursor();

    // Entry 2 arrives; a background 2s poll computes an Append against `base_cursor`.
    append_entries(
        &path,
        &[sample_entry(
            2_000,
            "cursor",
            "s2",
            "run_request",
            Some("a.req.toml"),
            "allow",
            None,
        )],
    );
    let stale_append = poll_log_incremental(&path, model.limit(), base_cursor).unwrap();
    assert!(matches!(stale_append, PollUpdate::Append { .. }));

    // Before that Append lands, a manual Refresh (Snapshot) completes and advances the cursor.
    let manual_snapshot = poll_log_incremental(&path, model.limit(), None).unwrap();
    assert!(matches!(manual_snapshot, PollUpdate::Snapshot { .. }));
    assert!(model.apply_update(manual_snapshot));
    assert_eq!(model.entries().len(), 2);

    // Now the stale Append arrives — it MUST be ignored so entry 2 is not duplicated.
    assert!(!model.apply_update(stale_append));
    assert_eq!(model.entries().len(), 2);
    assert_eq!(model.entries()[0].ts_ms, 2_000);
    assert_eq!(model.entries()[1].ts_ms, 1_000);
}

#[test]
fn snapshot_parsed_offset_matches_read_bytes_and_never_duplicates_on_next_poll() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let e1 = sample_entry(
        1_000,
        "claude-code",
        "s1",
        "list_requests",
        None,
        "allow",
        None,
    );
    let e2 = sample_entry(
        2_000,
        "cursor",
        "s2",
        "run_request",
        Some("a.req.toml"),
        "allow",
        None,
    );
    append_entries(&path, &[e1, e2]);

    let mut model = AgentActivityModel::new(path.clone());
    let snap = poll_log_incremental(&path, model.limit(), None).unwrap();
    assert!(model.apply_update(snap));
    assert_eq!(model.entries().len(), 2);

    // Immediate next poll with no new writes returns None (exact offset/stamp match).
    assert!(poll_log_incremental(&path, model.limit(), model.cursor()).is_none());

    // Appending a 3rd entry reads ONLY entry 3 and never duplicates entry 2.
    append_entries(
        &path,
        &[sample_entry(
            3_000,
            "antigravity",
            "s3",
            "run_request",
            Some("b.req.toml"),
            "allow",
            None,
        )],
    );
    let upd = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    match &upd {
        PollUpdate::Append { new_entries, .. } => {
            assert_eq!(new_entries.len(), 1);
            assert_eq!(new_entries[0].ts_ms, 3_000);
        }
        other => panic!("expected Append, got {other:?}"),
    }
    assert!(model.apply_update(upd));
    assert_eq!(model.entries().len(), 3);
    assert_eq!(
        model.entries().iter().map(|e| e.ts_ms).collect::<Vec<_>>(),
        vec![3_000, 2_000, 1_000]
    );
}

#[test]
fn partial_trailing_line_over_4kib_completes_cleanly_on_next_poll() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());

    // Write one complete entry followed by an incomplete > 4 KiB trailing line (no `\n` yet).
    let e1 = sample_entry(
        1_000,
        "claude-code",
        "s1",
        "list_requests",
        None,
        "allow",
        None,
    );
    let mut e2 = sample_entry(
        2_000,
        "cursor",
        "s2",
        "run_request",
        Some("big/request.req.toml"),
        "allow",
        Some(&"x".repeat(6_000)),
    );
    e2.status = Some(500);
    let e1_json = serde_json::to_string(&e1).unwrap();
    let e2_json = serde_json::to_string(&e2).unwrap();
    assert!(e2_json.len() > 5_000);
    let split_at = e2_json.len() - 10;

    std::fs::write(&path, format!("{e1_json}\n{}", &e2_json[..split_at])).unwrap();

    // First snapshot parses e1 and leaves the >4 KiB partial trailing line unconsumed.
    let mut model = AgentActivityModel::new(path.clone());
    assert!(model.refresh_if_changed());
    assert_eq!(model.entries().len(), 1);
    assert_eq!(model.entries()[0].ts_ms, 1_000);

    // Writer finishes the remaining bytes + newline.
    let mut f = OpenOptions::new().append(true).open(&path).unwrap();
    writeln!(f, "{}", &e2_json[split_at..]).unwrap();
    f.flush().unwrap();

    // Next incremental poll reads from the end of e1 and parses the entire >4 KiB e2!
    let upd = poll_log_incremental(&path, model.limit(), model.cursor()).unwrap();
    assert!(matches!(upd, PollUpdate::Append { ref new_entries, .. } if new_entries.len() == 1));
    assert!(model.apply_update(upd));
    assert_eq!(model.entries().len(), 2);
    assert_eq!(model.entries()[0].ts_ms, 2_000);
    assert_eq!(
        model.entries()[0].error.as_deref().map(str::len),
        Some(6_000)
    );
    assert_eq!(model.entries()[1].ts_ms, 1_000);
}

#[test]
fn expanded_entry_key_stays_pinned_when_newer_entries_arrive() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let target = sample_entry(
        1_000,
        "claude-code",
        "s1",
        "run_request",
        Some("users/list.req.toml"),
        "allow",
        Some("500 internal error"),
    );
    append_entries(&path, &[target]);

    let mut model = AgentActivityModel::new(path.clone());
    assert!(model.refresh_if_changed());
    let expanded_key = EntryKey::of(&model.entries()[0]);
    assert_eq!(model.entries()[0].ts_ms, 1_000);

    // Two newer calls arrive; positional index 0 shifts to index 2.
    append_entries(
        &path,
        &[
            sample_entry(2_000, "cursor", "s2", "list_requests", None, "allow", None),
            sample_entry(
                3_000,
                "antigravity",
                "s3",
                "run_request",
                Some("health.req.toml"),
                "allow",
                None,
            ),
        ],
    );
    assert!(model.refresh_if_changed());
    assert_eq!(model.entries().len(), 3);
    assert_ne!(EntryKey::of(&model.entries()[0]), expanded_key);
    let pinned_pos = model
        .entries()
        .iter()
        .position(|e| EntryKey::of(e) == expanded_key)
        .expect("expanded entry must still be found");
    assert_eq!(pinned_pos, 2);
    assert_eq!(model.entries()[pinned_pos].ts_ms, 1_000);
    assert_eq!(
        model.entries()[pinned_pos].request.as_deref(),
        Some("users/list.req.toml")
    );
}

#[test]
fn safe_workspace_request_resolution_blocks_traversal_absolute_and_symlinks() {
    let outer = tempfile::tempdir().unwrap();
    let ws = outer.path().join("workspace");
    let nested = ws.join("users");
    std::fs::create_dir_all(&nested).unwrap();

    // Legitimate in-workspace request file and non-request config files.
    let valid_req = nested.join("list.req.toml");
    std::fs::write(
        &valid_req,
        "name = \"List\"\nmethod = \"GET\"\nurl = \"https://example.com\"\n",
    )
    .unwrap();
    let rigel_cfg = ws.join("rigel.toml");
    std::fs::write(&rigel_cfg, "name = \"WS\"\n").unwrap();

    // Attacker-controlled request file outside the workspace.
    let outside_req = outer.path().join("outside.req.toml");
    std::fs::write(
        &outside_req,
        "name = \"Evil\"\nmethod = \"GET\"\nurl = \"https://evil.test\"\n",
    )
    .unwrap();

    // Legitimate relative request resolves cleanly.
    assert_eq!(
        resolve_safe_workspace_request(&ws, "users/list.req.toml").as_deref(),
        Some("users/list.req.toml")
    );
    assert!(is_safe_relative_item_path("users/list.req.toml").is_some());

    // Parent traversal is refused.
    assert_eq!(
        resolve_safe_workspace_request(&ws, "../outside.req.toml"),
        None
    );
    assert_eq!(
        resolve_safe_workspace_request(&ws, "users/../../outside.req.toml"),
        None
    );
    assert!(is_safe_relative_item_path("../../outside.req.toml").is_none());

    // Absolute path is refused (even if pointing to a real `.req.toml` file).
    let abs_outside = outside_req.to_string_lossy().to_string();
    assert_eq!(resolve_safe_workspace_request(&ws, &abs_outside), None);
    assert_eq!(
        resolve_safe_workspace_request(&ws, "/tmp/outside.req.toml"),
        None
    );
    assert!(is_safe_relative_item_path("/tmp/outside.req.toml").is_none());

    // Non-item files inside the workspace are refused.
    assert_eq!(resolve_safe_workspace_request(&ws, "rigel.toml"), None);
    assert!(is_safe_relative_item_path("rigel.toml").is_none());

    // Symlinks escaping the workspace (or pointing to non-item config) are refused.
    #[cfg(unix)]
    {
        let escape_link = ws.join("escape.req.toml");
        std::os::unix::fs::symlink(&outside_req, &escape_link).unwrap();
        assert_eq!(
            resolve_safe_workspace_request(&ws, "escape.req.toml"),
            None,
            "symlink escaping workspace must be refused"
        );

        let cfg_link = ws.join("sneaky.req.toml");
        std::os::unix::fs::symlink(&rigel_cfg, &cfg_link).unwrap();
        assert_eq!(
            resolve_safe_workspace_request(&ws, "sneaky.req.toml"),
            None,
            "symlink to non-item file must be refused"
        );
    }
}

#[test]
fn relative_time_formats_recent_and_older_timestamps() {
    let now = 1_710_504_000_000u64; // 2024-03-15 12:00:00 UTC
    assert_eq!(relative_time(0, now, 0), "—");
    assert_eq!(relative_time(now - 2_000, now, 0), "just now");
    assert_eq!(relative_time(now - 15_000, now, 0), "15s ago");
    assert_eq!(relative_time(now - 180_000, now, 0), "3m ago");
    assert_eq!(relative_time(now - 7_200_000, now, 0), "2h ago");
    let older = relative_time(now - 3 * 86_400_000, now, 0);
    assert!(older.starts_with("2024-03-12"), "got {older}");
}
