#!/usr/bin/env bash
# Retry or park an agent-todo issue after a failed run.
#
# Usage:
#   scripts/agent/todo-retry.sh count --issue 65
#   scripts/agent/todo-retry.sh fail --issue 65 --reason "validation failed"
#
# The retry counter is the number of issue comments containing the exact
# marker below. It needs no extra storage and survives across workflow runs.
# The publish job's "OpenCode Go agent failed to publish" message does not
# contain the marker, so publish failures never consume the resolve budget.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
MAX_ATTEMPTS="${MAX_TODO_ATTEMPTS:-3}"
WORKFLOW="${TODO_WORKFLOW:-agent-todo.yml}"
MARKER='<!-- agent-todo-failed -->'
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

usage() {
  cat <<'EOF'
Usage: scripts/agent/todo-retry.sh count --issue N [--repo OWNER/REPO]
       scripts/agent/todo-retry.sh fail --issue N --reason TEXT [--repo OWNER/REPO]

Environment:
  GITHUB_REPOSITORY    Owner/repo when --repo is not supplied.
  MAX_TODO_ATTEMPTS    Retry cap (default: 3).
  GH_TOKEN             Token used by `gh api` and `gh workflow run`.
  GITHUB_STEP_SUMMARY  Optional job summary path for the attempt line.

Below the cap, `fail` applies agent:failed, records the attempt, releases the
lock, returns the issue to Todo, and dispatches agent-todo.yml. At the cap it
applies agent:stuck, posts a needs-human comment, sets status stuck, and does
not dispatch.
EOF
}

die() {
  echo "todo-retry: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift

case "$COMMAND" in
  count|fail) ;;
  -h|--help) usage; exit 0 ;;
  *) die "unknown command: $COMMAND" ;;
esac

ISSUE=""
REASON=""
while (($#)); do
  case "$1" in
    --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
    --reason) need_value "$1" "${2:-}"; REASON="$2"; shift 2 ;;
    --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --repo OWNER/REPO"
[[ "$ISSUE" =~ ^[0-9]+$ ]] || die "--issue must be numeric"
[[ "$MAX_ATTEMPTS" =~ ^[0-9]+$ ]] || die "MAX_TODO_ATTEMPTS must be a positive integer"
((MAX_ATTEMPTS > 0)) || die "MAX_TODO_ATTEMPTS must be greater than zero"
if [ "$COMMAND" = "fail" ]; then
  [ -n "$REASON" ] || die "--reason is required for fail"
fi

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

count_failures() {
  local comments_json
  comments_json="$(gh_api --paginate --slurp "repos/${REPO}/issues/${ISSUE}/comments")" \
    || die "could not list comments on #${ISSUE}"
  printf '%s' "$comments_json" \
    | jq -r --arg marker "$MARKER" \
      '[add // [] | .[] | select((.body // "") | contains($marker))] | length'
}

if [ "$COMMAND" = "count" ]; then
  count_failures
  exit 0
fi

apply_label() {
  GITHUB_REPOSITORY="$REPO" "$SCRIPT_DIR/labels.sh" apply "$ISSUE" "$1" >/dev/null \
    || echo "::warning::Could not apply the agent:$1 label to #${ISSUE}" >&2
}

record_metrics() {
  "$SCRIPT_DIR/metrics.sh" record \
    --file "${METRICS_FILE:-agent-metrics.json}" \
    --issue "$ISSUE" --attempt "$ATTEMPT" --status "$1" >/dev/null \
    || echo "::warning::Could not record metrics for #${ISSUE}" >&2
}

release_lock() {
  gh_api -X DELETE "repos/${REPO}/git/refs/agent-locks/issue-${ISSUE}" >/dev/null \
    || echo "::warning::Could not release the agent lock for #${ISSUE}" >&2
}

set_status() {
  gh_api -X PATCH "repos/${REPO}/issues/${ISSUE}" \
    -f status="$1" --jq '.status.name' >/dev/null
}

post_comment() {
  gh_api "repos/${REPO}/issues/${ISSUE}/comments" \
    -f body="$1" >/dev/null || die "could not comment on #${ISSUE}"
}

dispatch_retry() {
  if ! gh workflow run "$WORKFLOW" --repo "$REPO" >/dev/null; then
    echo "::warning::Could not dispatch ${WORKFLOW} for #${ISSUE}; the 15-minute schedule remains the fallback." >&2
  fi
}

COUNT="$(count_failures)"
ATTEMPT=$((COUNT + 1))
STATUS_ERROR=0

if ((ATTEMPT <= MAX_ATTEMPTS)); then
  post_comment "OpenCode Go agent failed: ${REASON}. Attempt ${ATTEMPT}/${MAX_ATTEMPTS}. Retry queued.

${MARKER}"
  apply_label failed
  record_metrics failed
  release_lock
  if ! set_status "Todo"; then
    echo "::warning::Could not return #${ISSUE} to Todo; the scheduled poll will not claim it until the status is fixed." >&2
  fi
  dispatch_retry
  RESULT="attempt ${ATTEMPT}/${MAX_ATTEMPTS} - retry queued"
else
  post_comment "OpenCode Go agent needs-human: ${REASON}. Retry cap reached (${MAX_ATTEMPTS}/${MAX_ATTEMPTS}).

${MARKER}"
  apply_label stuck
  record_metrics stuck
  release_lock
  if ! set_status "stuck"; then
    echo "::error::Could not set #${ISSUE} to 'stuck'. Create the 'stuck' status option before enabling this helper; refusing to fall back to In progress." >&2
    STATUS_ERROR=1
  fi
  RESULT="attempt ${MAX_ATTEMPTS}/${MAX_ATTEMPTS} - needs human"
fi

echo "#${ISSUE}: ${RESULT}"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  printf '#%s: %s\n' "$ISSUE" "$RESULT" >> "$GITHUB_STEP_SUMMARY"
fi

if ((STATUS_ERROR)); then
  exit 1
fi
