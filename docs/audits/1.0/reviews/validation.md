# 1.0 release audit: GxP / SOX validation (rigel-assure, protocol evidence, qualification pack)

Reviewer dimension: validation. Commit `326ba79c` (main). Read-only review; nothing in the
repository was changed except this file.

## Scope covered

* `crates/rigel-assure/src/protocol.rs` (run, evidence package, verify, sign-step),
  `protocol_report.rs`, `trace.rs`, `freeze.rs`, `local.rs`.
* `crates/rigel-cli/src/cmd_protocol.rs` (`rigel protocol run|sign-step|verify|freeze|status`).
* `crates/rigel-mcp/src/server.rs` `run_protocol` / `verify_evidence`, `crates/rigel-mcp/src/validation.rs`
  (`protocol_view`, `verify_view`), desktop sign path `apps/rigel-desktop/src/panels/requirements/protocol_ui.rs`.
* `docs/validation.md`, `docs/decisions/0041-ai-built-validation-protocols.md`, `docs/ai.md`
  (validation section), `docs/qualification/README.md`, `docs/qualification/run.sh` and `project/`.
* Wording in README / docs / desktop for compliance, certification or signature claims.

## Method

* Read the code paths end to end (run -> plan -> run_collection -> refresh -> write_package;
  verify; sign_step; freeze digest/status).
* Ran `docs/qualification/run.sh` with the installed binary `~/.local/bin/rigel`
  (`rigel 0.9.0-beta.3`, built 2026-12-13 16:46). No commit after that time touches
  `crates/rigel-assure`, `cmd_protocol.rs` or `docs/qualification` (`git log --since`), so the
  binary is representative for these paths. Work directory was the session scratchpad; no
  cargo build/test was run.
* Reproduced tamper / gap scenarios against copies of the evidence folders and copies of the
  qualification project (scratchpad only).

## Implemented vs only documented

| Capability | State at 326ba79c |
|---|---|
| Requirements (`requirements.toml`: id, text, risk, source) | Implemented |
| Requirement -> test traceability, unknown/untested warnings | Implemented (`trace.rs`) |
| Risk -> control | Only risk labels plus one warning (`manual-only-high-risk`); no control mapping |
| Protocol versioning / approval | Git PR + annotated (unsigned) freeze tag with a digest; `--require-frozen` opt-in |
| IQ/OQ/PQ | A label only; run order is `seq`, not phase (validation-09) |
| Expected vs actual | `expected` is free text; `actual` is a one-line summary; pass/fail comes only from script checks (validation-04) |
| Evidence folder | evidence.json, report.html, captures, log.jsonl, screenshots, SHA256SUMS |
| Execution metadata | commit, clean tree, env name, free-text tester, UTC times, crate version, MCP client (validation-07) |
| Approvals / e-signatures | None in-app; manual-step "signature" is a free-text name (validation-08) |
| Audit trail | `log.jsonl` inside the hashed folder; not chained, not external |
| Change control | Freeze tag + `changed_since_freeze`; no change records |
| Deviation management | Deviations are listed; no disposition/investigation workflow |
| Evidence integrity | SHA-256 manifest + fingerprint. No signing, no chain, no immutable storage (validation-01, -02) |
| Export | Folder + self-contained HTML (print to PDF) |
| Reproducibility | Commit recorded, but gitignored files can run on a "clean" tree (validation-05) |

## Sound (checked, no finding)

* Evidence folders are never overwritten: `create_dir` with `AlreadyExists` refusal
  (`protocol.rs:936-950`); default names retried with a counter. Confirmed by run.sh.
* Secrets: captures and step text pass through `mask_text`/`mask_header` with secrets learned
  during the run (`protocol.rs:563-599`, `1035-1036`). run.sh confirms the fixture token is absent.
* Dry run when the tree is dirty, not a git repo, git missing, or a personal overlay applied
  (`protocol.rs:428-465`, `1112-1121`); banner in report and CLI. Confirmed by run.sh.
