# Defect register

Source of truth for the `defects = N` counts in `docs/features.toml`. The catalog stores counts
only; this file holds the list. It was rebuilt on 2026-12-03 from the independent Opus review
reports of 2026-12-02 (desktop, MCP, net/realtime/gRPC, script/import/codegen, server, server S1),
the "Bugs found by" sections of `docs/tasks/wave8.md`, the git history, and a fresh re-check of
each item against current code.

Severity: H high, M medium, L low. Status: `fixed` (code fixed and a test proves it), `fixed-now`
(fixed by this lane), `open` (counts toward `defects`), `accepted` (documented design limit, not
counted).

Most of the 29 counts in the catalog were stale: later lanes had fixed the findings without
lowering the number. The server rows were re-verified by running the whole `rigel-server` suite
against real Postgres (`RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server`, 83 unit + 134 integration
tests, all green).

## Open defects (what the catalog counts)

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-SRV-01 | srv.core | `deploy/Dockerfile` and `docker-compose.yml` reference base images by tag, not digest (digests cannot be resolved offline; documented in the compose file) | L | open | | none (deploy metadata) |
| D-AUD-01 | ent.audit | The audit hash chain is unkeyed: an attacker with write access to Postgres can rebuild it. Mitigated by the least-privilege `rigel_app` role (INSERT/SELECT only), external anchoring and `rigel audit verify --anchor`; an HMAC key held outside the DB is not built (`docs/server.md`) | L | open | | none |
| D-OBS-01 | ai.observe | Agent calls are recorded, audit-logged and diffable in the CLI, but there is no GUI replay/diff view (AI/MCP work is paused by the owner) | M | open (paused) | | none |
| D-REQ-01 | gui.request-editor | Body summary stats every multipart/binary file on the UI thread each frame (`file_size_label`, `widgets/file_pick.rs`); a slow or network drive stalls rendering | L | open | | none |
| D-RSP-01 | gui.response-viewer | "Copy all" clones the whole document on the UI thread (50 MB response: a visible stall), and `line_cols`/`col_to_byte` are O(line) per frame on long non-ASCII lines (`json.rs:145-165`, `panels/response/viewer.rs:89`) | L | open | | none |

## Full register

### gui.shell (7 in catalog, now 0)

