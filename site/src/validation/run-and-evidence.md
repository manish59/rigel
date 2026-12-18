# Run a protocol and keep the evidence

## Before you run

1. The protocol files are merged (the approved commit).
2. You are on a **clean checkout** of that commit: no uncommitted changes and no personal
   environment overlay (`environments/.local`).
3. The environment (for example `qa`) has its secret values in the OS keychain or in
   `RIGEL_SECRET_<NAME>` variables.

If any of that is not true, Rigel still runs, but labels the result **DRY RUN - NOT EVIDENCE**
and says why: uncommitted changes, not a git repository, git missing, or a personal overlay
applied. Use dry runs to rehearse.

A run also records whether the commit is **frozen** (see [Freeze the approved
protocol](freeze.md)). `rigel protocol run --require-frozen` refuses to run without a freeze tag.

## Run it

```sh
rigel protocol run . --env qa --tester "Ada Lovelace"
```

The command prints the evidence folder and its fingerprint, and, when manual steps are still
pending, `INCOMPLETE: N manual step(s) pending`.

* The collections run in full and in order, so a login or setup request still runs. Items
  with a `[validation]` table and manual steps are the steps of the protocol.
* Production environments stay read-only. A run never enables writes.
* Exit code 0 when no step deviated, 1 on any failure, error or policy refusal, 2 on a setup
  error. A clean run with manual steps pending says INCOMPLETE and exits 0.
* `--folder collections/x/oq` runs only part of the protocol.
* An evidence folder is written once. A re-run makes a new folder (time and short commit in
  its name) under `.rigel/evidence/`.

In the desktop app: open **Requirements** and press **Run protocol**. Pick the environment,
enter the tester's name and run. The evidence opens with a verdict banner, the steps grouped
Automated and Manual, deviations, and the fingerprint with a Copy button.

## Sign the manual steps

In the app, each pending manual step shows its instructions, a comment box, **Attach
screenshot** and **Pass** / **Fail**. Record locks the step.

On the command line:

```sh
rigel protocol sign-step .rigel/evidence/<folder> collections/databricks/pq/02-dashboard-matches-table.manual.toml \
  --result pass --tester "Grace Hopper" --comment "Numbers match" --screenshot dashboard.png
```

A step that already has a result cannot be changed, and a folder that fails verification is
not modified. Two testers cannot overwrite each other: the folder is locked while it changes.

"Sign" here means recording the result with the tester's name as typed and the time. It is not
an electronic signature under 21 CFR Part 11: Rigel does not check who the tester is, and anyone
who can run Rigel on the folder can record a step under any name. Take approvals that must be
attributable to a person on your git host (pull request reviews, protected tags) or in your own
system.

## Verify

```sh
rigel protocol verify .rigel/evidence/<folder>
```

prints `OK` and the fingerprint, or every `MISMATCH`, `MISSING`, `EXTRA` and `UNSAFE` file
and exits 1. The app has a **Verify** button.

## PDF report

In the app, open a run (Requirements screen, **Run protocol** or **Past runs**) and click
**Export PDF** next to **Verify**. Rigel writes `report.pdf` into the evidence folder and
opens it. From the command line:

```sh
rigel protocol report .rigel/evidence/<folder> [--template reports/<name>.typ] [--pdfa]
```

The PDF is added the way a signed step is: the previous state goes to `history/`, a line goes
to `log.jsonl`, and `SHA256SUMS` is rewritten. A report never changes a result, but the folder's
fingerprint changes, so record the new one. Exporting again adds a new file
(`report-NNN.pdf`); it never replaces one.

## Where to store the evidence

* **The fingerprint outside the folder.** Write it into the change ticket, a commit message
  or a write-once store. This is what makes later tampering detectable: a person with write
  access can edit the folder and its `SHA256SUMS` together, but cannot change the
  fingerprint you recorded elsewhere.
* **The folder in a controlled store**: your quality system, a document management system, or
  a write-once (WORM) bucket. `.rigel/` is not part of the project's git history; do not
  treat the working copy as the archive.
* Keep `report.html` or `report.pdf` next to `evidence.json`, so a
  reviewer can read the first and a script can check the second.

## What a reviewer checks

1. The fingerprint matches the recorded one, and `rigel protocol verify` says OK.
2. `clean_tree` is true, `dry_run` is false, and the commit is the approved one.
3. Every requirement is covered in the traceability matrix; deviations are explained.
4. Manual steps carry a tester name, time, comment and screenshot.
5. `executed_via` shows whether an AI assistant started the run (the client and session);
   the named tester is still the person responsible.