* Automated steps that did not run become `not-run` deviations; failed setup items become
  `setup-failed`; a path that ran several times keeps the worst result (`protocol.rs:1015-1021`, `311-339`).
* Traceability status: pass only if every test passed, fail if any failed, otherwise not-run
  (`trace.rs:237-253`).
* Requirements are snapshotted into `evidence.json` (`protocol.rs:1137`), so a later change to
  `requirements.toml` does not alter past evidence.
* `sign_step`: one record per manual step, refuses automated steps, holds a `.lock`, refuses a
  folder that fails `verify` (`protocol.rs:1599-1631`).
* `verify`: detects changed, missing, extra, symlinked/non-regular files and unlisted core files;
  rejects `..`/absolute paths in the manifest (`protocol.rs:1464-1533`). Confirmed by run.sh.
* Production read-only in protocol runs: `allow_prod_writes: false` (`protocol.rs:1181-1186`);
  run.sh shows writes refused and the production SQLite file untouched.
* MCP `run_protocol`: refuses untrusted projects, requires chat approval (elicitation) every time,
  refuses clients that cannot ask, records `executed_via` (`server.rs:3319-3399`).
* `--require-frozen` refuses an untagged commit, a dirty tree, changes since the tag, or a
  digest mismatch (`protocol.rs:863-895`). Freeze refuses a dirty tree and untested requirements.
* Docs are honest about hash limits (`docs/validation.md:248-254`, `qualification/README.md`
  "What it is not: a certificate"). No README/docs claim of GxP/SOX/Part 11 compliance or
  certification was found.
* `docs/qualification/run.sh` runs: 27 checks PASS, `QUALIFICATION PASSED` (output reproduced).

## Findings

### validation-01: sign-step re-seals a rewritten folder and changes the fingerprint with no chain to the run