Review: `desktop.md` part A (A1-A14) and part B (B1-B9).

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-SHELL-A1 | gui.shell | `short_method` sliced bytes: non-ASCII method panicked the sidebar | H | fixed | 6d08103 | `model::tests::short_method_handles_non_ascii` |
| D-SHELL-A2 | gui.shell | `prettify` indent quadratic in nesting depth (OOM on 200 KB) | H | fixed | 6d08103 | `json::tests::deep_nesting_is_bounded` |
| D-SHELL-A3 | gui.shell | `rename_folder`/`reorder` replaced a malformed `folder.toml` with defaults (wiped auth/scripts) | H | fixed | 6d08103 | `ops::tests::malformed_folder_toml_is_not_clobbered` |
| D-SHELL-A4 | gui.shell | Raw view re-formatted INI/log bodies that start with `[`/`{` | M | fixed | 6d08103 | `json::tests::non_json_brackets_stay_verbatim`, `raw_mode_never_transforms` |
| D-SHELL-A5 | gui.shell | `InputState::set_value` on unfocused inputs restarts the caret blink loop (idle CPU) | M | fixed (params, URL inputs use `default_value`/own input per tab); no automated idle-CPU check, covered by the desktop benchmark notes | 6d08103, b30b7b4 | none (bench only) |
| D-SHELL-A6 | gui.shell | Case-insensitive find mapped offsets wrongly (Kelvin sign, dotted I) | L | fixed | 6d08103 | `json::tests::find_survives_case_folding_oddities` |
| D-SHELL-A7/A8 | gui.shell | `u32` line starts overflow; extra passes over the body at load | L | fixed | 6d08103 | `json::tests::max_line_and_starts` |
| D-SHELL-A10 | gui.shell | Clone target `workspaces/<repo>` collided across owners | L | fixed | 6d08103 | `welcome::tests::clone_dirs_do_not_collide` |
| D-SHELL-A11 | gui.shell | `move_into` check-then-rename race overwrote files | L | fixed | 6d08103 | `ops::tests::reorder_and_move` |
| D-SHELL-A12 | gui.shell | `C:` path segments not rejected on Windows | L | fixed | 6d08103 | compile-time `cfg!(windows)` guard, not exercised on this host |
| D-SHELL-A13 | gui.shell | Deleting a folder force-closed dirty tabs silently | L | fixed (dialog warns "N open tab(s) have unsaved changes that will be lost"); helper extracted and tested now | (this lane) | `chrome::delete_warning_tests::delete_counts_only_dirty_tabs_inside_the_target` |
| D-SHELL-A14 | gui.shell | `create_private_file` reused a pre-existing file | L | fixed | 6d08103 | `rigel-workspace` util tests |
| D-SHELL-B1 | gui.shell | Quit lost unsaved edits; one global `session.bin` | H | fixed | b30b7b4 | `session_files_are_per_collection_and_stable`, `two_collections_do_not_overwrite_each_other`, `writer_coalesces_bursts_and_flush_is_synchronous` |
| D-SHELL-B2 | gui.shell | `save_session` fsynced on the UI thread every tab switch | M | fixed (background debounced writer) | b30b7b4 | `writer_coalesces_bursts_and_flush_is_synchronous` |
| D-SHELL-B3 | gui.shell | Moving a request detached its open tab; parse errors treated as deletions | M | fixed | b30b7b4 | `model::tests::remap_follows_moved_requests_and_folders`, `parse_errors_are_not_deletions` |
| D-SHELL-B4 | gui.shell | Cancel + re-send: stale completion cleared the newer send | M | fixed | b30b7b4 | `model::tests::stale_completion_never_clears_a_newer_send` |
| D-SHELL-B5 | gui.shell | Collection writes not atomic | M | fixed | 6d08103 era (`rigel-model::fs::atomic_write`) | `fs::tests::atomic_write_replaces_and_leaves_no_temp` |
| D-SHELL-B6 | gui.shell | Whole `Request` cloned per render; body summary scanned the full body per frame | M | fixed (clone removed earlier; line count now bounded at 256 KiB) | (this lane) | `panels::request::body::tests::line_count_is_bounded_and_matches_lines_for_small_bodies` |
| D-SHELL-B7 | gui.shell | Several full copies of the response body on the way to the viewer | M | fixed (`Doc::build_slice`, mmap borrow) | (wave 7 desktop lanes) | `json::tests` build/slice cases |
| D-SHELL-B8 | gui.shell | No workspace: `base_dir` was `.`, bypassing the outside-files opt-in | M | fixed | b30b7b4 | `model::tests::no_workspace_never_resolves_against_cwd` |
| D-SHELL-B9 | gui.shell | Async open/revalidate results applied out of order | L | fixed (`open_gen`/`reval_gen`) | b30b7b4 | none (UI-thread async; guarded by the generation counters) |

### gui.request-editor, gui.response-viewer

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-REQ-01 | gui.request-editor | see open table | L | open | | |
| D-RSP-01 | gui.response-viewer | see open table (A9 of the desktop review) | L | open | | |

### proto.websocket (3 in catalog, now 0)

Review: `net-realtime-grpc.md` part A.

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-WS-A1 | proto.websocket | Socket.IO ping interval overflow panic | M | fixed | 7aa775e | `hardening.rs::socketio_hostile_ping_values_do_not_panic` |
| D-WS-A3/A6 | proto.websocket | Unbounded messages; `sink.send` with no timeout wedged the loop | M | fixed (`MAX_MESSAGE_BYTES`, `SEND_TIMEOUT`) | 7aa775e | `hardening.rs::ws_oversized_message_is_rejected`, `ws_stalled_peer_does_not_wedge_client`, `log_is_byte_bounded` |
| D-WS-A7 | proto.websocket | `Debug` on options leaked header values and auth | M | fixed (redacting `Debug`) | 7aa775e | `hardening.rs::debug_output_redacts_secrets` |
| D-WS-A11 | proto.websocket | WebSocket ignored custom CA bundles: a server behind a private CA could be reached only with verification off. `NoVerify` now verifies handshake signatures | M | fixed-now: `WsOptions.ca_pem`, `ws::open_with_ca`, `rigel ws --cacert` | (this lane) | `realtime::wss_trusts_a_configured_ca_only` (fails without the CA, fails on a junk bundle, passes with the CA) |

Not covered (feature gaps, not defects): mTLS client certificates and proxies for WebSocket.

### script.pm-request, db.core (1 each in catalog, now 0)

