#!/usr/bin/env bash
# Retry or park an agent-todo issue after a failed run.
#
# Usage:
#   scripts/agent/todo-retry.sh count --issue 65
#   scripts/agent/todo-retry.sh fail --issue 65 --reason "validation failed"
#
# The retry counter is the number of comments by the marker authors containing
# the exact marker line below. It needs no extra storage and survives across
# workflow runs. The legacy publish message does not contain the marker, so it
# cannot consume the budget, and another commenter cannot forge one.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
MAX_ATTEMPTS="${MAX_TODO_ATTEMPTS:-3}"
WORKFLOW="${TODO_WORKFLOW:-agent-todo.yml}"
MARKER='<!-- agent-todo-failed -->'
MARKER_AUTHORS="${TODO_MARKER_AUTHOR:-github-actions[bot]}"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

usage() {
  cat <<'EOF'
Usage: scripts/agent/todo-retry.sh count --issue N [--repo OWNER/REPO]
       scripts/agent/todo-retry.sh fail --issue N --reason TEXT [--repo OWNER/REPO]

Environment:
  GITHUB_REPOSITORY    Owner/repo when --repo is not supplied.
  MAX_TODO_ATTEMPTS    Attempt cap (default: 3).
  TODO_MARKER_AUTHOR   Comma-separated logins that own the failure marker
                       (default: github-actions[bot]).
  GH_TOKEN             Token used by `gh api` and `gh workflow run`.
  GITHUB_STEP_SUMMARY  Optional job summary path for the attempt line.

Below the cap, `fail` applies agent:failed, records the attempt, releases the
lock, returns the issue to Todo, and dispatches agent-todo.yml. At the cap it
applies agent:stuck, restores agent:repro-confirmed for bug issues, posts a
needs-human comment, sets status stuck, and does not dispatch. If the failure
comment itself cannot be recorded, `fail` parks the issue as agent:stuck/stuck
instead, because an unmarked attempt must not be retried without consuming
the cap.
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
  # shellcheck disable=SC2016 # $variables belong to the single-quoted jq filter, not the shell
  printf '%s' "$comments_json" \
    | jq -r --arg marker "$MARKER" --arg authors "$MARKER_AUTHORS" \
      '[add // [] | .[] | select(.user.login as $login | ($authors | split(",") | map(gsub("^\\s+|\\s+$"; "")) | index($login)) != null) | select((.body // "") | split("\n") | index($marker) != null)] | length'
}

if [ "$COMMAND" = "count" ]; then
  count_failures
  exit 0
fi

apply_label() {
  GITHUB_REPOSITORY="$REPO" "$SCRIPT_DIR/labels.sh" apply "$ISSUE" "$1" >/dev/null \
    || echo "::warning::Could not apply the agent:$1 label to #${ISSUE}" >&2
}

# labels.sh replaces every agent:* label, including the bug repro handoff the
# poll filter requires. Restore it so a dispatched bug retry can be claimed.
# A read or write failure is fatal for the retry path: queueing a bug without
# the handoff would leave it in Todo where the poll can never claim it.
restore_repro_label() {
  local labels
  labels="$(gh_api --paginate --slurp "repos/${REPO}/issues/${ISSUE}/labels")" \
    || { echo "::warning::Could not read labels on #${ISSUE}; bug repro label not restored" >&2; return 1; }
  [ -n "$labels" ] || return 0
  if printf '%s' "$labels" | jq -e 'any(.. | objects; .name == "bug")' >/dev/null 2>&1; then
    gh_api -X POST "repos/${REPO}/issues/${ISSUE}/labels" \
      -f 'labels[]=agent:repro-confirmed' >/dev/null \
      || { echo "::warning::Could not restore agent:repro-confirmed on #${ISSUE}" >&2; return 1; }
  fi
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
    -f body="$1" >/dev/null || return 1
}

# A failure comment that cannot be recorded carries no marker, so the attempt
# consumes no budget. Park the issue instead of leaving it In progress with
# the lock held, where the janitor could reset it into an uncounted loop.
park_unrecorded() {
  echo "::error::Could not record the failure comment on #${ISSUE}; parking it instead of queueing an uncounted retry." >&2
  apply_label stuck
  record_metrics stuck
  release_lock
  if ! set_status "stuck"; then
    echo "::error::Could not set #${ISSUE} to 'stuck'. Create the 'stuck' status option before enabling this helper; refusing to fall back to In progress." >&2
  fi
  STATUS_ERROR=1
  RESULT="attempt ${ATTEMPT}/${MAX_ATTEMPTS} - comment failed, parked for human"
}

dispatch_retry() {
  if ! gh workflow run "$WORKFLOW" --repo "$REPO" >/dev/null; then
    echo "::warning::Could not dispatch ${WORKFLOW} for #${ISSUE}; the 15-minute schedule remains the fallback." >&2
  fi
}

finish() {
  echo "#${ISSUE}: ${RESULT}"
  if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
    printf '#%s: %s\n' "$ISSUE" "$RESULT" >> "$GITHUB_STEP_SUMMARY"
  fi
  if ((STATUS_ERROR)); then
    exit 1
  fi
}

if ! COUNT="$(count_failures)"; then
  echo "::error::Could not count failure comments on #${ISSUE}; parking to avoid an uncounted retry." >&2
  apply_label stuck
  release_lock
  if ! set_status "stuck"; then
    echo "::error::Could not set #${ISSUE} to 'stuck'." >&2
  fi
  RESULT="count failed, parked for human"
  STATUS_ERROR=1
  finish
fi
ATTEMPT=$((COUNT + 1))
STATUS_ERROR=0

if ((ATTEMPT < MAX_ATTEMPTS)); then
  if post_comment "OpenCode Go agent failed: ${REASON}. Attempt ${ATTEMPT}/${MAX_ATTEMPTS}.

${MARKER}"; then
    apply_label failed
    record_metrics failed
    release_lock
    if ! restore_repro_label; then
      echo "::error::Could not restore the bug repro handoff on #${ISSUE}; leaving it In progress instead of queueing an unclaimable retry." >&2
      STATUS_ERROR=1
    elif set_status "Todo"; then
      dispatch_retry
    else
      echo "::warning::Could not return #${ISSUE} to Todo; the scheduled poll will not claim it until the status is fixed." >&2
      STATUS_ERROR=1
    fi
    if ((STATUS_ERROR)); then
      RESULT="attempt ${ATTEMPT}/${MAX_ATTEMPTS} - retry blocked, manual repair needed"
    else
      RESULT="attempt ${ATTEMPT}/${MAX_ATTEMPTS} - retry queued"
    fi
  else
    park_unrecorded
  fi
else
  ATTEMPT="$MAX_ATTEMPTS"
  if post_comment "OpenCode Go agent needs-human: ${REASON}. Retry cap reached (${MAX_ATTEMPTS}/${MAX_ATTEMPTS}).

${MARKER}"; then
    apply_label stuck
    # No dispatch follows, so a failed repro restore only needs to surface the
    # warning; do not let it skip the stuck transition and lock release.
    restore_repro_label || true
    record_metrics stuck
    release_lock
    if ! set_status "stuck"; then
      echo "::error::Could not set #${ISSUE} to 'stuck'. Create the 'stuck' status option before enabling this helper; refusing to fall back to In progress." >&2
      STATUS_ERROR=1
    fi
    RESULT="attempt ${MAX_ATTEMPTS}/${MAX_ATTEMPTS} - needs human"
  else
    park_unrecorded
  fi
fi

finish
