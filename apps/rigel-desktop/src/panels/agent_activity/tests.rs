//! Unit tests for the Agent Activity panel model.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use rigel_mcp::audit::{AuditEntry, default_log_path};

use super::model::{
    AgentActivityModel, DecisionFilter, DecisionKind, classify_decision, decision_pill_label,
    format_entry_for_agent, is_error, relative_time,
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
        Some("users/list.toml"),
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
                Some(&format!("req-{i}.toml")),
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
        Some("orders/create.toml"),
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
                Some("users/get.toml"),
                "deny: blocked host",
                Some("host not allowed"),
            ),
            sample_entry(
                3_000,
                "claude-code",
                "s1",
                "run_request",
                Some("auth/login.toml"),
                "allow",
                Some("connection refused"),
            ),
            e4,
        ],
    );

    let mut model = AgentActivityModel::new(path);
    model.reload();
    assert_eq!(model.filtered_indices().len(), 4);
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

    // Decision filters.
    model.clear_filters();
    model.filter.decision = DecisionFilter::Denied;
    let denied = model.filtered_indices();
    assert_eq!(denied.len(), 1);
    assert_eq!(model.entries()[denied[0]].tool, "run_request");
    assert_eq!(
        model.entries()[denied[0]].request.as_deref(),
        Some("users/get.toml")
    );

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
    assert_eq!(errs.len(), 2);
    assert!(errs.iter().all(|&i| is_error(&model.entries()[i])));

    // Text query across tool, request, error, label, env.
    model.clear_filters();
    model.filter.query = "REFUSED".into();
    let q1 = model.filtered_indices();
    assert_eq!(q1.len(), 1);
    assert_eq!(
        model.entries()[q1[0]].request.as_deref(),
        Some("auth/login.toml")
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
                Some("a.toml"),
                "allow",
                Some("timeout"),
            ),
            sample_entry(
                3,
                "cursor",
                "s2",
                "run_request",
                Some("b.toml"),
                "deny: policy",
                Some("denied"),
            ),
            sample_entry(
                4,
                "cursor",
                "",
                "describe_request",
                Some("c.toml"),
                "confirm: approved",
                None,
            ),
            sample_entry(
                5,
                "antigravity",
                "s3",
                "create_item",
                Some("d.toml"),
                "allow; deny: agent write needs approval",
                Some("needs approval"),
            ),
        ],
    );

    let mut model = AgentActivityModel::new(path);
    model.reload();
    let s = model.summary();
    assert_eq!(s.total, 5);
    assert_eq!(s.denied, 2);
    assert_eq!(s.errors, 3);
    assert_eq!(s.sessions, 3); // empty session ignored
}

#[test]
fn decision_classification_handles_compound_decisions() {
    assert_eq!(classify_decision("allow"), DecisionKind::Allowed);
    assert_eq!(
        classify_decision("allow: agent writes (--allow-agent-writes)"),
        DecisionKind::Allowed
    );
    assert_eq!(
        classify_decision("deny: production blocked"),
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
    assert_eq!(decision_pill_label("allow"), "allow");
    assert_eq!(decision_pill_label("deny: nope"), "deny");
    assert_eq!(decision_pill_label("confirm: declined"), "confirm");
}

#[test]
fn format_entry_for_agent_produces_secret_safe_markdown() {
    let mut e = sample_entry(
        1_710_504_000_000,
        "claude-code",
        "sess-42",
        "run_request",
        Some("users/create.toml"),
        "deny: production requires approval",
        Some("Authorization: Bearer super_secret_token_99999 failed"),
    );
    e.status = Some(403);
    let md = format_entry_for_agent(&e);

    assert!(md.contains("### Rigel MCP Call: `run_request`"));
    assert!(md.contains("`claude-code` `1.4.0` (session `sess-42`)"));
    assert!(md.contains("- **Request:** `users/create.toml`"));
    assert!(md.contains("- **Environment:** `staging`"));
    assert!(md.contains("- **Decision:** `deny: production requires approval`"));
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
fn mtime_and_size_change_detection_skips_unchanged_polls() {
    let dir = tempfile::tempdir().unwrap();
    let path = default_log_path(dir.path());
    let mut model = AgentActivityModel::new(path.clone());

    // First refresh records missing-file stamp.
    assert!(model.refresh_if_changed());
    assert!(model.entries().is_empty());

    // Still missing -> zero-cost no-op.
    assert!(!model.refresh_if_changed());

    // File created with first entry -> detected.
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
    assert!(model.refresh_if_changed());
    assert_eq!(model.entries().len(), 1);

    // Unchanged file -> returns false without re-reading.
    assert!(!model.refresh_if_changed());

    // Second entry appended (size changes even within same mtime granularity) -> detected.
    append_entries(
        &path,
        &[sample_entry(
            2_000,
            "cursor",
            "s2",
            "run_request",
            Some("ping.toml"),
            "allow",
            None,
        )],
    );
    assert!(model.refresh_if_changed());
    assert_eq!(model.entries().len(), 2);
    assert_eq!(model.entries()[0].ts_ms, 2_000);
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