Source: `docs/tasks/wave8.md` "Bugs found by the showcase".

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-PMREQ-01 | script.pm-request | `pm.request.body.update(...)` in a pre-request script did not change the sent body | M | fixed | (wave 8 showcase fixes) | `rigel-engine/tests/script_host.rs`: `pre_request_body_update_changes_the_sent_body`, `pre_request_body_raw_assignment_changes_the_sent_body`, `pre_request_body_update_works_when_the_request_has_no_body` |
| D-DB-01 | db.core | `rigel db query --file` with several statements failed ("no such table"): later statements were prepared before the first ran | M | fixed (dialect-aware split, one by one, each guarded) | (wave 8 showcase fixes) | `rigel-cli/tests/db.rs::multi_statement_file_runs_one_by_one_and_each_is_guarded` |

### script.send-request (1 in catalog, now 0)

Review: `script-import-codegen.md` (info items) and `mcp.md` H4.

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-SEND-01 | script.send-request | `pm.sendRequest` bypassed the MCP host allow-list (test scripts) | H | fixed (`SendGuard` hook on every script send) | 2b3f672 | `rigel-mcp/tests/security.rs::h4_test_script_send_request_is_refused_under_allowlist` |
| D-SEND-02 | script.send-request | Multipart field names and `setCookie` values were not escaped (header injection) | M | fixed | 2b5379b | `rigel-script/tests/review_fixes.rs::cookie_name_and_value_cannot_inject_attributes` |
| D-SEND-03 | script.send-request | Script sends were only limited by the client-wide 512 MiB response cap; the body is copied into the 64 MiB script heap (a large response aborted the whole script with an out-of-memory error) | M | fixed-now: 8 MiB cap per script send (`BODY_CAP` task-local) | (this lane) | `rigel-engine/tests/script_host.rs::send_request_response_is_size_capped`; count and deadline limits: `send_limit_applies`, `send_deadline_applies` |
| D-SEND-04 | script.send-request | Untrusted workspaces could run scripts that send requests | H | fixed (restricted mode) | 1ff87c4 | `rigel-engine/tests/trust.rs` |

### ai.policy (2 in catalog, now 0), ai.observe (1)

Review: `mcp.md`. All H and M findings have regression tests in `crates/rigel-mcp/tests/security.rs`.

| id | row | description | sev | status | fix commit | test |
|---|---|---|---|---|---|---|
| D-AI-H1 | ai.policy | Policy checked once; redirects followed off the allow-list with credentials | H | fixed | e86f6a0 | `h1_redirect_to_off_list_host_is_denied`, `h1_allowed_redirect_is_followed_and_credentials_dropped_on_origin_change` |
| D-AI-H2 | ai.policy | Agent vars could steer the OAuth2 token URL (client secret to attacker) | H | fixed | e86f6a0 | `h2_oauth_token_url_cannot_be_steered_by_vars` |
| D-AI-H3 | ai.policy | Agent vars re-expanded (secrets anywhere); base_url override carried credentials | H | fixed | e86f6a0 | `h3_agent_vars_are_literal`, `h3_base_url_override_without_policy_carries_no_credentials` |
| D-AI-H4 | ai.policy | `run_collection` test scripts bypassed the allow-list | H | fixed | e86f6a0, 2b3f672 | `h4_test_script_send_request_is_refused_under_allowlist` |
| D-AI-H5 | ai.policy | TOML parse errors echoed secret values | H | fixed | e86f6a0 | `h5_toml_error_does_not_leak_secret` |
| D-AI-M1-M8 | ai.policy | Encoded secrets slipped past the redactor; unbounded result sizes; scheme-less URL skipped `confirm` rules; allow-list ignored scheme/port; `denied_methods` keyed on agent env name; per-session rate limiter; runtime secrets unmasked | M | fixed | e86f6a0, 7ec9751 | `m1_*`, `m2_*`, `m3_*`, `m4_*`, `m5_*`, `m6_*`, `secret_set_by_pre_request_script_is_masked` |
| D-AI-L1-L8 | ai.policy | range panic, overflow, JSONPath blow-up, describe leaks, cache leaks, timeout clamp, test gap | L | fixed | e86f6a0 | `l1_*`, `l4_*`, `l6_*`, `l8_*`, shape unit tests |
| D-AI-L5 | ai.policy | The audit `agent` name is self-reported `clientInfo.name` (not authenticated) | L | accepted: documented in `docs/ai.md` | | |
| D-OBS-01 | ai.observe | no GUI replay/diff | M | open (paused) | | |

