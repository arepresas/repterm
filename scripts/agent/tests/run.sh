#!/usr/bin/env bash
# Exercise the agent helpers without network access.
#
# The lock-janitor cases use a stub `gh` and JANITOR_NOW so the 404,
# changed-SHA, and status-reset branches stay deterministic.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping agent helper tests"; exit 0; }
date -u -d '2020-01-01T00:00:00Z' +%s >/dev/null 2>&1 \
  || { echo "GNU date not available; skipping agent helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
JANITOR="$ROOT/scripts/agent/lock-janitor.sh"
TODO_RETRY="$ROOT/scripts/agent/todo-retry.sh"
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
  if shellcheck -x "$ROOT"/scripts/agent/*.sh "$ROOT"/scripts/agent/tests/*.sh; then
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
  *"git/matching-refs/agent-locks"*)
    printf '%s\n' "${GH_REFS:?GH_REFS must be set}"
    ;;
  *"git/commits/"*)
    printf '%s\n' "${GH_LOCK_DATE:?GH_LOCK_DATE must be set}"
    ;;
  *"git/ref/agent-locks/issue-"*)
    case "${GH_REF_MODE:-same}" in
      missing) echo "gh: HTTP 404: Not Found" >&2; exit 1 ;;
      changed) printf '%s\n' "2222222222222222222222222222222222222222" ;;
      *) printf '%s\n' "1111111111111111111111111111111111111111" ;;
    esac
    ;;
  *"-X PATCH"*"issues/"*)
    if [ "${GH_PATCH_MODE:-ok}" = "fail" ]; then
      echo "gh: status update failed" >&2
      exit 1
    fi
    printf '%s\n' "Todo"
    ;;
  *"issues/"*"/labels"*)
    if [ "${GH_LABELS_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 500: could not list labels" >&2
      exit 1
    fi
    if [ -n "${GH_LABELS:-}" ]; then
      printf '%s\n' "$GH_LABELS"
    fi
    ;;
  *issues/*state*)
    if [ "${GH_ISSUE_STATE:-open}" = "error" ]; then
      echo "gh: HTTP 500" >&2; exit 1
    fi
    printf '%s\n' "${GH_ISSUE_STATE:-open}"
    ;;
  *"-X DELETE"*"git/refs/agent-locks/"*)
    ;;
  *"issues/"*"comments"*)
    ;;
  *)
    echo "unexpected gh call: $args" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$TMP/gh"

REFS='[[{"ref":"refs/agent-locks/issue-65","object":{"sha":"1111111111111111111111111111111111111111"}}]]'
LOCK_DATE="2020-01-01T00:00:00Z"
NOW="1700000000"

contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

logged() {
  contains "$(cat "$GH_LOG")" "$1"
}

run_case() {
  local name="$1"
  local ref_mode="$2"
  local patch_mode="$3"
  local issue_state="${4:-open}"
  local labels="${5:-}"
  local labels_mode="${6:-ok}"

  export GH_LOG="$TMP/$name.log"
  : > "$GH_LOG"
  set +e
  OUTPUT="$(PATH="$TMP:$PATH" \
    GITHUB_REPOSITORY="owner/repo" \
    JANITOR_NOW="$NOW" \
    GH_REFS="$REFS" \
    GH_LOCK_DATE="$LOCK_DATE" \
    GH_REF_MODE="$ref_mode" \
    GH_PATCH_MODE="$patch_mode" \
    GH_ISSUE_STATE="$issue_state" \
    GH_LABELS="$labels" \
    GH_LABELS_MODE="$labels_mode" \
    bash "$JANITOR" 2>&1)"
  RC=$?
  set -e
}

run_case "missing" "missing" "ok"
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "disappeared while checking; skip"; then
  pass "missing lock is skipped"
else
  fail "missing lock is skipped (rc=$RC): $OUTPUT"
fi
if logged "-X DELETE" || logged "-X PATCH"; then
  fail "missing lock must not be deleted or reset"
else
  pass "missing lock is left alone"
fi

run_case "changed" "changed" "ok"
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "changed while checking; skip"; then
  pass "replaced lock is skipped"
else
  fail "replaced lock is skipped (rc=$RC): $OUTPUT"
fi
if logged "-X DELETE" || logged "-X PATCH"; then
  fail "replaced lock must not be deleted or reset"
else
  pass "replaced lock is left alone"
fi

run_case "reset" "same" "ok"
if [ "$RC" -eq 0 ] && logged "-X DELETE" && logged "-X PATCH" \
  && logged "status=Todo" && logged "has been reset to Todo"; then
  pass "stale lock is released and status reset"
else
  fail "stale lock is released and status reset (rc=$RC): $OUTPUT"
fi

run_case "needs-info" "same" "ok" "open" "needs-info"
if [ "$RC" -eq 0 ] && logged "-X DELETE" && ! logged "-X PATCH" \
  && logged "needs-info status left unchanged"; then
  pass "needs-info issue lock is released without a Todo reset"
else
  fail "needs-info issue lock is released without a Todo reset (rc=$RC): $OUTPUT"
fi

run_case "labels-error" "same" "ok" "open" "" "fail"
if [ "$RC" -eq 1 ] && logged "-X DELETE" && ! logged "-X PATCH" \
  && logged "Could not read labels"; then
  pass "label read failure leaves status unchanged"
else
  fail "label read failure leaves status unchanged (rc=$RC): $OUTPUT"
fi

run_case "reset-failed" "same" "fail"
if [ "$RC" -eq 1 ] && logged "-X PATCH" \
  && logged "Reset the issue status to Todo before"; then
  pass "failed status reset is reported"
else
  fail "failed status reset is reported (rc=$RC): $OUTPUT"
fi

run_case "closed" "same" "ok" "closed"
if [ "$RC" -eq 0 ] && logged "-X DELETE" && ! logged "-X PATCH" \
  && contains "$OUTPUT" "status left unchanged"; then
  pass "closed issue lock released without status reset"
else
  fail "closed issue lock released without status reset (rc=$RC): $OUTPUT"
fi

run_case "state-error" "same" "ok" "error"
if [ "$RC" -eq 1 ] && logged "-X PATCH"; then
  pass "state read failure still attempts reset"
else
  fail "state read failure still attempts reset (rc=$RC): $OUTPUT"
fi

mkdir -p "$TMP/todo-bin"
cat > "$TMP/todo-bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${GH_LOG:?GH_LOG must be set}"
args="$*"
case "$args" in
  *"issues/"*"/comments"*"-f body="*)
    if [ "${GH_COMMENT_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 500: could not post comment" >&2
      exit 1
    fi
    ;;
  *"issues/"*"/comments"*)
    if [ "${GH_COMMENTS_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 500: could not list comments" >&2
      exit 1
    fi
    printf '%s\n' "${GH_COMMENTS_JSON:-[[]]}"
    ;;
  *"-X DELETE"*"issues/"*"/labels/"*)
    ;;
  *"-X POST"*"issues/"*"/labels"*"agent:repro-confirmed"*)
    if [ "${GH_REPRO_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 500: could not add label" >&2
      exit 1
    fi
    ;;
  *"-X POST"*"issues/"*"/labels"*)
    ;;
  *"--slurp"*"issues/"*"/labels"*)
    if [ "${GH_LABELS_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 500: could not list labels" >&2
      exit 1
    fi
    if [ -n "${GH_LABELS:-}" ]; then
      printf '%s\n' "$GH_LABELS"
    fi
    ;;
  *"issues/"*"/labels"*)
    if [ -n "${GH_LABELS:-}" ]; then
      printf '%s\n' "$GH_LABELS"
    fi
    ;;
  *"-X DELETE"*"git/refs/agent-locks/"*)
    ;;
  *"-X PATCH"*"issues/"*)
    if [ "${GH_STATUS_MODE:-ok}" = "fail" ]; then
      echo "gh: status option not found" >&2
      exit 1
    fi
    printf '%s\n' "ok"
    ;;
  *"workflow run"*)
    if [ "${GH_DISPATCH_MODE:-ok}" = "fail" ]; then
      echo "gh: HTTP 403: Resource not accessible by integration" >&2
      exit 1
    fi
    ;;
  *)
    echo "unexpected gh call: $args" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$TMP/todo-bin/gh"

summary_contains() {
  contains "$(cat "$GITHUB_STEP_SUMMARY")" "$1"
}

run_todo_case() {
  local name="$1"
  shift
  export GH_LOG="$TMP/todo-$name.log"
  : > "$GH_LOG"
  export GITHUB_STEP_SUMMARY="$TMP/todo-$name-summary.md"
  : > "$GITHUB_STEP_SUMMARY"
  set +e
  OUTPUT="$(PATH="$TMP/todo-bin:$PATH" \
    GITHUB_REPOSITORY="owner/repo" \
    MAX_TODO_ATTEMPTS="${MAX_ATTEMPTS_TEST:-3}" \
    TODO_MARKER_AUTHOR="${TODO_MARKER_AUTHOR:-github-actions[bot]}" \
    METRICS_FILE="$TMP/todo-$name-metrics.json" \
    GH_COMMENTS_JSON="${GH_COMMENTS_JSON:-[[]]}" \
    GH_COMMENTS_MODE="${GH_COMMENTS_MODE:-ok}" \
    GH_COMMENT_MODE="${GH_COMMENT_MODE:-ok}" \
    GH_LABELS="${GH_LABELS:-}" \
    GH_LABELS_MODE="${GH_LABELS_MODE:-ok}" \
    GH_REPRO_MODE="${GH_REPRO_MODE:-ok}" \
    GH_STATUS_MODE="${GH_STATUS_MODE:-ok}" \
    GH_DISPATCH_MODE="${GH_DISPATCH_MODE:-ok}" \
    bash "$TODO_RETRY" "$@" 2>&1)"
  RC=$?
  set -e
}

# The publish job comments "OpenCode Go agent failed to publish", which must
# not consume the resolve retry budget. Only the exact marker line posted by a
# configured workflow identity counts; an untrusted commenter or a quoted
# marker cannot spend the budget. Both the GITHUB_TOKEN and PAT identities count.
GH_COMMENTS_JSON='[[{"user":{"login":"github-actions[bot]"},"body":"broken\n<!-- agent-todo-failed -->"},{"user":{"login":"github-actions[bot]"},"body":"OpenCode Go agent failed to publish: denied"},{"user":{"login":"github-actions[bot]"},"body":"again\n<!-- agent-todo-failed -->"},{"user":{"login":"agent-pat-bot"},"body":"publish\n<!-- agent-todo-failed -->"},{"user":{"login":"github-actions[bot]"},"body":"quoted marker <!-- agent-todo-failed --> in prose"},{"user":{"login":"random-user"},"body":"<!-- agent-todo-failed -->"}]]'
TODO_MARKER_AUTHOR='github-actions[bot], agent-pat-bot'
run_todo_case "count" count --issue 65
unset TODO_MARKER_AUTHOR
if [ "$RC" -eq 0 ] && [ "$OUTPUT" = "3" ]; then
  pass "todo retry counts only exact trusted failure markers"
else
  fail "todo retry counts only exact trusted failure markers (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_MODE=fail
run_todo_case "count-fail" fail --issue 65 --reason "validation failed"
GH_COMMENTS_MODE=ok
if [ "$RC" -eq 1 ] \
  && logged "labels[]=agent:stuck" \
  && logged "status=stuck" \
  && logged "git/refs/agent-locks/issue-65" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "parking to avoid an uncounted retry" \
  && summary_contains "#65: count failed, parked for human"; then
  pass "todo retry parks when the failure count cannot be read"
else
  fail "todo retry parks when the failure count cannot be read (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS=''
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "retry" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=agent:failed" \
  && logged "OpenCode Go agent failed: validation failed" \
  && logged "<!-- agent-todo-failed -->" \
  && logged "git/refs/agent-locks/issue-65" \
  && logged "status=Todo" \
  && logged "workflow run agent-todo.yml"; then
  pass "todo retry below the cap re-queues and dispatches"
else
  fail "todo retry below the cap re-queues and dispatches (rc=$RC): $OUTPUT"
fi
if summary_contains "#65: attempt 1/3 - retry queued"; then
  pass "todo retry below the cap writes the summary"
else
  fail "todo retry below the cap writes the summary"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS='[{"name":"bug"}]'
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "bug-retry" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=agent:failed" \
  && logged "labels[]=agent:repro-confirmed" \
  && logged "workflow run agent-todo.yml"; then
  pass "todo retry restores the bug repro handoff before dispatching"
else
  fail "todo retry restores the bug repro handoff before dispatching (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS='[{"name":"bug"}]'
GH_LABELS_MODE=ok
GH_REPRO_MODE=fail
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "bug-repro-fail" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 1 ] \
  && ! logged "status=Todo" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "unclaimable retry"; then
  pass "todo retry does not queue a bug when the repro label cannot be restored"
else
  fail "todo retry does not queue a bug when the repro label cannot be restored (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS='[{"name":"bug"}]'
GH_LABELS_MODE=fail
GH_REPRO_MODE=ok
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "bug-labels-fail" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 1 ] \
  && ! logged "status=Todo" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "Could not read labels on #65"; then
  pass "todo retry does not queue a bug when labels cannot be read"
else
  fail "todo retry does not queue a bug when labels cannot be read (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"},{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"}]]'
GH_LABELS='[{"name":"bug"}]'
GH_LABELS_MODE=ok
GH_REPRO_MODE=ok
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "cap" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=agent:stuck" \
  && logged "labels[]=agent:repro-confirmed" \
  && logged "OpenCode Go agent needs-human: validation failed" \
  && logged "status=stuck" \
  && ! logged "workflow run"; then
  pass "todo retry at the cap parks the issue without dispatching"
else
  fail "todo retry at the cap parks the issue without dispatching (rc=$RC): $OUTPUT"
fi
if summary_contains "#65: attempt 3/3 - needs human"; then
  pass "todo retry at the cap writes the summary"
else
  fail "todo retry at the cap writes the summary"
fi
if jq -e 'length == 1 and .[0].attempt == 3' "$TMP/todo-cap-metrics.json" >/dev/null 2>&1; then
  pass "todo retry records the cap attempt"
else
  fail "todo retry records the cap attempt"
fi

GH_COMMENTS_JSON='[[{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"},{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"}]]'
GH_LABELS=''
GH_STATUS_MODE=fail
GH_DISPATCH_MODE=ok
run_todo_case "cap-status-fail" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 1 ] \
  && logged "status=stuck" \
  && ! logged "status=In progress" \
  && contains "$OUTPUT" "Create the 'stuck' status option"; then
  pass "todo retry refuses to fall back when the stuck status is missing"
else
  fail "todo retry refuses to fall back when the stuck status is missing (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS=''
GH_STATUS_MODE=fail
GH_DISPATCH_MODE=ok
run_todo_case "status-fail" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 1 ] \
  && logged "status=Todo" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "Could not return #65 to Todo" \
  && summary_contains "#65: attempt 1/3 - retry blocked, manual repair needed"; then
  pass "todo retry reports a failed Todo reset instead of a queued retry"
else
  fail "todo retry reports a failed Todo reset instead of a queued retry (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS=''
GH_COMMENT_MODE=fail
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "comment-fail" fail --issue 65 --reason "validation failed"
GH_COMMENT_MODE=ok
if [ "$RC" -eq 1 ] \
  && logged "labels[]=agent:stuck" \
  && logged "status=stuck" \
  && logged "git/refs/agent-locks/issue-65" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "parking it instead of queueing an uncounted retry" \
  && summary_contains "#65: attempt 1/3 - comment failed, parked for human"; then
  pass "todo retry parks the issue when the failure comment cannot be recorded"
else
  fail "todo retry parks the issue when the failure comment cannot be recorded (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"},{"user":{"login":"github-actions[bot]"},"body":"<!-- agent-todo-failed -->"}]]'
GH_LABELS=''
GH_COMMENT_MODE=fail
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=ok
run_todo_case "cap-comment-fail" fail --issue 65 --reason "validation failed"
GH_COMMENT_MODE=ok
if [ "$RC" -eq 1 ] \
  && logged "labels[]=agent:stuck" \
  && logged "status=stuck" \
  && ! logged "workflow run" \
  && contains "$OUTPUT" "parking it instead of queueing an uncounted retry" \
  && summary_contains "#65: attempt 3/3 - comment failed, parked for human"; then
  pass "todo retry parks the issue when the cap comment cannot be recorded"
else
  fail "todo retry parks the issue when the cap comment cannot be recorded (rc=$RC): $OUTPUT"
fi

GH_COMMENTS_JSON='[[]]'
GH_LABELS=''
GH_STATUS_MODE=ok
GH_DISPATCH_MODE=fail
run_todo_case "dispatch-fail" fail --issue 65 --reason "validation failed"
if [ "$RC" -eq 0 ] \
  && logged "status=Todo" \
  && contains "$OUTPUT" "schedule remains the fallback"; then
  pass "todo retry keeps the issue queued when dispatch fails"
else
  fail "todo retry keeps the issue queued when dispatch fails (rc=$RC): $OUTPUT"
fi

# Triage tests live in their own file to keep the lock-janitor and retry
# fixtures together; run them from this shared entry point so `cargo test`
# exercises the intake gate too.
if bash "$ROOT/scripts/agent/tests/triage.sh"; then
  pass "triage helper"
else
  fail "triage helper"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

if ! bash "$ROOT/scripts/agent/tests/secfix.sh"; then
  fail "secfix helper tests"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All agent helper tests passed."
