#!/usr/bin/env bash
# Apply and remove the agent:* labels used for CI observability, and create
# the docs:drift label used by agent-docsync.
#
# Usage:
#   scripts/agent/labels.sh sync
#   scripts/agent/labels.sh apply 65 "In progress"
#   scripts/agent/labels.sh apply 66 in-review
#   scripts/agent/labels.sh remove 66
#
# The issue status remains the source of truth. These labels are mirrors for
# dashboards and for spotting work that is in progress, in review, failed, or
# stuck behind a stale lock.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"

usage() {
  cat <<'EOF'
Usage: scripts/agent/labels.sh sync
       scripts/agent/labels.sh apply NUMBER STATE
       scripts/agent/labels.sh remove NUMBER

States: Todo, In progress, In review, failed, stuck, closed.
Todo and closed remove all agent:* labels. Other states replace them with the
matching label. NUMBER may be an issue or a pull request.
EOF
}

die() {
  echo "labels: $*" >&2
  exit 2
}

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

label_for_state() {
  case "$(printf '%s' "$1" | tr '[:upper:]' '[:lower:]' | tr ' _' '--')" in
    in-progress|inprogress|progress) printf 'agent:in-progress' ;;
    in-review|inreview|review) printf 'agent:in-review' ;;
    failed|failure|error) printf 'agent:failed' ;;
    stuck|blocked) printf 'agent:stuck' ;;
    *) printf '' ;;
  esac
}

agent_labels() {
  local number="$1"
  gh_api --paginate --jq '.[] | .name | select(startswith("agent:"))' \
    "repos/${REPO}/issues/${number}/labels"
}

remove_agent_labels() {
  local number="$1"
  local label
  local labels
  labels="$(agent_labels "$number")" || die "could not list labels on #${number}"
  while IFS= read -r label; do
    [ -n "$label" ] || continue
    gh_api -X DELETE "repos/${REPO}/issues/${number}/labels/${label}" >/dev/null \
      || die "could not remove ${label} from #${number}"
  done <<< "$labels"
}

sync_labels() {
  gh label create 'agent:in-progress' --force \
    --color 'FBCA04' --description 'Agent is resolving this issue' >/dev/null
  gh label create 'agent:in-review' --force \
    --color '0E8A16' --description 'Agent opened a pull request for review' >/dev/null
  gh label create 'agent:failed' --force \
    --color 'D93F0B' --description 'Agent could not finish; manual action needed' >/dev/null
  gh label create 'agent:stuck' --force \
    --color 'B60205' --description 'Agent lock is stale or work is blocked' >/dev/null
  gh label create 'docs:drift' --force \
    --color 'FBCA04' --description 'Docs drift detected on a pull request' >/dev/null
  echo "Agent and docs labels are present."
}

if (($# < 1)); then
  usage
  exit 2
fi

case "$1" in
  sync)
    [ -n "$REPO" ] || die "set GITHUB_REPOSITORY"
    sync_labels
    ;;
  apply)
    (($# >= 2)) || die "apply needs NUMBER and STATE"
    [ -n "$REPO" ] || die "set GITHUB_REPOSITORY"
    NUMBER="$2"
    STATE="${3:-}"
    [ -n "$STATE" ] || die "apply needs NUMBER and STATE"
    [[ "$NUMBER" =~ ^[0-9]+$ ]] || die "NUMBER must be numeric"
    LABEL="$(label_for_state "$STATE")"
    case "$(printf '%s' "$STATE" | tr '[:upper:] _' '[:lower:]--')" in
      todo|closed|in-progress|inprogress|progress|in-review|inreview|review|failed|failure|error|stuck|blocked) ;;
      *) die "unknown state: $STATE" ;;
    esac
    remove_agent_labels "$NUMBER"
    if [ -n "$LABEL" ]; then
      gh_api -X POST "repos/${REPO}/issues/${NUMBER}/labels" \
        -f "labels[]=${LABEL}" >/dev/null
      echo "Applied ${LABEL} to #${NUMBER}."
    else
      echo "Removed agent labels from #${NUMBER} (${STATE})."
    fi
    ;;
  remove)
    (($# >= 2)) || die "remove needs NUMBER"
    [ -n "$REPO" ] || die "set GITHUB_REPOSITORY"
    NUMBER="$2"
    [[ "$NUMBER" =~ ^[0-9]+$ ]] || die "NUMBER must be numeric"
    remove_agent_labels "$NUMBER"
    echo "Removed agent labels from #${NUMBER}."
    ;;
  -h|--help)
    usage
    ;;
  *)
    die "unknown command: $1"
    ;;
esac