* Severity: P1
* Status: Verified (reproduced)
* Component: `crates/rigel-assure/src/protocol.rs` (`sign_step`, `write_sums`, `append_log`), `docs/validation.md`
* Evidence:
  * The only control against a deliberate edit is the external fingerprint
    (`docs/validation.md:250-254`: "Record the fingerprint ... outside the folder").
  * `sign_step` checks the folder only against its own `SHA256SUMS` (`protocol.rs:1604-1610`),
    then re-renders `report.html` from the `evidence.json` on disk (`write_state`, `1709`) and
    rewrites `SHA256SUMS` (`1727`). The fingerprint therefore changes on every signature, and
    the log line (`1714-1726`) does not record the previous fingerprint or the hash of the
    previous `evidence.json`.
  * Reproduction (copy of run.sh's `evidence-prod`, which has 2 failed steps and deviations):
    set every failed step to `"pass"` and cleared `deviations` in `evidence.json` with a script,
    regenerated `SHA256SUMS` with `shasum -a 256` -> `rigel protocol verify`: `OK: 8 files match`;
    then `rigel protocol sign-step ... --tester "Anyone"` succeeded, re-rendered `report.html`
    from the edited JSON, and printed a new fingerprint. `grep -c '"fail"' evidence.json` -> 0.
* Impact: for any protocol with manual steps (the normal case: run exits 0 with pending steps),
  the fingerprint recorded at run time is expected to go stale. A reviewer holding fingerprint
  F1 from the run and F3 from the last signature cannot tell a legitimate sign-step from a
  rewrite. ADR 0041 calls the package "tamper-evident"; in practice tamper evidence holds only
  if a fingerprint is captured after the last signature and kept elsewhere. Failed results can
  be turned into passed with a coherent report.
* Suggested fix: make the package a hash chain: each `log.jsonl` entry records the previous
  `SHA256SUMS` fingerprint and the new one (and the run entry records the hash of the run-time
  `evidence.json`); have `verify` replay the chain and print the run-time fingerprint so it can
  be compared with the value recorded at run time. Optionally write the manual records as
  separate append-only files instead of rewriting `evidence.json`. State in the docs that the
  fingerprint must be re-recorded after every sign-step, and that this is not immutable storage.
  Longer term: optional detached signatures (e.g. minisign/ssh-keygen -Y) over `SHA256SUMS`.
* Suggested regression test: run a protocol with a manual step, record F1, sign, then check
  that `verify` reports F1 as the run-time fingerprint; rewrite a step result plus
  `SHA256SUMS` and check that `verify` (via the chain) or `sign_step` refuses.

### validation-02: verify accepts evidence whose files were deleted together with their manifest line

* Severity: P2
* Status: Verified (reproduced)
* Component: `crates/rigel-assure/src/protocol.rs` `verify` (`1464-1533`)
* Evidence: `verify` checks only the files listed in `SHA256SUMS` plus the three `CORE_FILES`
  (`53`, `1488-1494`). It never reads `steps[].captures` or `manual.screenshot` from
  `evidence.json`. Reproduction: in a copy of the clean evidence, `rm captures/<first>` and
  `grep -v` its line out of `SHA256SUMS` (no hashing needed) -> `verify`: `OK: 7 files match`, exit 0,
  while `evidence.json` still references the deleted capture.
* Impact: the documentation says the hashes detect "accidental or naive changes", but removing
  a piece of evidence needs only a text edit. The missing evidence is not detected.
* Suggested fix: in `verify`, parse `evidence.json` and report `MISSING` for every referenced
  capture/screenshot that is not listed and present; also check that the evidence hash
  embedded in `report.html` matches `evidence.json`.
* Suggested regression test: delete a capture and its manifest line; `verify` must not be ok.

### validation-03: a validation step with no executable check passes whatever the response

* Severity: P2
* Status: Verified (reproduced)
* Component: `crates/rigel-engine/src/runner.rs:300-302`, `crates/rigel-assure/src/protocol.rs:1067-1075`, `trace.rs` diagnostics
* Evidence: `failed()` is `error.is_some() || any test Failed`. A step with `[validation]` and
  `expected = "HTTP 200 with the order list."` but no `[scripts.tests]` was added to a copy
  of the qualification project and run: `pass OQ .../07-noassert.req.toml: HTTP 404 Not Found`.
  `rigel validate`, `freeze` and `run` have no diagnostic for a validation step without a check
  (only codes `unknown-requirement`, `untested-requirement`, `manual-only-high-risk`, `trace.rs:14-21`).
  `prove` and `summary` detect "asserts nothing" but are optional.
* Impact: a failure can be shown as a pass in the evidence and the traceability matrix
  ("expected" is text that nothing compares). AI-drafted protocols make this likely.
* Suggested fix: make a `[validation]` automated item with no check (own or inherited) a
  validate error or a `no-check` deviation in the protocol run, and refuse it in `freeze`.
* Suggested regression test: a protocol whose validation step has no check gets a
  deviation (or freeze refuses), and a 404 step is never `pass`.

### validation-04: untested requirements and scoped (`--folder`) runs still give "NO DEVIATIONS" / exit 0; the scope is not recorded

* Severity: P2
* Status: Verified (code traced; scoped run reproduced)
* Component: `protocol.rs` `Evidence` (`199-265`), `refresh` (`310-339`), `protocol_report.rs:131-141`, `validation.rs` `protocol_view`
* Evidence: deviations come only from steps and setup items; a traceability row `untested`
  creates no deviation. `Evidence` has no field for `folder`. Reproduction: `--folder
  collections/qualification/oq/01-ping-with-secret.req.toml` -> traceability
  `QR-002/4/5/6: untested`, `'folder' in evidence -> False`; the only deviation was an unrelated
  setup failure. With that setup passing, the verdict would be `NO DEVIATIONS`, exit 0, and MCP
  verdict `pass`. Pending manual steps also exit 0 (documented, `docs/validation.md:135-138`).
* Impact: incomplete execution can be presented as a complete pass. The report does not say
  that the run covered only part of the protocol.
* Suggested fix: record `scope` in `evidence.json` and in the report header; treat `untested`
  and `not-run` requirements as a separate "INCOMPLETE" verdict (non-zero exit or a distinct code),
  as for pending manual steps.
* Suggested regression test: a `--folder` run that leaves requirements untested must show the
  scope and must not show "NO DEVIATIONS".

### validation-05: gitignored protocol files run on a "clean" tree, so the commit does not identify what ran

* Severity: P2
* Status: Verified for the run (reproduced); Suspected for freeze (not exercised)
* Component: `protocol.rs:428-465` (`git_state`), `plan` (`783-823`), `freeze.rs:203-242`
* Evidence: cleanliness is `git status --porcelain --untracked-files=all` (ignored files are
  not listed), but collections are loaded from disk. Reproduction: added
  `collections/qualification/oq/08-*.req.toml` to `.gitignore`, committed, created
  `08-hidden.req.toml` with `[validation]` -> `git status` empty; evidence `dry_run: false`,
  `clean_tree: true`, and `08-hidden.req.toml` is a step. In `freeze::digest` a file absent
  from the tree hashes as `-` (`232`), so its content never affects the digest.
* Impact: evidence that claims "commit X, clean tree" is not reproducible from commit X. The
  same applies to gitignored environment files or scripts that a test loads.
* Suggested fix: run `git ls-files --others --ignored --exclude-standard` over the project (minus
  `.rigel/` and `environments/.local`) and mark the run as a dry run if any loaded protocol
  file is ignored, or refuse to load untracked item files in a protocol run. Make `freeze` refuse
  test files missing from `HEAD`.
* Suggested regression test: an ignored item file makes the run a dry run (or refused).

### validation-06: the qualification pack signs its own manual step as a bot and has a vacuous QR-004 check; the documented procedure then fails

* Severity: P2
* Status: Verified (reproduced)
* Component: `docs/qualification/run.sh`, `docs/qualification/README.md`
* Evidence:
  * `run.sh` (QR-006 block) runs `sign-step "$EV" ...06-read-the-dry-run-report.manual.toml --result pass --tester "Qualification Bot" --comment "run.sh"`
    on the clean evidence folder, before any person has looked at the report. `evidence.json`
    then holds `"tester": "Qualification Bot"`, `"result": "pass"` for the manual PQ step.
  * README "Keep the result" step 2 tells the person to sign that same step in
    `<work-dir>/evidence`: reproduced -> `error: ... already has a recorded result`, exit 2.
  * QR-004 check "the evidence says the write was refused" is `grep -qi 'production' evidence-prod/evidence.json`.
    It always matches: `"environment": "production"` (line 16) and the QR-004 requirement text
    (line 42) contain the word. It does not test that a write was refused.
  * The pack does not exercise freeze / `--require-frozen`, failed-step reporting, deviations or traceability.
* Impact: the qualification evidence that customers are told to file contains a manual
  verification that no person did, and the documented human step cannot be completed. One of
  the QR-004 checks passes whatever happens.
* Suggested fix: run the QR-006 sign/refuse/verify checks on a copy (as done for tamper), leaving
  the manual step in `$EV` pending for the person; replace the grep with a check on the step's
  `actual` (e.g. `write to a production environment`). Add checks for a failing step being a
  deviation and for `--require-frozen`.
* Suggested regression test: CI job that runs `run.sh` and asserts that `$EV/evidence.json`
  still has the manual step `pending`; a negative test where the production guard is disabled
  must make QR-004 fail.

### validation-07: execution metadata cannot show the wrong software version or environment

* Severity: P2
* Status: Verified (code)
* Component: `protocol.rs:1116-1142`, `cmd_protocol.rs`, `protocol_ui.rs`
* Evidence: `tool_version: env!("CARGO_PKG_VERSION")` (`1136`), today `0.9.0-beta.3`
  for every build of that version (no build commit, no binary hash); the qualification README
  asks the person to hash the binary by hand. `environment` is the name only (`1131`), no base
  URL/host or hash of the resolved environment; with several collections the last one's name
  wins (`837`). `tester` is free text (CLI `--tester`, MCP argument, desktop input remembered
  in `protocol-tester.txt`, `protocol_ui.rs:128-130, 457-485`). No host name or OS user is recorded.
* Impact: a reviewer cannot detect from the evidence that a run used an unqualified build or
  pointed at another system than the one named; "who" is not attributable.
* Suggested fix: embed the build commit (`git describe` at build time) and the SHA-256 of the
  running executable; record each run's resolved non-secret target hosts and a hash of the
  environment as applied; record OS user and host next to the typed tester name.
* Suggested regression test: evidence contains `tool_build`, `executable_sha256` and target hosts.

### validation-08: "Signed by" / `sign-step` wording without electronic-signature controls

* Severity: P3
* Status: Verified (code and docs)
* Component: `protocol_report.rs:253-258`, `cmd_protocol.rs:57-75`, `docs/validation.md:224-234`, ADR 0041 point 8
* Evidence: the report prints `Signed by <tester> at <time>`; the tester is any string; there is
  no authentication, no signature meaning, no binding of the record to a credential. ADR 0041
  says "No in-app accounts or e-signatures" but also "evidence suited to Part 11 / SOX
  review"; `docs/validation.md` never says that a manual record is not an electronic signature.
* Impact: regulated users may read "signed" as 21 CFR Part 11 electronic signature. Hash-based
  tamper evidence (what exists) is different from immutable storage and from Part 11 signatures
  (neither exists).
* Suggested fix: rename the report text to "Recorded by (name as typed)"; add a short
  paragraph to `docs/validation.md`: not an electronic signature under 21 CFR Part 11, no
  identity verification, approvals rely on the customer's git host (PR reviews, protected tags).
* Suggested regression test: report snapshot does not contain "Signed by".

### validation-09: IQ/OQ/PQ is a label; execution order is not enforced and the report re-sorts by phase

* Severity: P3
* Status: Verified (code)
* Component: `protocol_report.rs:244-247`, `cmd_protocol.rs:276-278`, `server.rs:2338`
* Evidence: steps run in `seq` order; the phase only sorts the display. No validate warning
  for a PQ step that runs before an OQ step, and an IQ failure does not stop OQ/PQ. Ordering
  depends on the agent calling `set_folder_order` (tool description).
* Impact: the report suggests IQ -> OQ -> PQ execution that may not have happened (the
  displayed numbers do keep the run order).
* Suggested fix: a validate warning when run order and phase order disagree; optionally stop
  later phases after an IQ deviation; show the real order in the report.
* Suggested regression test: out-of-order phases produce a warning.

### validation-10: `verify` / `verify_evidence` say OK for dry-run, failed or incomplete evidence

* Severity: P3
* Status: Verified (reproduced)
* Component: `protocol.rs` `VerifyReport::to_text` (`1431-1456`), `validation.rs` `verify_view`
* Evidence: `rigel protocol verify evidence-dry` -> `OK: 8 files match SHA256SUMS`, exit 0, no
  mention of DRY RUN; `evidence-prod` (2 deviations) -> same `OK`. MCP `verify_evidence` returns
  `"result": "OK"`.
* Impact: an agent or a reviewer can report "evidence verified OK" for a run that is not
  evidence or that failed.
* Suggested fix: print the dry-run flag, the verdict (deviations / pending) and the tester next to
  the integrity result; in MCP, return `integrity` and `verdict` as separate fields.
* Suggested regression test: verify output of a dry-run folder contains `DRY RUN`.

## Not covered / blocked

* No build of HEAD (build lock owned by baseline run); runs used the installed `0.9.0-beta.3`
  binary built 2026-12-13 16:46. Engine/hub changes after that time were not exercised.
* MCP authoring tools (`validation_guide`, `add_requirement`, `create_test_case`,
  `traceability`, `prove`) were read only partially and not invoked live.
* Desktop evidence and Requirements screens were not exercised.
* Freeze tag tamper scenarios (moved/recreated tags, `frozen_tag_object` comparison) and the
  data-platform templates (Databricks, Snowflake, Athena, Redshift) were not reviewed.
* `report.html` escaping was only spot-checked (`esc` used for all fields read).
