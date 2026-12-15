#!/usr/bin/env bash
# Rigel tool qualification: run the qualification protocol and check, from outside Rigel,
# that its evidence features behave as documented (docs/qualification/README.md).
#
#   RIGEL=/path/to/rigel docs/qualification/run.sh [work-dir]
#
# Copies project/ into a work directory (default: a fresh temp dir), makes it a git
# repository, serves api.yaml with `rigel mock` on a free local port, then runs the checks
# below. Needs: bash, git, and the rigel binary. No network. Exit 0 only when every check
# passes. Evidence of the clean run is left in <work-dir>/evidence for you to keep.
set -u

HERE="$(cd "$(dirname "$0")" && pwd)"
RIGEL="${RIGEL:-rigel}"
WORK="${1:-$(mktemp -d)}"
FIXTURE_TOKEN="QUAL-FIXTURE-TOKEN-0001"
export RIGEL_SECRET_QUAL_TOKEN="$FIXTURE_TOKEN"

fails=0
pass() { printf 'PASS  %s\n' "$1"; }
fail() { printf 'FAIL  %s\n' "$1"; fails=$((fails + 1)); }
check() { # check <label> <command...>
  local label="$1"; shift
  if "$@" >/dev/null 2>&1; then pass "$label"; else fail "$label"; fi
}
refuse() { # refuse <label> <command...>: the command must fail
  local label="$1"; shift
  if "$@" >/dev/null 2>&1; then fail "$label"; else pass "$label"; fi
}

"$RIGEL" --version >/dev/null 2>&1 || { echo "rigel not found: set RIGEL=/path/to/rigel" >&2; exit 2; }
command -v git >/dev/null 2>&1 || { echo "git not found" >&2; exit 2; }

mkdir -p "$WORK"
PROJ="$WORK/project"
rm -rf "$PROJ" "$WORK/evidence" "$WORK/evidence-dry" "$WORK/evidence-prod" "$WORK/tamper" "$WORK/signed" "$WORK"/qualification-*.db
cp -R "$HERE/project" "$PROJ"
echo "rigel: $("$RIGEL" --version 2>&1 | head -1)"
echo "work directory: $WORK"

# 1. The system under test: a local mock. Rigel picks the port.
"$RIGEL" mock --from "$PROJ/api.yaml" --port 0 --log >"$WORK/mock.out" 2>"$WORK/mock.err" &
MOCK_PID=$!
trap 'kill "$MOCK_PID" 2>/dev/null' EXIT
BASE=""
for _ in $(seq 1 50); do
  BASE="$(grep -o 'http://127\.0\.0\.1:[0-9]*' "$WORK/mock.err" "$WORK/mock.out" 2>/dev/null | head -1 | sed 's/^[^:]*://')"
  [ -n "$BASE" ] && break
  sleep 0.2
done
[ -n "$BASE" ] || { echo "mock did not start:"; cat "$WORK/mock.err"; exit 2; }
echo "mock: $BASE"

for env in qa production; do
  sed -e "s#http://127.0.0.1:4010#$BASE#" -e "s#qualification-$env.db#$WORK/qualification-$env.db#" \
    "$PROJ/environments/$env.toml" >"$PROJ/environments/$env.tmp"
  mv "$PROJ/environments/$env.tmp" "$PROJ/environments/$env.toml"
done

# 2. A clean committed tree (git identity only for this repository).
git -C "$PROJ" init -q
git -C "$PROJ" config user.name "Qualification"
git -C "$PROJ" config user.email "qualification@example.invalid"
git -C "$PROJ" config commit.gpgsign false
git -C "$PROJ" add -A
git -C "$PROJ" commit -q -m "Qualification protocol"

echo
echo "-- The protocol is well formed"
check "rigel validate reports no problems" "$RIGEL" validate "$PROJ"

echo
echo "-- QR-001 evidence is written once"
EV="$WORK/evidence"
"$RIGEL" protocol run "$PROJ" --trust --env qa --tester "Qualification Bot" --out "$EV" >"$WORK/run1.out" 2>&1
RUN1=$?
check "clean run: automated steps pass (exit 0, manual step pending)" test "$RUN1" -eq 0
check "evidence folder holds evidence.json, report.html, SHA256SUMS" \
  test -f "$EV/evidence.json" -a -f "$EV/report.html" -a -f "$EV/SHA256SUMS"
BEFORE="$(cat "$EV"/SHA256SUMS)"
refuse "running again into the same folder is refused" \
  "$RIGEL" protocol run "$PROJ" --trust --env qa --tester "Qualification Bot" --out "$EV"
