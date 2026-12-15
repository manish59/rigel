# Rigel tool qualification pack

A regulated team that uses Rigel to produce validation evidence will be asked: "how do you know
the tool does what it claims?" This pack answers for the evidence features. It is a Rigel
project that validates Rigel, plus a script that runs it and checks the result from outside.

What it is not: a certificate. Whether Rigel is fit for your intended use, and what level of
tool qualification your quality system requires, is your decision under your own SOPs.
Rigel is open source, so you can also read the code and the tests. This pack is a repeatable
check you can run on the exact binary you use, on your own machine, and keep the result of.

## What it covers

| Requirement | What Rigel must do | How the pack checks it |
|---|---|---|
| QR-001 | Never overwrite an evidence folder; a re-run makes a new one | `run.sh` runs again into the same folder (must be refused, folder unchanged), and again without `--out` (new folder) |
| QR-002 | `rigel protocol verify` detects a changed, missing or extra file | `run.sh` verifies an untouched copy (OK), then changes one capture, deletes one, adds one (each must fail, the first reported as `MISMATCH`) |
| QR-003 | Secrets never reach the evidence | the mock answers with the fixture token, the run uses it as a secret; `run.sh` searches the whole folder for it (must be absent) and finds `***` in the capture |
| QR-004 | A production run is read-only | the same protocol runs in `qa` (database writes succeed) and in an environment named `production` (writes must be refused, database file never written, exit code not 0) |
| QR-005 | Uncommitted changes make a dry run, a clean tree does not | `run.sh` runs on a clean commit (`dry_run` false, no banner) and with an uncommitted file (`dry_run` true, banner in the report) |
| QR-006 | Manual steps are pending, signed once, and the folder still verifies | `run.sh` signs the step in a copy of the evidence, tries to sign it again (must be refused) and verifies the copy; the kept evidence still has the step pending for you to sign |

The system under test is a tiny orders API served by `rigel mock --from project/api.yaml` on a
free local port, and a throwaway SQLite file. Nothing leaves your machine and no real credential
is used (the secret is the fixture value `QUAL-FIXTURE-TOKEN-0001`, supplied through
`RIGEL_SECRET_QUAL_TOKEN`).

The project itself (`project/`) is the test article: `requirements.toml` holds QR-001 to QR-006,
and the steps in `project/collections/qualification/` exercise each feature and cite the
requirement. `rigel validate project` shows full traceability. `run.sh` is the test
procedure: it inspects what Rigel produced. One step, `06-read-the-dry-run-report`, is manual: a
person opens the two reports and looks at the DRY RUN banner, which a script cannot judge.

## Run it

Needs `bash`, `git` and the `rigel` binary you want to qualify (on Windows, use Git Bash or WSL).

```sh
RIGEL=/path/to/rigel docs/qualification/run.sh [work-dir]
```

It prints one `PASS` or `FAIL` line per check and ends with `QUALIFICATION PASSED` (exit 0) or
`QUALIFICATION FAILED: N check(s)` (exit N). It copies the project into the work directory, so
nothing in this repository changes.

## Keep the result

1. Save the full output of `run.sh` with the Rigel version it prints on its first line
   (`rigel --version`, and the SHA-256 of the binary: `shasum -a 256 $(which rigel)`). Every
   later protocol run records the same SHA-256 as `executable_sha256` in its `evidence.json`,
   so a run with another binary can be spotted.
2. Complete the manual step. `run.sh` prints the path of the dry-run report and the clean
   evidence folder. Open both `report.html` files, then sign the step:

   ```sh
   rigel protocol sign-step <work-dir>/evidence \
     collections/qualification/pq/06-read-the-dry-run-report.manual.toml \
     --result pass --tester "Your Name" --comment "Banner shown on the dry run only"
   ```

3. Run `rigel protocol verify <work-dir>/evidence` and record the fingerprint outside the folder
   (ticket, commit, write-once storage), as for any evidence.
4. File the evidence folder, the `run.sh` output and the binary hash in your quality system.
5. Repeat for every Rigel version you adopt. The pack takes a few seconds.

## Known limits

* The pack tests the evidence features through the CLI. It does not test every request kind or
  protocol: for those, Rigel's own test suite (`cargo nextest run --workspace`, see
  `docs/TESTING_STRATEGY.md`) is the evidence.
* Hash checks detect accidental or naive change. They do not stop someone with write access
  from rewriting a folder and its `SHA256SUMS` together (see `docs/validation.md`).
* `run.sh` itself is a shell script. Review it as part of your qualification: it is short.
