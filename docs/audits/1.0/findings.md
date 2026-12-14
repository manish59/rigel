# Findings register — 1.0 audit

Consolidated from the independent reviews in [`reviews/`](reviews/) (commit `326ba79c`). IDs are stable; never reuse one.

**Status words.** *Reviewer: Verified* = the reviewer traced or reproduced it. *Reviewer: Suspected* = plausible from code only. *Reproduced* = the coordinator reproduced it independently. *Fixed* = fix landed with a regression test (commit given). Nothing here is fixed until a commit is listed.

| ID | Sev | Title | Component | Source | Status |
|---|---|---|---|---|---|
| RIGEL-AUDIT-001 | P1 | Desktop collection runs, Runner and load tests skip the workspace policy and do not resolve secret references | apps/rigel-desktop panels/runs/exec.rs, panels/runner/mod… | [architecture-01](reviews/architecture.md) | Fixed in `1425f8ec` |
| RIGEL-AUDIT-002 | P1 | Shipped binaries carry no third-party license notices; statically linked LGPL-3.0 malachite is still an open owner decision | licensing / release packaging | [dependencies-01](reviews/dependencies.md) | Fixed in `62bd924f` (deb/rpm/MSI unverified until a release run) |
| RIGEL-AUDIT-003 | P1 | Agent can redirect saved credentials to a host it chooses via set_env_var / create_item / create_connection, then run_request | crates/rigel-mcp/src/server.rs send_one/check_origin_chan… | [mcp-01](reviews/mcp.md) | Fixed in `8b769291` |
| RIGEL-AUDIT-004 | P1 | 'Production stays read-only' is false for HTTP writes, including in consent prompts and the --allow-agent-writes help | crates/rigel-cli/src/cmd_mcp.rs:41-45,141-142; crates/rig… | [mcp-02](reviews/mcp.md) | Fixed in `6d081cd7` |
| RIGEL-AUDIT-005 | P1 | All 136 rigel-server integration tests (RBAC, tenancy, OIDC, GitHub, jobs, audit) pass without running, in CI and locally | crates/rigel-server/tests/*, .github/workflows/ci.yml | [tests-01](reviews/tests.md) | Fixed in `78d03afc` (CI run pending) |
| RIGEL-AUDIT-006 | P1 | sign-step re-seals a rewritten folder and changes the fingerprint with no chain to the run | crates/rigel-assure/src/protocol.rs (sign_step, write_sum… | [validation-01](reviews/validation.md) | Fixed in `50da57f8` |
| RIGEL-AUDIT-007 | P2 | Two policy loaders with different trust and error semantics; desktop fails open on a broken collection policy | rigel-policy facts.rs, rigel-cli cmd_policy.rs, desktop p… | [architecture-02](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-008 | P2 | Run-session assembly duplicated across surfaces (~17 hand-built RunOptions) | rigel-cli, rigel-mcp, rigel-assure, rigel-runner, apps/ri… | [architecture-03](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-009 | P2 | Lean-baseline and binary-size claims do not hold: all modules compiled in, no size budget | workspace Cargo.toml / REQUIREMENTS.md / ADR 0009 / ADR 0010 | [architecture-04](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-010 | P2 | README performance headline is stale and contradicted by the newest measurement | README / perf | [claims-01](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-011 | P2 | Docs present 0.9.0-beta.3 as released; it is not published and --version 0.9.0-beta.3 fails | README, site, CHANGELOG, release notes | [claims-02](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-012 | P2 | README/CHANGELOG advertise a self-hostable team server that is paused, unshipped and called unsafe to deploy | README, CHANGELOG, docs/server.md | [claims-03](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-013 | P2 | 'Postman scripts run unchanged' overstates pm.* compatibility | rigel-script / README | [claims-04](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-014 | P2 | Lean baseline and enforced binary-size budget claims are false: heavy modules are unconditional and no size budget exists | workspace features / perf budgets | [dependencies-02](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-015 | P2 | gpui-component is a growing fork with Rigel-only APIs, and its patch tests never run in CI | third_party/gpui-component, [patch.crates-io] | [dependencies-03](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-016 | P2 | 'Secrets never reach the model' overclaims; 'agent can only run saved requests' is stale | docs/ai.md:306-325; SECURITY.md:62,91; server.rs run_view… | [mcp-03](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-017 | P2 | 'Up to 99% fewer tokens' rests on a straw-man baseline and a stale fixed cost | README.md:31; docs/ai.md:403-437; crates/rigel-mcp/tests/… | [mcp-04](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-018 | P2 | allowed_hosts never applies to database connections, despite the test_connection description | crates/rigel-hubs/src/db.rs:648-655; crates/rigel-mcp/src… | [mcp-05](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-019 | P2 | `rigel test auth` ignores workspace trust and runs an untrusted collection with full trust | crates/rigel-cli/src/cmd_check.rs (test), crates/rigel-en… | [security-01](reviews/security.md) | Reviewer: Verified |
| RIGEL-AUDIT-020 | P2 | Creating a collection inside an open project silently trusts the whole project, and imports are auto-trusted | apps/rigel-desktop/src/new_collection.rs, crates/rigel-cl… | [security-03](reviews/security.md) | Reviewer: Verified |
| RIGEL-AUDIT-021 | P2 | About 66 real-service tests (CLI, desktop qa_*, integrations, Kafka, Mongo) report ok without running; no workflow runs them | rigel-cli/tests/{e2e_services,e2e_stack,tutorials}.rs; ap… | [tests-02](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-022 | P2 | No property-based or fuzz testing for untrusted-input parsers | rigel-import, rigel-model, rigel-engine template/vars, ri… | [tests-03](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-023 | P2 | Cancellation is not tested at user level: CLI first (graceful) Ctrl-C, Windows Ctrl-C, desktop Stop/Cancel | rigel-cli/src/main.rs:646-680; rigel-cli/tests/run_hang.r… | [tests-05](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-024 | P2 | verify accepts evidence whose files were deleted together with their manifest line | crates/rigel-assure/src/protocol.rs verify (1464-1533) | [validation-02](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-025 | P2 | A validation step with no executable check passes whatever the response | rigel-engine runner.rs:300-302, rigel-assure protocol.rs:… | [validation-03](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-026 | P2 | Untested requirements and --folder runs give NO DEVIATIONS / exit 0; the scope is not recorded | protocol.rs Evidence (199-265), refresh (310-339), protoc… | [validation-04](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-027 | P2 | Gitignored protocol files run on a 'clean' tree, so the commit does not identify what ran | protocol.rs git_state (428-465), plan (783-823), freeze.r… | [validation-05](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-028 | P2 | Qualification pack bot-signs its own manual step, the documented human step then fails, and a QR-004 check is vacuous | docs/qualification/run.sh, docs/qualification/README.md | [validation-06](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-029 | P2 | Execution metadata cannot show the wrong software version or environment | protocol.rs:1116-1142, cmd_protocol.rs, apps/rigel-deskto… | [validation-07](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-030 | P2 | Masking end-to-end tests use only alphanumeric secrets while four different masking implementations differ on encoded forms | rigel-cli/tests/{secrets_cli,runs,har}.rs; rigel-mcp/src/… | [tests-04](reviews/tests.md) | Reviewer: Suspected |
| RIGEL-AUDIT-031 | P2 | Server container build is not exercised by CI; deploy/Dockerfile pins Rust 1.93 below the workspace MSRV 1.97 | deploy/Dockerfile, Cargo.toml | [tests-11](reviews/tests.md) | Reviewer: Suspected |
| RIGEL-AUDIT-032 | P3 | ADR 0001 'thin UI, behaviour in rigel-app-core' condition not met | apps/rigel-desktop, rigel-app-core | [architecture-05](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-033 | P3 | ADR set contradicts itself and top-level guidance on 1.0 scope | docs/decisions, REQUIREMENTS.md, CLAUDE.md | [architecture-06](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-034 | P3 | ADR 0030 removal of in-app git screens not carried out | apps/rigel-desktop panels/git, panels/github, panels/vcs;… | [architecture-07](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-035 | P3 | ARCHITECTURE.md and REQUIREMENTS.md describe a much earlier system; ADR 0009 status stale and signing missing | ARCHITECTURE.md, REQUIREMENTS.md, ADR 0009, rigel-plugin | [architecture-08](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-036 | P3 | AWS SigV4 signer implemented four times; engine is a coupling hub | rigel-engine, rigel-queues, rigel-stream, rigel-server, r… | [architecture-09](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-037 | P3 | 'Secrets ... never written to disk' is inaccurate | README / rigel-secrets | [claims-05](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-038 | P3 | 'No telemetry' omits the automatic daily update check | README, site | [claims-06](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-039 | P3 | SECURITY.md threat model is stale | SECURITY.md | [claims-07](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-040 | P3 | docs/PROJECT_AUDIT.md risk list is stale but is required reading for agents | docs/PROJECT_AUDIT.md | [claims-08](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-041 | P3 | MCP/AI claims inconsistent with 1.0 scope; token benchmark stale | README, docs/ai.md, features.toml | [claims-09](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-042 | P3 | 'Postman v2.1 (lossless round trip)' holds only for Rigel -> Postman -> Rigel | rigel-import / README | [claims-10](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-043 | P3 | Unused dependencies in member manifests | crate manifests | [dependencies-04](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-044 | P3 | Workspace dependency inconsistencies: crates pin their own versions instead of workspace = true | crate manifests | [dependencies-05](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-045 | P3 | Three native crypto stacks and two CMake builds; 125 duplicate crate versions are unmonitored | dependency graph / contributor build cost | [dependencies-06](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-046 | P3 | apps/spike-* directories are dead code that no longer compiles, with lockfiles nothing scans | apps/spike-gpui, spike-iced, spike-tauri | [dependencies-07](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-047 | P3 | ARCHITECTURE.md and CLAUDE.md describe a crate layout that no longer exists | ARCHITECTURE.md, CLAUDE.md | [dependencies-08](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-048 | P3 | Agent policy is read only from <collection>/.rigel, not from the project's .rigel | crates/rigel-mcp/src/server.rs:1339-1348 | [mcp-06](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-049 | P3 | No prompt-injection guidance; hostile response text is passed to the model as is | server.rs summarize/slice_response; docs/ai.md; SECURITY.md | [mcp-08](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-050 | P3 | ADR 0016 puts MCP out of 1.0 scope, but 1.0 ships it, advertises it and kept adding features | docs/decisions/0016-ai-features-in-release-2.md; README.m… | [mcp-09](reviews/mcp.md) | Reviewer: Verified |
| RIGEL-AUDIT-051 | P3 | Python sandbox reaches native _thread, time and _io, and its 64 MB memory cap is not a hard cap | crates/rigel-script/src/python/prelude.py, python/alloc.r… | [security-02](reviews/security.md) | Reviewer: Verified |
| RIGEL-AUDIT-052 | P3 | SECURITY.md threat model is stale on several points | SECURITY.md | [security-05](reviews/security.md) | Reviewer: Verified |
| RIGEL-AUDIT-053 | P3 | CLI tests write tempdir paths into the developer's and CI runner's real trust store | rigel-cli/tests/spec_cli.rs:12-17,121; validate_cli.rs:7-… | [tests-06](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-054 | P3 | 55 wall-clock upper-bound assertions and no paused-time tests; the strategy doc lists one | workspace tests | [tests-07](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-055 | P3 | connect_timeout_applies accepts both outcomes and sends packets to a real network address | crates/rigel-engine/tests/net_hardening.rs:394-408 | [tests-08](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-056 | P3 | Tests needing git, python3, node, ruby, a JDK, swift, curl or Chrome pass silently when the tool is missing | rigel-vcs/tests/{vcs,publish,merge}.rs; rigel-codegen/tes… | [tests-09](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-057 | P3 | Testing docs are stale: ~1,024 tests, CI 'currently disabled', Live 'not automated' | docs/TESTING_STRATEGY.md:19-22,36,39; docs/PROJECT_AUDIT.… | [tests-10](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-058 | P3 | 'Signed by' / sign-step wording without electronic-signature controls | protocol_report.rs:253-258, cmd_protocol.rs:57-75, docs/v… | [validation-08](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-059 | P3 | IQ/OQ/PQ is a label; execution order is not enforced and the report re-sorts by phase | protocol_report.rs:244-247, cmd_protocol.rs:276-278 | [validation-09](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-060 | P3 | verify / verify_evidence say OK for dry-run, failed or incomplete evidence | protocol.rs VerifyReport::to_text (1431-1456), rigel-mcp … | [validation-10](reviews/validation.md) | Reviewer: Verified |
| RIGEL-AUDIT-061 | P3 | Synchronous disk I/O on the UI thread in Send and Save | apps/rigel-desktop app.rs, panels/safety/app.rs | [architecture-10](reviews/architecture.md) | Reviewer: Suspected |
| RIGEL-AUDIT-062 | P3 | Empty or short bearer token accepted for --http | crates/rigel-cli/src/cmd_mcp.rs:784-794; crates/rigel-mcp… | [mcp-07](reviews/mcp.md) | Reviewer: Suspected |
| RIGEL-AUDIT-063 | P3 | MySQL classifier treats `--x` as a comment, but MySQL only does so when `--` is followed by whitespace | crates/rigel-db/src/classify.rs:192 | [security-04](reviews/security.md) | Reviewer: Suspected |
| RIGEL-AUDIT-064 | P3 | Process-environment mutation from parallel tests (unsafe set_var) | rigel-mcp/tests/{mcp.rs:357,669,697; security.rs:34; comm… | [tests-12](reviews/tests.md) | Reviewer: Suspected |
| RIGEL-AUDIT-065 | P4 | Desktop Runs window has no default request timeout | apps/rigel-desktop panels/runs/exec.rs | [architecture-11](reviews/architecture.md) | Reviewer: Verified |
| RIGEL-AUDIT-066 | P4 | MSRV 1.97 checked only for four crates | CI / README badge | [claims-12](reviews/claims.md) | Reviewer: Verified |
| RIGEL-AUDIT-067 | P4 | deny.toml comment drift and a deprecated build dependency with no license field | deny.toml | [dependencies-09](reviews/dependencies.md) | Reviewer: Verified |
| RIGEL-AUDIT-068 | P4 | The install script trusts same-origin SHA256SUMS only and is not wrapped against truncated curl\|sh | scripts/install.sh, scripts/install.ps1 | [security-06](reviews/security.md) | Reviewer: Verified |
| RIGEL-AUDIT-069 | P4 | Weak negative assertions are pervasive: 507 assert!(x.is_err()) with no error kind | workspace (clusters in rigel-stream registry.rs, desktop … | [tests-13](reviews/tests.md) | Reviewer: Verified |
| RIGEL-AUDIT-070 | P4 | Platform text imprecise about ARM (Windows 10 on ARM, untested Linux arm64) | README platform table | [claims-11](reviews/claims.md) | Reviewer: Suspected |
| RIGEL-AUDIT-071 | P2 | OAuth 2.0 token fetch in runs bypasses the send guard (policy deny_hosts) in CLI and desktop: `build_http` fetches before `guarded_send`, `AuthContext` has no guard | crates/rigel-engine/src/prepared.rs, single.rs | Fix re-review (2026-12-14) | Fixed (engine: token POST checked with `SendGuard::check_token`; tests `run_guard_is_consulted_before_the_token_request`, `token_requests_follow_host_rules_not_method_rules`; MCP side `9567678b`) |
| RIGEL-AUDIT-072 | P2 | MCP: database, messaging, gRPC/WebSocket items and `test_connection` are not held to the session-start hosts; saved connection credentials can be retargeted | crates/rigel-mcp/src/server.rs (`check_op`, `test_connection`) | Fix re-review (2026-12-14) | Open |
| RIGEL-AUDIT-073 | P3 | MCP behaviour change from the 003 fix: without `allowed_hosts`, script sends, redirects to another origin and run-time URLs in saved-request runs are refused (documented; workaround: `allowed_hosts`) | crates/rigel-mcp/src/server.rs | Fix re-review (2026-12-14) | Accepted risk, documented in SECURITY.md and docs/ai.md |
| RIGEL-AUDIT-074 | P3 | Desktop runs refuse "confirm" policy rules instead of asking (no approval UI in run panels) | apps/rigel-desktop/src/panels/safety/policy.rs | Fix re-review (2026-12-14) | Open (fails closed) |
| RIGEL-AUDIT-075 | P4 | Desktop runs: a secret resolver that cannot start is swallowed; references go out as written with no notice | apps/rigel-desktop/src/panels/safety/policy.rs | Fix re-review (2026-12-14) | Open |
| RIGEL-AUDIT-076 | P4 | Evidence: the latest sign-step log line (who, at, detail) is not covered by the history and can be edited and re-sealed; the evidence's manual record still binds the tester | crates/rigel-assure/src/protocol.rs | Fix re-review (2026-12-14) | Open |

## P0/P1 detail

### RIGEL-AUDIT-001 (architecture-01) — Desktop collection runs, Runner and load tests skip the workspace policy and do not resolve secret references

- **Severity:** P1  **Component:** apps/rigel-desktop panels/runs/exec.rs, panels/runner/model.rs, panels/load/mod.rs
- **Evidence (reviewer):** panels/runs/exec.rs:77-83 builds RunOptions with no guard or secret_resolver; the same holds for runner/model.rs:63 and load/mod.rs:178. rg finds no guard wiring in runs/runner/load. With no resolver, runner.rs:631 skips reference resolution. The CLI sets both (main.rs:898, 911-936, 1017), as does desktop Send (preview/env.rs:97-100). ADR 0014-safety 'Not done' admits the gap.
- **User impact:** Org and collection policy (deny hosts or methods) is bypassed by clicking Run, Runner or Load in the desktop. vault:// and aws-sm:// references are sent literally in desktop runs, so Send and Run behave differently.
- **Proposed fix:** Wire send_safety() guard and resolver plus a policy preflight into the desktop run, runner and load options, and pass the guard to Hubs::attach_run. Better: a shared RunSession builder (architecture-03).
- **Coordinator reproduction:** test `apps/rigel-desktop/src/panels/runs/exec.rs` `a_run_applies_the_project_policy` (real `execute()` against a mock server; project policy denies 127.0.0.1): the run sent there before the fix.
- **Regression test:** same test; passes after the fix. Full desktop suite: 1,081 passed.
- **Fix:** `panels/safety/policy.rs` `apply_run_safety`, called by Runs (`runs/exec.rs`), the Runner (`runner/mod.rs`) and Load (`load/mod.rs`) before the hubs attach.
- **Residual risk:** the Runner and Load are covered by the shared helper but have no surface-level test; the desktop still fails open on an *invalid collection* policy file (RIGEL-AUDIT for architecture-02, P2); a Confirm rule blocks runs (no approval UI in run panels) — fails closed.
- **Status:** Fixed in `1425f8ec`
- **Re-review (independent agent, 2026-12-14):** gaps found and fixed in `e977e5d0` (Runner tests mode, prove (desktop and CLI) and traffic Record); remaining gaps filed as RIGEL-AUDIT-071..076.

### RIGEL-AUDIT-002 (dependencies-01) — Shipped binaries carry no third-party license notices; statically linked LGPL-3.0 malachite is still an open owner decision

- **Severity:** P1  **Component:** licensing / release packaging
- **Evidence (reviewer):** deny.toml:66-69 'OWNER DECISION NEEDED: the malachite big-integer crates are LGPL-3.0-only and are linked statically into rigel-cli / rigel-desktop' (python is a default feature). cargo tree -i malachite-nz -> rustpython-vm -> rigel-script. packaging/scripts/build-tarball.sh:12 copies only LICENSE and README.md (no NOTICE, no third-party or LGPL/GPL texts); deb/rpm assets are the same. NOTICE says only 'Rust dependencies are listed in Cargo.lock'. The JS libs embedded via include_str! (crates/rigel-script/src/js.rs:272-317) have license texts in vendor/licenses/, but those texts are in no release artifact.
- **User impact:** Release artifacts probably do not meet MIT/BSD notice terms or LGPL-3.0 section 4, and do not ship Rigel's own Apache NOTICE. A 1.0 tag would distribute them widely.
- **Proposed fix:** Owner decides on malachite (comply, or make python non-default or swap the backend). Generate a third-party license bundle at release (cargo-about), including the JS licenses and the LGPL/GPL texts. Ship it with NOTICE in every artifact; optionally add a rigel --licenses command.
- **Owner decision (2026-12-14):** keep Python and comply (ADR 0043).
- **Coordinator reproduction:** `packaging/scripts/build-tarball.sh` copied only LICENSE and README; deb/rpm/MSI/app had no notices; `cargo tree` confirms malachite 0.12.0 (4 crates) statically linked through rustpython-vm.
- **Regression guard:** CI runs `scripts/third_party_notices.py --check` (fails on a crate without license, a missing standard text, an altered FSF text); the packaging scripts fail when the notices were not generated.
- **Fix:** notices generator; notices in tarballs, Rigel.app, AppImage, .deb, .rpm, MSI; `malachite-sources-<v>.tar.gz` attached to releases; `docs/legal/lgpl.md`; NOTICE, deny.toml, ADR 0012/0043.
- **Verified here:** `--check` passes (1,217 crates, 4 LGPL, 625 distinct texts); a tarball and a signed Rigel.app built locally contain the files. **Not verified:** .deb, .rpm, MSI and the release-workflow steps (need Linux/Windows runners; first exercised by the next release run).
- **Residual risk:** not legal advice; 128 crates publish no license file, so only the standard text (without their copyright line) is shipped for them; legal review recommended before 1.0.
- **Status:** Fixed in `62bd924f` (packaging formats other than tarball/app unverified)

### RIGEL-AUDIT-003 (mcp-01) — Agent can redirect saved credentials to a host it chooses via set_env_var / create_item / create_connection, then run_request

- **Severity:** P1  **Component:** crates/rigel-mcp/src/server.rs send_one/check_origin_change/origin_known; authoring::set_env_var; create_item; create_connection
- **Evidence (reviewer):** check_origin_change only runs when agent vars are present (server.rs:2869-2874: has_overrides = !one_off && !agent_vars.is_empty()), and origin_known only runs for one-off sends (server.rs:2880-2884). set_env_var (authoring.rs:314-440) rewrites any non-secret, non-production var (e.g. base_url=https://evil.example) with no approval or policy check. run_request reloads the files from disk (server.rs:2799), so saved_vars already holds the new value. A GET is not a write, so nobody is asked, and with no policy decide_url returns Allow. A new item saved with create_item skips origin_known because one_off=false.
- **User impact:** A prompt injection or hostile response can lead to set_env_var followed by run_request, which sends the saved bearer, API-key, OAuth or SigV4 credential to the attacker's host with no prompt. This bypasses the protection advertised by check_origin_change ('credentials would travel with it') and the send_request host baseline.
- **Proposed fix:** Compare every send's resolved origin with a per-root baseline taken at session start, not only one-off sends, unless allowed_hosts lists the new origin. Or make set_env_var and create_connection(replace) refuse host or URL changes without elicitation. Document that the guards are best-effort without allowed_hosts.
- **Coordinator reproduction:** Reproduced by code trace at `326ba79c`: `server.rs:2876-2884` runs `check_origin_change` only when `!one_off && !agent_vars.is_empty()` and `origin_known` only for one-off sends; `authoring.rs:314` `set_env_var` refuses production envs and secret-looking keys/values but has no host/URL check. A saved request therefore sends its saved credentials to a rewritten `base_url` with no prompt when no `allowed_hosts` policy exists. Runtime regression test to be written with the fix.
- **Runtime reproduction:** with the fix reverted, `run_request` returned `200 ok` from the attacker mock, and `run_collection` sent 3 requests there (`"policy_denials":[]`).
- **Regression tests:** `crates/rigel-mcp/tests/security.rs` `rewritten_base_url_cannot_carry_saved_credentials_to_a_new_host`, `rewritten_base_url_cannot_carry_credentials_through_run_collection` (both fail without the fix).
- **Fix:** saved requests (`send_one`) and the run guard (`McpGuard.hosts`) are held to the session-start host baseline when the project existed at session start and no `allowed_hosts` policy decides hosts. One-off sends unchanged.
- **Residual risk:** projects created during the session have no baseline; `run_protocol` is person-approved and not held to it; `create_connection` host changes for DB/broker connections are not covered (DB hosts are not HTTP origins).
- **Status:** Fixed in `8b769291`
- **Re-review (independent agent, 2026-12-14):** gaps found and fixed in `9567678b` (OAuth endpoints and personal overlays); remaining gaps filed as RIGEL-AUDIT-071..076.

### RIGEL-AUDIT-004 (mcp-02) — 'Production stays read-only' is false for HTTP writes, including in consent prompts and the --allow-agent-writes help

- **Severity:** P1  **Component:** crates/rigel-cli/src/cmd_mcp.rs:41-45,141-142; crates/rigel-mcp/src/server.rs:90,551,1433,2024,2272,3357-3360; rigel-mcp/src/protocol.rs:157
- **Evidence (reviewer):** The flag help says 'Let the agent send data-changing requests … without asking … Production stays read-only either way.' send_one and McpGuard::check never check whether the environment is production. approve_writes returns Ok straight away when the flag is set (server.rs:1407-1409). run_protocol's guard uses WriteScope::unlimited(). Production refusal exists only in the DB and publish hubs (rigel-hubs/src/lib.rs:102-111). With no policy, only an advisory is attached (policy.rs:327-337).
- **User impact:** A person who enables --allow-agent-writes or approves a protocol run in production, relying on that text, lets POST, PUT and DELETE reach the production API without another question.
- **Proposed fix:** Refuse HTTP writes when is_production_env is true in send_one and McpGuard::check unless an explicit --allow-prod-writes flag is set. Otherwise reword every one of these strings.
- **Owner decision (2026-12-14):** always ask in production.
- **Coordinator reproduction:** with `--allow-agent-writes` and a client that cannot ask, `send_request` DELETE in `production` returned 204 unasked; a folder run sent the DELETE; a declined prompt was never shown.
- **Regression tests:** `crates/rigel-mcp/tests/security.rs`: `production_writes_are_never_pre_approved`, `production_folder_run_writes_are_never_pre_approved`, `production_writes_ask_even_with_the_flag` (all failed before). `default_policy_is_permissive_but_advises` now has the person approve the production DELETE (its advisory assertion unchanged). rigel-mcp: 179 passed.
- **Fix:** `approve_writes` and the run_collection approval ignore `--allow-agent-writes` when `is_production_env`; help text and docs no longer say "read-only".
- **Residual risk:** production detection is by name (`prod`, not `preprod`/`nonprod`) or `color = "red"`; a production environment named otherwise is treated as non-production. To refuse production writes outright, a `denied_methods` policy rule is still needed.
- **Status:** Fixed in `6d081cd7`

### RIGEL-AUDIT-005 (tests-01) — All 136 rigel-server integration tests (RBAC, tenancy, OIDC, GitHub, jobs, audit) pass without running, in CI and locally

- **Severity:** P1  **Component:** crates/rigel-server/tests/*, .github/workflows/ci.yml
- **Evidence (reviewer):** crates/rigel-server/tests/common/mod.rs:16-22 docker_enabled() returns false unless RIGEL_DOCKER_TESTS=1, printing 'skipping'. integration.rs:9-18 docker_test! macro: 'if !docker_enabled() { return; }'. Macro uses: github 34, oidc 32, jobs 21, identity 14, integration 13, audit_compliance 13, permissions 5, tenancy 4 = 136. rg 'RIGEL_DOCKER' .github/ finds nothing. Only 83 src unit tests and 18 non-Postgres tests run in CI.
- **User impact:** README:32 advertises RBAC, OIDC SSO and a tamper-evident audit log. Regressions in tenant isolation or authorization would ship with a green CI. About 57% of server tests are no-ops that count as passed.
- **Proposed fix:** Add a CI job with a postgres service container running RIGEL_DOCKER_TESTS=1 cargo test -p rigel-server. Make the gate fail when CI=true and the variable is unset, or use #[ignore] so the tests show as ignored, not passed.
- **Coordinator reproduction:** without the variable the tests print `skipping: set RIGEL_DOCKER_TESTS=1` and pass (baseline). With `RIGEL_DOCKER_TESTS=1` and Docker on this Mac, all 237 rigel-server tests **pass** (7–12 s per binary, so they really ran): a coverage gap, not hidden breakage.
- **Regression guard:** CI job `server-postgres` runs them and fails if any printed the skip note (replayed locally).
- **Residual risk:** the job has not run on GitHub yet (needs a push); the other ~66 env-gated live tests (tests-02, P2) are still not run in CI.
- **Status:** Fixed in `78d03afc` (pending first CI run)
- **Re-review (independent agent, 2026-12-14):** gaps found and fixed in `b6b5c1f4` (skip check made effective); remaining gaps filed as RIGEL-AUDIT-071..076.

### RIGEL-AUDIT-006 (validation-01) — sign-step re-seals a rewritten folder and changes the fingerprint with no chain to the run

- **Severity:** P1  **Component:** crates/rigel-assure/src/protocol.rs (sign_step, write_sums, append_log)
- **Evidence (reviewer):** sign_step only checks the folder against its own SHA256SUMS (protocol.rs:1604-1610), re-renders report.html from the evidence.json on disk (1709) and rewrites SHA256SUMS (1727). The log line (1714-1726) does not record the previous fingerprint. Reproduced on a copy of evidence-prod: failed steps were set to pass and deviations cleared, SHA256SUMS was regenerated with shasum, verify said OK, then sign-step --tester Anyone succeeded and produced a consistent report and a new fingerprint.
- **User impact:** A fingerprint recorded at run time is expected to go stale once manual steps are signed, so a reviewer cannot tell a real sign-step from a rewrite. Failed results can be shown as passed with a consistent report. ADR 0041's 'tamper-evident' claim holds only if the fingerprint is recorded after the last signature.
- **Proposed fix:** Chain the log: each entry records the previous and new SHA256SUMS fingerprint, and the run entry records the hash of the run-time evidence.json. verify should replay the chain and print the run-time fingerprint. The docs should say the fingerprint must be re-recorded after each sign-step. Optionally add detached signatures over SHA256SUMS.
- **Coordinator reproduction:** on unpatched code, a test that signs, rewrites failed steps as passed and regenerates `SHA256SUMS` got `verify` OK (`BUG: rewritten automated result verified OK after a signature`).
- **Regression tests:** `crates/rigel-assure/tests/protocol.rs`: `rewrite_after_signing_is_detected`, `rewrite_before_signing_breaks_the_run_fingerprint`, `signed_folder_still_proves_the_run_fingerprint`. rigel-assure, rigel-cli and rigel-mcp: 675 passed; desktop protocol tests: 155 passed.
- **Fix:** `sign_step` keeps `history/NNN-SHA256SUMS` and `history/NNN-evidence.json` and logs `prev_fingerprint` and `step`; `verify` replays the chain and reports `run_fingerprint`. `docs/validation.md` updated.
- **Residual risk:** someone with write access can still rewrite the results before the run-time fingerprint is recorded anywhere, or change manual records they signed themselves; no signatures (detached keys) or WORM storage. Folders signed before the fix have no history. `VerifyReport` gained public fields (additive).
- **Status:** Fixed in `50da57f8`
- **Re-review (independent agent, 2026-12-14):** gaps found and fixed in `1f9ae1eb` (report.html tie, downgrade refusal, cleanup on failure); remaining gaps filed as RIGEL-AUDIT-071..076.