check "the refused run left the folder unchanged" test "$BEFORE" = "$(cat "$EV"/SHA256SUMS)"
"$RIGEL" protocol run "$PROJ" --trust --env qa --tester "Qualification Bot" >"$WORK/run2.out" 2>&1
DEFAULT_DIRS="$(find "$PROJ/.rigel/evidence" -mindepth 1 -maxdepth 1 -type d 2>/dev/null | wc -l | tr -d ' ')"
check "a re-run without --out makes a new folder" test "$DEFAULT_DIRS" -ge 1

echo
echo "-- QR-003 secrets are masked"
refuse "the fixture token appears nowhere in the evidence" grep -rq "$FIXTURE_TOKEN" "$EV"
check "the capture shows a masked value instead" grep -rq '\*\*\*' "$EV/captures"
check "the token was really used (the mock saw the request)" grep -q '/ping' "$WORK/mock.err" "$WORK/mock.out"

echo
echo "-- QR-005 dry run only when the tree is dirty"
check "clean run: evidence.json says dry_run false" grep -Eq '"dry_run": *false' "$EV/evidence.json"
refuse "clean run: report has no DRY RUN banner" grep -q 'class="banner">DRY RUN' "$EV/report.html"
echo "uncommitted" >"$PROJ/scratch.txt"
DRY="$WORK/evidence-dry"
"$RIGEL" protocol run "$PROJ" --trust --env qa --tester "Qualification Bot" --out "$DRY" >"$WORK/run3.out" 2>&1
check "dirty run: evidence.json says dry_run true" grep -Eq '"dry_run": *true' "$DRY/evidence.json"
check "dirty run: report shows the DRY RUN banner" grep -q 'class="banner">DRY RUN' "$DRY/report.html"
rm -f "$PROJ/scratch.txt"

echo
echo "-- QR-006 manual steps"
MANUAL="collections/qualification/pq/06-read-the-dry-run-report.manual.toml"
check "the manual step is recorded as pending" grep -q '"pending"' "$EV/evidence.json"
# Signing is checked on a copy: the manual step of $EV is left for a person to do and sign.
SIGNED="$WORK/signed"
rm -rf "$SIGNED"; cp -R "$EV" "$SIGNED"
check "sign-step records it (on a copy)" \
  "$RIGEL" protocol sign-step "$SIGNED" "$MANUAL" --result pass --tester "run.sh check" --comment "run.sh"
refuse "signing it a second time is refused" \
  "$RIGEL" protocol sign-step "$SIGNED" "$MANUAL" --result fail --tester "Someone Else"
check "the folder still verifies after signing" "$RIGEL" protocol verify "$SIGNED"
rm -rf "$SIGNED"
check "the kept evidence still has the manual step pending for a person" \
  grep -q '"pending"' "$EV/evidence.json"

echo
echo "-- QR-002 verify detects changes"
check "an untouched folder verifies" "$RIGEL" protocol verify "$EV"
T="$WORK/tamper"
rm -rf "$T"; cp -R "$EV" "$T"
CAP="$(find "$T/captures" -type f | head -1)"
echo " " >>"$CAP"
refuse "a changed file is detected" "$RIGEL" protocol verify "$T"
check "...and reported as MISMATCH" sh -c "\"$RIGEL\" protocol verify \"$T\" 2>&1 | grep -q MISMATCH"
rm -rf "$T"; cp -R "$EV" "$T"
rm "$(find "$T/captures" -type f | head -1)"
refuse "a missing file is detected" "$RIGEL" protocol verify "$T"
rm -rf "$T"; cp -R "$EV" "$T"
echo extra >"$T/extra.txt"
refuse "an extra file is detected" "$RIGEL" protocol verify "$T"
rm -rf "$T"

echo
echo "-- QR-004 production is read-only"
check "qa: the database writes ran (the check is meaningful)" test -s "$WORK/qualification-qa.db"
"$RIGEL" protocol run "$PROJ" --trust --env production --tester "Qualification Bot" --out "$WORK/evidence-prod" >"$WORK/run4.out" 2>&1
PROD=$?
check "the production run is flagged (exit is not 0)" test "$PROD" -ne 0
check "the evidence records the write steps as failed" grep -q '"fail"' "$WORK/evidence-prod/evidence.json"
check "the evidence says the write was refused" \
  grep -q 'write to a production environment' "$WORK/evidence-prod/evidence.json"
check "the production database was never written" sh -c "test ! -s \"$WORK/qualification-production.db\""

echo
echo "evidence of the clean run: $EV"
echo "fingerprint:               $("$RIGEL" protocol verify "$EV" 2>&1 | sed -n 's/^fingerprint: *//p')"
echo "dry-run report (for the manual step): $DRY/report.html"
echo
if [ "$fails" -eq 0 ]; then echo "QUALIFICATION PASSED"; else echo "QUALIFICATION FAILED: $fails check(s)"; fi
exit "$fails"
