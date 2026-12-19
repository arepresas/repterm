#!/usr/bin/env bash
# Release stale refs/agent-locks/issue-N refs.
#
# agent-todo steals a lock after the 70-minute stale-lock threshold (4200s), but a run that dies
# before bookkeeping can still leave a ref behind. This janitor is meant for a
# daily schedule: it only touches refs older than the TTL (2 hours by default),
# releases them, and comments on the issue so the event is not silent.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
TTL_SECONDS="${LOCK_TTL_SECONDS:-7200}"
DRY_RUN=0
MARK_STUCK=0
API_VERSION="2026-03-10"

usage() {
  cat <<'EOF'
Usage: scripts/agent/lock-janitor.sh [--repo OWNER/REPO] [--ttl SECONDS]
                                     [--dry-run] [--mark-stuck]

Environment:
  GITHUB_REPOSITORY   Owner/repo when --repo is not supplied.
  LOCK_TTL_SECONDS    Age before a lock is stale (default: 7200).
  GH_TOKEN            Token used by `gh api` (required by gh).

The script lists refs under refs/agent-locks/issue-*, compares the lock commit
date with now, deletes stale refs, and comments on the matching issue. It never
touches other refs. With --dry-run it only prints what it would do.
EOF
}

die() {
  echo "lock-janitor: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

while (($#)); do
  case "$1" in
    --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
    --ttl) need_value "$1" "${2:-}"; TTL_SECONDS="$2"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --mark-stuck) MARK_STUCK=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --repo OWNER/REPO"
[[ "$TTL_SECONDS" =~ ^[0-9]+$ ]] || die "--ttl must be a non-negative integer"
((TTL_SECONDS > 0)) || die "--ttl must be greater than zero"

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

# Optional override for deterministic tests: JANITOR_NOW is an epoch second.
NOW_EPOCH="${JANITOR_NOW:-$(date -u +%s)}"
[[ "$NOW_EPOCH" =~ ^[0-9]+$ ]] || die "JANITOR_NOW must be an epoch second"

REFS_JSON="$(gh_api --paginate --slurp "repos/${REPO}/git/matching-refs/agent-locks")"
REFS_TSV="$(
  printf '%s' "$REFS_JSON" \
    | jq -r 'add // [] | .[] | select(.ref | test("^refs/agent-locks/issue-[0-9]+$")) | [.ref, .object.sha] | @tsv'
)"

STALE=0
RELEASED=0
ERRORS=0

