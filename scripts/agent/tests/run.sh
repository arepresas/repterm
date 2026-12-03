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

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All agent helper tests passed."
