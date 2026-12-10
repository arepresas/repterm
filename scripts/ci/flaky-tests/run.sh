#!/usr/bin/env bash
# Exercise scripts/ci/flaky.sh without network access.
#
# The rerun case uses a stub cargo binary so the command line, round count, and
# JUnit paths stay deterministic. The classification, history, comment, and
# quarantine cases use synthetic JUnit files and a temporary source file.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping flaky helper tests"; exit 0; }
command -v git >/dev/null 2>&1 || { echo "git not installed; skipping flaky helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/ci/flaky.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

FAIL=0

pass() {
  echo "ok - $*"
}

fail() {
  echo "not ok - $*" >&2
  FAIL=1
}

contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

if command -v shellcheck >/dev/null 2>&1; then
  if shellcheck -x "$HELPER" "$ROOT"/scripts/ci/flaky-tests/*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

mkdir -p "$TMP/junit"
cat > "$TMP/failed.txt" <<'EOF'
tests::flaky_one
tests::stable_one
tests::recovered_one
EOF

cat > "$TMP/junit/round-1.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::flaky_one" classname="repterm"><failure message="boom">x</failure></testcase>
<testcase name="tests::stable_one" classname="repterm"><failure message="boom">x</failure></testcase>
<testcase name="tests::recovered_one" classname="repterm"><failure message="boom">x</failure></testcase>
</testsuite></testsuites>
EOF
cat > "$TMP/junit/round-2.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::flaky_one" classname="repterm"><failure message="boom">x</failure></testcase>
<testcase name="tests::stable_one" classname="repterm"><failure message="boom">x</failure></testcase>
<testcase name="tests::recovered_one" classname="repterm"/>
</testsuite></testsuites>
EOF
cat > "$TMP/junit/round-3.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::flaky_one" classname="repterm"/>
<testcase name="tests::stable_one" classname="repterm"><failure message="boom">x</failure></testcase>
<testcase name="tests::recovered_one" classname="repterm"/>
</testsuite></testsuites>
EOF

cat > "$TMP/cargo-test.log" <<'EOF'
running 3 tests
test tests::flaky_one ... FAILED
test tests::stable_one ... FAILED
test tests::recovered_one ... FAILED
FAIL [   0.12s] repterm::tests tests::flaky_one
EOF
bash "$HELPER" failed --log "$TMP/cargo-test.log" --output "$TMP/extracted.txt"
if grep -Fq "tests::flaky_one" "$TMP/extracted.txt" &&
  grep -Fq "tests::stable_one" "$TMP/extracted.txt" &&
  grep -Fq "tests::recovered_one" "$TMP/extracted.txt"; then
  pass "failed extracts cargo test and nextest failure lines"
else
  fail "failed extracts cargo test and nextest failure lines"
fi
if grep -qx 'repterm::tests' "$TMP/extracted.txt"; then
  fail "failed emitted the nextest binary id instead of the test name"
else
  pass "failed ignored the nextest binary id"
fi

printf 'running 1 test\nFAIL [   0.05s] repterm::tests tests::only_nextest\n' > "$TMP/nextest-only.log"
bash "$HELPER" failed --log "$TMP/nextest-only.log" --output "$TMP/nextest-only.txt"
if grep -qx 'tests::only_nextest' "$TMP/nextest-only.txt" &&
  ! grep -qx 'repterm::tests' "$TMP/nextest-only.txt"; then
  pass "failed parses a nextest-only log by test name"
else
  fail "failed parses a nextest-only log by test name"
fi

printf 'TRY 2 FAIL [   0.03s] repterm::tests tests::retried\n' > "$TMP/try.log"
bash "$HELPER" failed --log "$TMP/try.log" --output "$TMP/try.txt"
if grep -qx 'tests::retried' "$TMP/try.txt" &&
  ! grep -qx 'repterm::tests' "$TMP/try.txt"; then
  pass "failed parses retried nextest lines by test name"
else
  fail "failed parses retried nextest lines by test name"
fi

mkdir -p "$TMP/retry-junit"
cat > "$TMP/retry-junit/round-1.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::flaky_retry" classname="repterm"><flakyFailure message="boom"/></testcase>
</testsuite></testsuites>
EOF
for round in 2 3; do
  printf '%s\n' '<testsuites><testsuite name="repterm"><testcase name="tests::flaky_retry" classname="repterm"/></testsuite></testsuites>' \
    > "$TMP/retry-junit/round-$round.xml"
done
printf '%s\n' 'tests::flaky_retry' > "$TMP/retry-failed.txt"
bash "$HELPER" classify --failed-tests "$TMP/retry-failed.txt" --junit-dir "$TMP/retry-junit" \
  --output "$TMP/retry-class.tsv"
if grep -Fq $'flaky\t1\t3\ttests::flaky_retry' "$TMP/retry-class.tsv"; then
  pass "classify treats a retried pass as flaky, not deterministic"
else
  fail "classify treats a retried pass as flaky, not deterministic"
fi

mkdir -p "$TMP/missing-junit"
cat > "$TMP/missing-junit/round-1.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::missing_case" classname="repterm"><failure message="boom">x</failure></testcase>
</testsuite></testsuites>
EOF
for round in 2 3; do
  printf '%s\n' '<testsuites><testsuite name="repterm"></testsuite></testsuites>' \
    > "$TMP/missing-junit/round-$round.xml"
done
printf '%s\n' 'tests::missing_case' > "$TMP/missing-failed.txt"
set +e
bash "$HELPER" classify --failed-tests "$TMP/missing-failed.txt" \
  --junit-dir "$TMP/missing-junit" --output "$TMP/missing-class.tsv" >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] && [ ! -s "$TMP/missing-class.tsv" ]; then
  pass "classify refuses to call a testcase missing from a round not-reproduced"
else
  fail "classify refuses to call a testcase missing from a round not-reproduced (rc=$RC)"
fi

mkdir -p "$TMP/always-retry-junit"
for round in 1 2 3; do
  cat > "$TMP/always-retry-junit/round-$round.xml" <<'EOF'
<testsuites><testsuite name="repterm">
<testcase name="tests::always_retries" classname="repterm"><flakyFailure message="boom"/></testcase>
</testsuite></testsuites>
EOF
done
printf '%s\n' 'tests::always_retries' > "$TMP/always-retry-failed.txt"
bash "$HELPER" classify --failed-tests "$TMP/always-retry-failed.txt" --junit-dir "$TMP/always-retry-junit" \
  --output "$TMP/always-retry-class.tsv"
if grep -Fq $'flaky\t3\t3\ttests::always_retries' "$TMP/always-retry-class.tsv"; then
  pass "classify keeps an every-round retried pass flaky"
else
  fail "classify keeps an every-round retried pass flaky"
fi

mkdir -p "$TMP/skipped-junit"
for round in 1 2 3; do
  cat > "$TMP/skipped-junit/round-$round.xml" <<'EOF'
<testsuites><testsuite name="repterm"><testcase name="tests::skipped_one" classname="repterm"><skipped/></testcase></testsuite></testsuites>
EOF
done
printf '%s\n' 'tests::skipped_one' > "$TMP/skipped-failed.txt"
set +e
bash "$HELPER" classify --failed-tests "$TMP/skipped-failed.txt" --junit-dir "$TMP/skipped-junit" \
  --output "$TMP/skipped-class.tsv" >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ]; then
  pass "classify refuses a skipped rerun instead of clearing it"
else
  fail "classify refuses a skipped rerun instead of clearing it (rc=$RC)"
fi

mkdir -p "$TMP/empty-junit"
bash "$HELPER" classify --failed-tests "$TMP/failed.txt" --junit-dir "$TMP/empty-junit" \
  --output "$TMP/empty-class.tsv" >/dev/null 2>&1 || true
if [ ! -s "$TMP/empty-class.tsv" ]; then
  pass "classify writes nothing for an empty run set"
else
  fail "classify writes nothing for an empty run set"
fi

printf '\x1b[1mtest colored::case ... FAILED\x1b[0m\n' > "$TMP/ansi.log"
bash "$HELPER" failed --log "$TMP/ansi.log" --output "$TMP/ansi.txt"
if grep -qx 'colored::case' "$TMP/ansi.txt"; then
  pass "failed strips ANSI escapes before parsing"
else
  fail "failed strips ANSI escapes before parsing"
fi

: > "$TMP/empty.log"
bash "$HELPER" failed --log "$TMP/empty.log" --output "$TMP/empty.txt"
if [ -s "$TMP/empty.txt" ]; then
  fail "failed writes nothing for a log without failures"
else
  pass "failed writes nothing for a log without failures"
fi

bash "$HELPER" classify --failed-tests "$TMP/failed.txt" --junit-dir "$TMP/junit" \
  --output "$TMP/classification.tsv"
if grep -Fq $'flaky\t2\t3\ttests::flaky_one' "$TMP/classification.tsv" &&
  grep -Fq $'flaky\t1\t3\ttests::recovered_one' "$TMP/classification.tsv" &&
  grep -Fq $'deterministic\t3\t3\ttests::stable_one' "$TMP/classification.tsv"; then
  pass "classify separates flaky, recovered, and deterministic tests"
else
  fail "classify separates flaky, recovered, and deterministic tests"
fi

bash "$HELPER" classify --failed-tests "$TMP/failed.txt" --junit-dir "$TMP/junit" \
  --format json --output "$TMP/classification.json"
if jq -e '
  length == 3
  and (map(select(.test == "tests::stable_one" and .status == "deterministic")) | length == 1)
  and (map(select(.test == "tests::flaky_one" and .status == "flaky" and .failures == 2)) | length == 1)
' "$TMP/classification.json" >/dev/null 2>&1; then
  pass "classify JSON output keeps status and failure counts"
else
  fail "classify JSON output keeps status and failure counts"
fi

bash "$HELPER" history import --file "$TMP/history.json" \
  --classification "$TMP/classification.tsv" --seed 42 --pr 80
bash "$HELPER" history summary --file "$TMP/history.json" --open 2 \
  --output "$TMP/summary.md"
if contains "$(cat "$TMP/summary.md")" "\`flaky: 2 open\`" &&
  contains "$(cat "$TMP/summary.md")" "66.7%" &&
  contains "$(cat "$TMP/summary.md")" "target <5%"; then
  pass "history summary renders the trend, rate, and badge"
else
  fail "history summary renders the trend, rate, and badge"
fi
if jq -e 'length == 3 and .[0].seed == "42" and .[0].pr == 80' "$TMP/history.json" >/dev/null 2>&1; then
  pass "history import records the seed and PR"
else
  fail "history import records the seed and PR"
fi

TOKEN="ghp_$(printf 'a%.0s' {1..32})"
printf 'running test\nAuthorization: Bearer %s\n{"password": "hunter2"}\n' "$TOKEN" > "$TMP/log.txt"
bash "$HELPER" comment --pr 80 --classification "$TMP/classification.tsv" \
  --log "$TMP/log.txt" --seed 1234 --junit-dir "$TMP/junit" \
  --dry-run --output "$TMP/comment.md" >/dev/null
COMMENT="$(cat "$TMP/comment.md")"
if contains "$COMMENT" "Deterministic failures (1)" &&
  contains "$COMMENT" "Flaky failures (2)" &&
  contains "$COMMENT" "Failing seed: \`1234\`" &&
  contains "$COMMENT" "RUST_BACKTRACE=1" &&
  contains "$COMMENT" "Authorization: Bearer [REDACTED]" &&
  ! contains "$COMMENT" "hunter2"; then
  pass "comment separates flaky and deterministic failures and redacts logs"
else
  fail "comment separates flaky and deterministic failures and redacts logs"
fi

printf 'running test\npanic: final line without a newline' > "$TMP/no-newline.log"
bash "$HELPER" comment --pr 80 --classification "$TMP/classification.tsv" \
  --log "$TMP/no-newline.log" --seed 1234 --dry-run \
  --output "$TMP/comment-no-newline.md" >/dev/null
if contains "$(cat "$TMP/comment-no-newline.md")" "panic: final line without a newline"; then
  pass "comment keeps the last log line when the log lacks a trailing newline"
else
  fail "comment drops the last log line when the log lacks a trailing newline"
fi

cat > "$TMP/sample.rs" <<'EOF'
#[test]
fn flaky_one() {
    assert!(true);
}
EOF
bash "$HELPER" quarantine --test tests::flaky_one --file "$TMP/sample.rs" \
  --issue 42 --dry-run >/dev/null 2> "$TMP/quarantine-dry.err"
if grep -Fq 'TODO(#42)' "$TMP/quarantine-dry.err" &&
  ! grep -Fq '#[ignore' "$TMP/sample.rs" &&
  ! find "$TMP" -name '*.quarantine.*' -print -quit | grep -q .; then
  pass "quarantine dry-run shows the TODO without editing the source"
else
  fail "quarantine dry-run shows the TODO without editing the source"
fi

bash "$HELPER" quarantine --test tests::flaky_one --file "$TMP/sample.rs" \
  --issue 42 --apply --no-pr >/dev/null 2>&1
if grep -Fq '#[ignore = "flaky: #42"]' "$TMP/sample.rs" &&
  grep -Fq 'TODO(#42)' "$TMP/sample.rs"; then
  pass "quarantine apply adds #[ignore] and the issue TODO"
else
  fail "quarantine apply adds #[ignore] and the issue TODO"
fi

bash "$HELPER" rerun --failed-tests "$TMP/failed.txt" --junit-dir "$TMP/dry-junit" \
  --rounds 3 --retries 3 --partition count:1/1 --seed 42 --dry-run \
  > "$TMP/rerun-dry.out"
if [ "$(grep -c 'cargo nextest run' "$TMP/rerun-dry.out")" -eq 3 ] &&
  grep -Fq -- '--retries 3 --partition count:1/1' "$TMP/rerun-dry.out" &&
  grep -Fq -- '--config-file' "$TMP/rerun-dry.out" &&
  grep -Fq -- '--profile flaky' "$TMP/rerun-dry.out"; then
  pass "rerun dry-run plans three nextest rounds with retries and partition"
else
  fail "rerun dry-run plans three nextest rounds with retries and partition"
fi

cat > "$TMP/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${CARGO_LOG:?CARGO_LOG must be set}"
config=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--config-file" ]; then
    config="$arg"
  fi
  prev="$arg"
done
[ -n "$config" ] || { echo "missing --config-file" >&2; exit 1; }
junit="$(sed -n 's/^path = "\(.*\)"$/\1/p' "$config" | head -n 1)"
[ -n "$junit" ] || { echo "missing junit path in config" >&2; exit 1; }
printf '%s\n' '<testsuites><testsuite name="repterm"><testcase name="tests::flaky_one" classname="repterm"/></testsuite></testsuites>' > "$junit"
EOF
chmod +x "$TMP/cargo"
mkdir -p "$TMP/fake-junit"
printf '%s\n' '<testsuites><testsuite name="stale"></testsuite></testsuites>' \
  > "$TMP/fake-junit/round-4.xml"
CARGO_LOG="$TMP/cargo.log" FLAKY_CARGO="$TMP/cargo" \
  bash "$HELPER" rerun --failed-tests "$TMP/failed.txt" \
  --junit-dir "$TMP/fake-junit" --rounds 3 --retries 3 \
  --partition count:1/1 --seed 42 >/dev/null 2>&1
if [ "$(wc -l < "$TMP/cargo.log")" -eq 3 ] &&
  [ -f "$TMP/fake-junit/round-1.xml" ] &&
  [ -f "$TMP/fake-junit/round-2.xml" ] &&
  [ -f "$TMP/fake-junit/round-3.xml" ] &&
  [ ! -f "$TMP/fake-junit/round-4.xml" ] &&
  grep -Fq -- 'test(=tests::flaky_one)' "$TMP/cargo.log" &&
  ! grep -Fq -- 'test(="' "$TMP/cargo.log"; then
  pass "rerun invokes cargo three times, keeps JUnit per round, and clears stale rounds"
else
  fail "rerun invokes cargo three times, keeps JUnit per round, and clears stale rounds"
fi

printf '%s\n' 'repterm::tests::flaky_one' > "$TMP/binary-failed.txt"
set +e
CARGO_LOG="$TMP/binary-cargo.log" FLAKY_CARGO="$TMP/cargo" \
  bash "$HELPER" run --failed-tests "$TMP/binary-failed.txt" \
  --junit-dir "$TMP/binary-junit" --history "$TMP/binary-history.json" \
  --rounds 1 --retries 0 --partition count:1/1 --seed 42 \
  --no-quarantine >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] &&
  [ -f "$TMP/binary-junit/round-1.xml" ] &&
  [ ! -s "$TMP/binary-history.json" ]; then
  pass "run with a binary-prefixed name fails closed instead of passing silently"
else
  fail "run with a binary-prefixed name fails closed instead of passing silently (rc=$RC)"
fi

cat > "$TMP/cargo-partial" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
config=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--config-file" ]; then
    config="$arg"
  fi
  prev="$arg"
done
junit="$(sed -n 's/^path = "\(.*\)"$/\1/p' "$config" | head -n 1)"
case "$junit" in
  *round-1.xml)
    printf '%s\n' '<testsuites><testsuite name="repterm"></testsuite></testsuites>' > "$junit"
    ;;
esac
EOF
chmod +x "$TMP/cargo-partial"
set +e
FLAKY_CARGO="$TMP/cargo-partial" \
  bash "$HELPER" rerun --failed-tests "$TMP/failed.txt" \
  --junit-dir "$TMP/partial-junit" --rounds 3 --retries 3 \
  --partition count:1/1 --seed 42 >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] &&
  [ -f "$TMP/partial-junit/round-1.xml" ] &&
  [ ! -f "$TMP/partial-junit/round-3.xml" ]; then
  pass "rerun refuses to classify when a requested round is missing"
else
  fail "rerun refuses to classify when a requested round is missing (rc=$RC)"
fi

set +e
bash "$HELPER" run --failed-tests "$TMP/failed.txt" --junit-dir "$TMP/junit" \
  --history "$TMP/run-history.json" --dry-run --no-quarantine >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 1 ]; then
  pass "run exits 1 when a deterministic failure remains"
else
  fail "run exits 1 when a deterministic failure remains (rc=$RC)"
fi

mkdir -p "$TMP/flaky-junit"
printf '%s\n' '<testsuites><testsuite name="repterm"><testcase name="tests::flaky_one" classname="repterm"/></testsuite></testsuites>' \
  > "$TMP/flaky-junit/round-1.xml"
printf '%s\n' '<testsuites><testsuite name="repterm"><testcase name="tests::flaky_one" classname="repterm"/></testsuite></testsuites>' \
  > "$TMP/flaky-junit/round-2.xml"
printf '%s\n' '<testsuites><testsuite name="repterm"><testcase name="tests::flaky_one" classname="repterm"/></testsuite></testsuites>' \
  > "$TMP/flaky-junit/round-3.xml"
printf '%s\n' 'tests::flaky_one' > "$TMP/flaky-only.txt"
set +e
bash "$HELPER" run --failed-tests "$TMP/flaky-only.txt" --junit-dir "$TMP/flaky-junit" \
  --history "$TMP/run-history.json" --dry-run --no-quarantine >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 0 ]; then
  pass "run exits 0 for a flaky-only failure so agent-fix-review is skipped"
else
  fail "run exits 0 for a flaky-only failure (rc=$RC)"
fi

: > "$TMP/step-summary.md"
  CARGO_LOG="$TMP/run-cargo.log" FLAKY_CARGO="$TMP/cargo" \
  GITHUB_REPOSITORY="" GITHUB_STEP_SUMMARY="$TMP/step-summary.md" \
  bash "$HELPER" run --failed-tests "$TMP/flaky-only.txt" \
  --junit-dir "$TMP/run-junit" --history "$TMP/run-summary-history.json" \
  --seed 42 --no-quarantine >/dev/null 2>&1
RC=$?
if [ "$RC" -eq 0 ] &&
  grep -Fq "Flaky test history" "$TMP/step-summary.md" &&
  grep -Fq "flaky: 0 open" "$TMP/step-summary.md" &&
  jq -e 'length == 1 and .[0].status == "not-reproduced" and .[0].test == "tests::flaky_one"' \
    "$TMP/run-summary-history.json" >/dev/null 2>&1; then
  pass "run records history and appends the trend to the job summary"
else
  fail "run records history and appends the trend to the job summary (rc=$RC)"
fi

# Stub `gh` so the write paths of `run --pr` and `run --on-main` are exercised
# without network access.
cat > "$TMP/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
all="$*"
printf '%s\n' "$all" >> "${GH_LOG:?GH_LOG must be set}"
if [[ "$all" == *"pr list"* ]]; then
  case "${GH_MODE:-}" in
    open-pr) printf '99\n'; exit 0 ;;
    fail-pr-list) exit 1 ;;
    *) printf '[]\n'; exit 0 ;;
  esac
elif [[ "$all" == *"/comments"* ]]; then
  printf '{}\n'
elif [[ "$all" == *"issues"* && "$all" == *"-X POST"* ]]; then
  printf '77\n'
elif [[ "$all" == *"search/issues"* ]]; then
  printf '0\n'
elif [[ "$all" == *"pr create"* ]]; then
  printf 'https://example.invalid/pr/1\n'
else
  printf '[]\n'
fi
EOF
chmod +x "$TMP/gh"

GH_LOG="$TMP/gh-pr.log" GITHUB_REPOSITORY="example/repo" \
  CARGO_LOG="$TMP/pr-cargo.log" FLAKY_CARGO="$TMP/cargo" PATH="$TMP:$PATH" \
  bash "$HELPER" run --failed-tests "$TMP/flaky-only.txt" \
  --junit-dir "$TMP/pr-junit" --history "$TMP/pr-history.json" \
  --seed 42 --pr 83 >/dev/null 2>&1
RC=$?
if [ "$RC" -eq 0 ] &&
  grep -Fq '/issues/83/comments' "$TMP/gh-pr.log"; then
  pass "run --pr posts the triage comment through gh"
else
  fail "run --pr posts the triage comment through gh (rc=$RC)"
fi

cat > "$TMP/cargo-flaky" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
config=""
prev=""
for arg in "$@"; do
  if [ "$prev" = "--config-file" ]; then
    config="$arg"
  fi
  prev="$arg"
done
junit="$(sed -n 's/^path = "\(.*\)"$/\1/p' "$config" | head -n 1)"
[ -n "$junit" ] || { echo "missing junit path in config" >&2; exit 1; }
cat > "$junit" <<'XML'
<testsuites><testsuite name="repterm">
XML
if [[ "$junit" == *round-1.xml ]]; then
  printf '%s\n' '<testcase name="tests::flaky_one" classname="repterm"><failure message="boom">x</failure></testcase>' >> "$junit"
else
  printf '%s\n' '<testcase name="tests::flaky_one" classname="repterm"/>' >> "$junit"
fi
printf '%s\n' '</testsuite></testsuites>' >> "$junit"
EOF
chmod +x "$TMP/cargo-flaky"

# Use a throwaway repo so quarantine never touches the real checkout.
QUARANTINE_REPO="$TMP/quarantine-repo"
mkdir -p "$QUARANTINE_REPO/scripts/ci" "$QUARANTINE_REPO/tests"
cp "$HELPER" "$QUARANTINE_REPO/scripts/ci/flaky.sh"
cat > "$QUARANTINE_REPO/tests/sample.rs" <<'EOF'
#[test]
fn flaky_one() {
    assert!(true);
}
EOF
git -C "$QUARANTINE_REPO" init --quiet
git -C "$QUARANTINE_REPO" -c user.name=test -c user.email=test@example.invalid add -A
git -C "$QUARANTINE_REPO" -c user.name=test -c user.email=test@example.invalid \
  commit -qm init
git init --bare --quiet "$TMP/quarantine-origin.git"
git -C "$QUARANTINE_REPO" remote add origin "$TMP/quarantine-origin.git"
git -C "$QUARANTINE_REPO" push -q -u origin HEAD:main
git -C "$QUARANTINE_REPO" fetch -q origin

set +e
GH_LOG="$TMP/gh-main.log" GITHUB_REPOSITORY="example/repo" GITHUB_REF_NAME=main \
  FLAKY_CARGO="$TMP/cargo-flaky" PATH="$TMP:$PATH" \
  bash "$QUARANTINE_REPO/scripts/ci/flaky.sh" run \
  --failed-tests "$TMP/flaky-only.txt" --junit-dir "$TMP/main-junit" \
  --history "$TMP/main-history.json" --seed 42 --on-main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 0 ] &&
  grep -Fq '#[ignore = "flaky: #77"]' "$QUARANTINE_REPO/tests/sample.rs" &&
  grep -Eq -- '-X PATCH repos/example/repo/issues/77' "$TMP/gh-main.log" &&
  grep -Fq 'Quarantine issue: #77' "$TMP/gh-main.log" &&
  grep -Fq 'pr create' "$TMP/gh-main.log" &&
  git -C "$TMP/quarantine-origin.git" rev-parse --verify --quiet \
    agent/quarantine-77 >/dev/null; then
  pass "run --on-main opens the flaky issue, updates its body, and opens the quarantine PR"
else
  fail "run --on-main opens the flaky issue and quarantine PR (rc=$RC)"
fi

# The quarantine branch now exists locally with #[ignore] but no open PR
# (the stub never reports one). Re-running --apply must push the branch and
# open the PR instead of reporting that nothing changed.
set +e
GH_LOG="$TMP/gh-recover.log" GITHUB_REPOSITORY="example/repo" PATH="$TMP:$PATH" \
  bash "$QUARANTINE_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --issue 77 --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 0 ] && grep -Fq 'pr create' "$TMP/gh-recover.log"; then
  pass "quarantine --apply recovers a missing PR from the existing branch"
else
  fail "quarantine --apply recovers a missing PR from the existing branch (rc=$RC)"
fi

# Guard the destructive quarantine paths with a separate clean repo.
# (kept from upstream: fail-closed beats auto-recovery for shared branches)
GUARD_REPO="$TMP/guard-repo"
mkdir -p "$GUARD_REPO/scripts/ci" "$GUARD_REPO/tests"
cp "$HELPER" "$GUARD_REPO/scripts/ci/flaky.sh"
cat > "$GUARD_REPO/tests/sample.rs" <<'EOF'
#[test]
fn flaky_one() {
    assert!(true);
}
EOF
git -C "$GUARD_REPO" init --quiet
git -C "$GUARD_REPO" -c user.name=test -c user.email=test@example.invalid add -A
git -C "$GUARD_REPO" -c user.name=test -c user.email=test@example.invalid commit -qm init
git init --bare --quiet "$TMP/guard-origin.git"
git -C "$GUARD_REPO" remote add origin "$TMP/guard-origin.git"
git -C "$GUARD_REPO" push -q -u origin HEAD:main
git -C "$GUARD_REPO" fetch -q origin
git -C "$GUARD_REPO" checkout -q -B main origin/main

reset_guard_repo() {
  git -C "$GUARD_REPO" checkout -q -f main
  git -C "$GUARD_REPO" reset -q --hard origin/main
  git -C "$GUARD_REPO" clean -qfd
}

set +e
GH_LOG="$TMP/gh-no-issue.log" GITHUB_REPOSITORY="" PATH="$TMP:$PATH" \
  bash "$GUARD_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] && ! grep -Fq '#[ignore' "$GUARD_REPO/tests/sample.rs"; then
  pass "quarantine --apply without --issue/GITHUB_REPOSITORY fails instead of editing locally"
else
  fail "quarantine --apply without --issue/GITHUB_REPOSITORY fails instead of editing locally (rc=$RC)"
fi

reset_guard_repo
printf '# user work\n' >> "$GUARD_REPO/tests/sample.rs"
set +e
GH_LOG="$TMP/gh-open-pr.log" GH_MODE=open-pr GITHUB_REPOSITORY="example/repo" \
  PATH="$TMP:$PATH" \
  bash "$GUARD_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --issue 77 --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 0 ] &&
  grep -Fq '# user work' "$GUARD_REPO/tests/sample.rs" &&
  ! grep -Fq '#[ignore' "$GUARD_REPO/tests/sample.rs"; then
  pass "quarantine keeps a dirty file intact when the PR is already open"
else
  fail "quarantine keeps a dirty file intact when the PR is already open (rc=$RC)"
fi

reset_guard_repo
set +e
GH_LOG="$TMP/gh-fail-pr.log" GH_MODE=fail-pr-list GITHUB_REPOSITORY="example/repo" \
  PATH="$TMP:$PATH" \
  bash "$GUARD_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --issue 77 --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] &&
  ! grep -Fq '#[ignore' "$GUARD_REPO/tests/sample.rs" &&
  ! git -C "$TMP/guard-origin.git" rev-parse --verify --quiet \
    agent/quarantine-77 >/dev/null; then
  pass "quarantine refuses to rewrite a branch when gh pr list fails"
else
  fail "quarantine refuses to rewrite a branch when gh pr list fails (rc=$RC)"
fi

reset_guard_repo
git -C "$GUARD_REPO" checkout -q -B agent/quarantine-77
printf '// human work\n' >> "$GUARD_REPO/tests/sample.rs"
git -C "$GUARD_REPO" -c user.name=test -c user.email=test@example.invalid \
  commit -qam human
HUMAN_SHA="$(git -C "$GUARD_REPO" rev-parse HEAD)"
git -C "$GUARD_REPO" push -q origin agent/quarantine-77
git -C "$GUARD_REPO" checkout -q -f main
git -C "$GUARD_REPO" branch -D agent/quarantine-77 >/dev/null
git -C "$GUARD_REPO" fetch -q origin
set +e
GH_LOG="$TMP/gh-existing-branch.log" GITHUB_REPOSITORY="example/repo" \
  PATH="$TMP:$PATH" \
  bash "$GUARD_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --issue 77 --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -ne 0 ] &&
  [ "$(git -C "$TMP/guard-origin.git" rev-parse agent/quarantine-77)" = "$HUMAN_SHA" ]; then
  pass "quarantine refuses to force-push over an existing remote branch"
else
  fail "quarantine refuses to force-push over an existing remote branch (rc=$RC)"
fi

# Fresh runner: the local branch is gone (ephemeral runner after a failed
# push), but origin still holds the quarantine edit. Recovery must fetch it.
git -C "$QUARANTINE_REPO" checkout --quiet main
git -C "$QUARANTINE_REPO" branch -D --quiet agent/quarantine-77
set +e
GH_LOG="$TMP/gh-recover-fresh.log" GITHUB_REPOSITORY="example/repo" PATH="$TMP:$PATH" \
  bash "$QUARANTINE_REPO/scripts/ci/flaky.sh" quarantine \
  --test tests::flaky_one --issue 77 --apply --base-ref main >/dev/null 2>&1
RC=$?
set -e
if [ "$RC" -eq 0 ] && grep -Fq 'pr create' "$TMP/gh-recover-fresh.log"; then
  pass "quarantine --apply recovers from the remote branch on a fresh checkout"
else
  fail "quarantine --apply recovers from the remote branch on a fresh checkout (rc=$RC)"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All flaky helper tests passed."