while IFS=$'\t' read -r REF SHA; do
  [ -n "${REF:-}" ] || continue
  ISSUE="${REF##*-}"
  [[ "$ISSUE" =~ ^[0-9]+$ ]] || continue

  if ! LOCK_DATE="$(gh_api "repos/${REPO}/git/commits/${SHA}" --jq '.committer.date')"; then
    echo "::warning::Could not read lock commit ${SHA} for #${ISSUE}" >&2
    ERRORS=$((ERRORS + 1))
    continue
  fi
  if ! LOCK_EPOCH="$(date -u -d "$LOCK_DATE" +%s 2>/dev/null)"; then
    echo "::warning::Could not parse lock date ${LOCK_DATE} for #${ISSUE}" >&2
    ERRORS=$((ERRORS + 1))
    continue
  fi

  AGE=$((NOW_EPOCH - LOCK_EPOCH))
  if ((AGE < TTL_SECONDS)); then
    echo "Lock #${ISSUE} is ${AGE}s old (ttl ${TTL_SECONDS}s); keep"
    continue
  fi

  STALE=$((STALE + 1))
  AGE_MIN=$((AGE / 60))
  if ((DRY_RUN)); then
    echo "[dry-run] Would release ${REF} for #${ISSUE} (age ${AGE_MIN}m)"
    continue
  fi

  # The lock may have been stolen and replaced after the listing. Never delete
  # a ref whose SHA differs from the stale one we inspected. A 404 means the
  # lock vanished; any other read error must fail the run instead of hiding.
  if ! CURRENT_SHA="$(gh_api "repos/${REPO}/git/ref/agent-locks/issue-${ISSUE}" --jq '.object.sha' 2>&1)"; then
    case "$CURRENT_SHA" in
      *"HTTP 404"*|*"Not Found"*)
        echo "Lock #${ISSUE} disappeared while checking; skip"
        ;;
      *)
        echo "::warning::Could not read lock #${ISSUE}: ${CURRENT_SHA}" >&2
        ERRORS=$((ERRORS + 1))
        ;;
    esac
    continue
  fi
  if [ -z "$CURRENT_SHA" ]; then
    echo "::warning::Empty SHA while reading lock #${ISSUE}" >&2
    ERRORS=$((ERRORS + 1))
    continue
  fi
  if [ "$CURRENT_SHA" != "$SHA" ]; then
    echo "Lock #${ISSUE} changed while checking; skip"
    continue
  fi

  if ((MARK_STUCK)); then
    GITHUB_REPOSITORY="$REPO" "$SCRIPT_DIR/labels.sh" apply "$ISSUE" stuck >/dev/null \
      || echo "::warning::Could not add agent:stuck to #${ISSUE}" >&2
  fi

  if ! gh_api -X DELETE "repos/${REPO}/git/refs/agent-locks/issue-${ISSUE}" >/dev/null; then
    echo "::error::Could not release ${REF}" >&2
    ERRORS=$((ERRORS + 1))
    continue
  fi

  RELEASED=$((RELEASED + 1))
  if ! ISSUE_STATE="$(gh_api "repos/${REPO}/issues/${ISSUE}" --jq .state)"; then
    echo "::warning::Released #${ISSUE} but could not read issue state; attempting reset" >&2
    ERRORS=$((ERRORS + 1))
    ISSUE_STATE="open"
  fi
  RESET_NOTE="The issue status has been reset to Todo so the next run can claim it."
  if [ "$ISSUE_STATE" != "open" ]; then
    RESET_NOTE="Issue is ${ISSUE_STATE}; status left unchanged."
  elif ! LABELS="$(gh_api --paginate "repos/${REPO}/issues/${ISSUE}/labels" --jq '.[].name')"; then
    echo "::warning::Could not read labels on #${ISSUE}; leaving status unchanged" >&2
    ERRORS=$((ERRORS + 1))
    RESET_NOTE="Could not read labels; status left unchanged."
  elif printf '%s\n' "$LABELS" | grep -Fxq needs-info; then
    # A stale triage lock must not undo the triage gate. agent-todo has no
    # needs-info filter, so returning the issue to Todo would let it be claimed.
    RESET_NOTE="Triage lock released; needs-info label left in place and status unchanged."
  elif ! gh_api -X PATCH "repos/${REPO}/issues/${ISSUE}" -f status="Todo" --jq .status.name >/dev/null; then
    echo "::warning::Released #${ISSUE} but could not return status to Todo" >&2
    ERRORS=$((ERRORS + 1))
    RESET_NOTE="Reset the issue status to Todo before the next run can claim it."
  fi
  COMMENT="Agent lock for #${ISSUE} was ${AGE_MIN} minutes old (TTL $((TTL_SECONDS / 60)) minutes) and has been released by the lock janitor. ${RESET_NOTE}"
  if ! gh_api "repos/${REPO}/issues/${ISSUE}/comments" -f body="$COMMENT" >/dev/null; then
    echo "::warning::Released #${ISSUE} but could not post the janitor comment" >&2
    ERRORS=$((ERRORS + 1))
    continue
  fi
  echo "Released #${ISSUE} (age ${AGE_MIN}m): ${RESET_NOTE}"
done <<< "$REFS_TSV"

SUMMARY="Agent lock janitor: ${STALE} stale, ${RELEASED} released, ${ERRORS} error(s)."
echo "$SUMMARY"
if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
  printf '### %s\n\n' "$SUMMARY" >> "$GITHUB_STEP_SUMMARY"
fi

if ((ERRORS > 0)); then
  exit 1
fi