### srv.core (5), ent.rbac (4), ent.audit (4)

Reviews: `server.md` (F1-F16) and `server-s1.md` (S1 F1-F14). Fixes: cd29b9e, ecaf7a5 (S1 F1-F14),
7bb4078 (permission matrix), e758373 (org-bound SSO), 70ac510 (audit completeness). The whole suite
passes against Postgres 16 (`rigel-server`: `tests/oidc.rs`, `github.rs`, `integration.rs`,
`permissions.rs`, `tenancy.rs`, `audit_compliance.rs`, `identity.rs`).

| id | row | description | sev | status | test |
|---|---|---|---|---|---|
| D-SRV-F1 | srv.core | Cross-org account takeover via per-org IdP asserting victim email | C | fixed | `oidc::f1_cross_org_account_takeover_is_refused`, `account_linking_never_crosses_orgs` |
| D-SRV-F2 | srv.core | Password login lock-out by consent-free member add | H | fixed (invitations need consent) | `invitations_need_consent_and_do_not_leak_accounts` |
| D-SRV-F3 | srv.core | JIT squatting on unverified domains | H | fixed (DNS TXT verified domains) | `f3_jit_for_unverified_domain_is_refused`, `domain_verification_uses_dns_challenge` |
| D-SRV-F5 | srv.core | Blind SSRF through IdP discovery | M | fixed | `discovery_endpoints_pointing_inside_are_refused`, `f12_resolver_refuses_names_that_resolve_to_internal_addresses`, `sso_login_start_is_rate_limited` |
| D-SRV-F9/F11/F12/F16 | srv.core | Proxy lock-out guidance; limiter race; first-signup race; option-like git hosts | M/L | fixed | `forwarded_for_is_ignored_unless_proxy_is_trusted`, `concurrent_first_signups_create_one_account`, `git_remote_rejects_option_like_hosts` |
| D-SRV-F15 | srv.core | `_FILE` secrets done; base images not pinned by digest | L | open (D-SRV-01) | |
| D-RBAC-F4 | ent.rbac | Tokens bypassed `enforce_sso`; tokens could mint tokens | H | fixed | `f4_password_era_token_cannot_bypass_enforce_sso`, `tokens_cannot_mint_tokens` |
| D-RBAC-S1F1/F2 | ent.rbac | Rule-granted access not revoked after GitHub loss; sync demoted or removed the last owner | H | fixed | `f1_*` in `github.rs`, `rules_sync_grant_revoke_and_leave_manual_alone` |
| D-RBAC-S1F3/F4/F6 | ent.rbac | Rules matched GitHub org by name; closed signup bypass; SSO enforcement trusted any account at the issuer | M | fixed | `f3_rules_match_org_ids_not_names`, `f4_closed_signup_admits_only_users_matching_a_rule`, `f6_f7_connect_domains_org_bound_sessions_and_unlink` |
| D-RBAC-S1F7/F10/F13 | ent.rbac | Unlink no-op, stale login in team rules, invites without verified email | L | fixed | `f7_*`, `f10_*`, `f13_*` |
| D-RBAC-M | ent.rbac | Permission matrix, grants and route coverage (every route is gated) | H | fixed | `rbac_matrix_over_http`, `every_org_route_is_unreachable_from_another_org`, `coverage` unit tests |
| D-AUD-F6 | ent.audit | Outsiders injected records into any org's audit chain (set before the membership check) | H | fixed | `f6_outsider_cannot_inject_audit_records`, `f14_failed_binding_never_writes_to_the_org_chain` |
| D-AUD-F7/F8 | ent.audit | Anonymous events unbounded; audit written outside the mutation and failing open | M | fixed | `anonymous_failures_write_bounded_audit_records`, `audit_failure_fails_closed_with_500` |
| D-AUD-S1 | ent.audit | Audit completeness (every mutating route typed), tamper detection, retention with legal hold, secret scanning | M | fixed | `mutating_requests_each_leave_a_typed_record`, `tampering_is_detected_and_the_cli_exits_nonzero`, `no_secrets_in_audit` |
| D-AUD-F13 | ent.audit | Chain unkeyed | L | open (D-AUD-01) | |

### Other rows named in the task

None of the other rows carries defects in the catalog.
