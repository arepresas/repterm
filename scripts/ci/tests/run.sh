#!/usr/bin/env bash
# Exercise scripts/ci/check-run.sh without network access.
#
# The cases use a stub `gh` so the create/update payloads, PR resolution, retry
# path, and no-op finish path stay deterministic.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping CI helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/ci/check-run.sh"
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

if command -v shellcheck >/dev/null 2>&1; then
  if shellcheck -x "$HELPER" "$ROOT"/scripts/ci/audit-report.sh "$ROOT"/scripts/ci/tests/*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

cat > "$TMP/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${GH_LOG:?GH_LOG must be set}"
args="$*"
case "$args" in
  "pr view "*)
    printf '%s\n' "${GH_PR_SHA:?GH_PR_SHA must be set}"
    ;;
  api*"check-runs"*)
    payload=""
    prev=""
    for arg in "$@"; do
      if [ "$prev" = "--input" ]; then payload="$arg"; fi
      prev="$arg"
    done
    [ -n "$payload" ] || { echo "missing --input" >&2; exit 1; }
    if [ "${GH_FAIL:-}" = "api" ]; then
      echo "gh: simulated API failure" >&2
      exit 1
    fi
    case "$args" in
      *"--method POST"*)
        cp "$payload" "${GH_POST_PAYLOAD:?}"
        printf '%s\n' '{"id":12345}'
        ;;
      *"--method PATCH"*)
        cp "$payload" "${GH_PATCH_PAYLOAD:?}"
        printf '%s\n' '{"id":12345}'
        ;;
      *)
        echo "unexpected api method: $args" >&2
        exit 1
        ;;
    esac
    ;;
  *)
    echo "unexpected gh call: $args" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$TMP/gh"

SHA="1111111111111111111111111111111111111111"
RC=0
OUTPUT=""

run() {
  local log="$1"
  shift
  export GH_LOG="$log"
  : > "$log"
  : > "$TMP/github-output"
  rm -f "$TMP/post.json" "$TMP/patch.json"
  set +e
  OUTPUT="$(
    PATH="$TMP:$PATH" \
      GITHUB_REPOSITORY="owner/repo" \
      GITHUB_SERVER_URL="https://github.com" \
      GITHUB_RUN_ID="999" \
      GITHUB_OUTPUT="$TMP/github-output" \
      RUNNER_TEMP="$TMP" \
      CHECK_RUN_RETRY_DELAY="0" \
      CHECK_RUN_RETRIES="${CHECK_RUN_RETRIES:-3}" \
      GH_PR_SHA="${GH_PR_SHA:-$SHA}" \
      GH_POST_PAYLOAD="$TMP/post.json" \
      GH_PATCH_PAYLOAD="$TMP/patch.json" \
      GH_FAIL="${GH_FAIL:-}" \
      bash "$HELPER" "$@" 2>&1
  )"
  RC=$?
  set -e
}

logged() {
  grep -Fq -- "$1" "$GH_LOG"
}

contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

unset GH_FAIL
unset CHECK_RUN_RETRIES

run "$TMP/start.log" start \
  --name agent-review \
  --head-sha "$SHA" \
  --title "Review running" \
  --summary "Trusted review is running." \
  --id-file "$TMP/id"
if [ "$RC" -eq 0 ] && [ "$(cat "$TMP/id")" = "12345" ] &&
  logged "--method POST" && logged "repos/owner/repo/check-runs"; then
  pass "start creates an in-progress check"
else
  fail "start creates an in-progress check (rc=$RC): $OUTPUT"
fi
if jq -e --arg sha "$SHA" '
  .name == "agent-review" and
  .head_sha == $sha and
  .status == "in_progress" and
  .details_url == "https://github.com/owner/repo/actions/runs/999" and
  .output.title == "Review running" and
  .output.summary == "Trusted review is running."
' "$TMP/post.json" >/dev/null 2>&1; then
  pass "start payload carries trusted SHA, run URL, and output"
else
  fail "start payload carries trusted SHA, run URL, and output"
fi
if grep -Fq "check_run_id=12345" "$TMP/github-output"; then
  pass "start publishes check_run_id to GITHUB_OUTPUT"
else
  fail "start publishes check_run_id to GITHUB_OUTPUT"
fi

run "$TMP/pr.log" start --name agent-review --pr 42 --id-file "$TMP/id"
if [ "$RC" -eq 0 ] && logged "pr view 42" && logged "--method POST" &&
  jq -e --arg sha "$SHA" '.head_sha == $sha' "$TMP/post.json" >/dev/null 2>&1; then
  pass "start resolves the PR head SHA via gh pr view"
else
  fail "start resolves the PR head SHA via gh pr view (rc=$RC): $OUTPUT"
fi

run "$TMP/missing.log" start --name agent-review
if [ "$RC" -ne 0 ] && ! logged "--method POST"; then
  pass "start without SHA or PR fails before the API call"
else
  fail "start without SHA or PR fails before the API call (rc=$RC): $OUTPUT"
fi

run "$TMP/badsha.log" start --name agent-review --head-sha not-a-sha
if [ "$RC" -ne 0 ] && ! logged "--method POST"; then
  pass "start rejects an invalid head SHA"
else
  fail "start rejects an invalid head SHA (rc=$RC): $OUTPUT"
fi

printf '12345\n' > "$TMP/id"
run "$TMP/finish.log" finish \
  --name agent-review \
  --conclusion failure \
  --title "Verdict: Request changes" \
  --summary "Important findings remain." \
  --review-comment-url "https://github.com/owner/repo/pull/42#issuecomment-1" \
  --id-file "$TMP/id"
if [ "$RC" -eq 0 ] && logged "--method PATCH" &&
  logged "repos/owner/repo/check-runs/12345"; then
  pass "finish completes the check"
else
  fail "finish completes the check (rc=$RC): $OUTPUT"
fi
if jq -e '
  .status == "completed" and
  .conclusion == "failure" and
  .output.title == "Verdict: Request changes" and
  (.output.summary | contains("issuecomment-1"))
' "$TMP/patch.json" >/dev/null 2>&1; then
  pass "finish payload carries conclusion and review link"
else
  fail "finish payload carries conclusion and review link"
fi

run "$TMP/finish-id.log" finish --name agent-review --check-run-id 67890 \
  --conclusion cancelled --title "Verdict: Cancelled"
if [ "$RC" -eq 0 ] && logged "repos/owner/repo/check-runs/67890" &&
  jq -e '.conclusion == "cancelled"' "$TMP/patch.json" >/dev/null 2>&1; then
  pass "finish accepts an explicit check run id"
else
  fail "finish accepts an explicit check run id (rc=$RC): $OUTPUT"
fi

run "$TMP/noid.log" finish --name agent-review --conclusion success --id-file "$TMP/missing-id"
if [ "$RC" -eq 0 ] && ! logged "--method PATCH" &&
  contains "$OUTPUT" "nothing to complete"; then
  pass "finish is a no-op when start was skipped"
else
  fail "finish is a no-op when start was skipped (rc=$RC): $OUTPUT"
fi

run "$TMP/require.log" finish --name agent-review --conclusion success \
  --id-file "$TMP/missing-id" --require-check
if [ "$RC" -ne 0 ] && ! logged "--method PATCH"; then
  pass "finish --require-check fails when start was skipped"
else
  fail "finish --require-check fails when start was skipped (rc=$RC): $OUTPUT"
fi

printf '12345\n' > "$TMP/id"
run "$TMP/badconc.log" finish --name agent-review --conclusion nope --id-file "$TMP/id"
if [ "$RC" -ne 0 ] && ! logged "--method PATCH"; then
  pass "finish rejects an invalid conclusion"
else
  fail "finish rejects an invalid conclusion (rc=$RC): $OUTPUT"
fi

run "$TMP/attempt.log" start --name agent-fix-review --head-sha "$SHA" \
  --attempt 2 --max-attempts 5 --id-file "$TMP/id"
if [ "$RC" -eq 0 ] &&
  jq -e '.output.title | contains("attempt 2/5")' "$TMP/post.json" >/dev/null 2>&1; then
  pass "attempt N/M is included in the title"
else
  fail "attempt N/M is included in the title (rc=$RC): $OUTPUT"
fi

export GH_FAIL=api
export CHECK_RUN_RETRIES=2
run "$TMP/fail.log" start --name agent-review --head-sha "$SHA" --id-file "$TMP/id"
ATTEMPTS="$(grep -c -- "--method POST" "$GH_LOG" || true)"
if [ "$RC" -ne 0 ] && [ "$ATTEMPTS" -eq 2 ]; then
  pass "start retries transient API failures"
else
  fail "start retries transient API failures (rc=$RC, attempts=$ATTEMPTS): $OUTPUT"
fi

export CHECK_RUN_RETRIES=1
printf '12345\n' > "$TMP/id"
run "$TMP/soft.log" finish --name agent-review --conclusion success \
  --id-file "$TMP/id" --soft-fail
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "ignoring"; then
  pass "finish --soft-fail does not fail the job"
else
  fail "finish --soft-fail does not fail the job (rc=$RC): $OUTPUT"
fi
unset GH_FAIL
unset CHECK_RUN_RETRIES

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All CI helper tests passed."
