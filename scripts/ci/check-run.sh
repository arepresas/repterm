#!/usr/bin/env bash
# Publish agent-review / agent-fix-review progress as GitHub Check Runs.
#
# The helper is independent from the workflow YAML so maintainers can wire the
# protected .github/workflows/* files without giving agents edit access to CI.
# Call `start` after the trusted PR head SHA is resolved and `finish` from an
# `if: always()` step. The PR head SHA comes from trusted workflow metadata or
# `gh pr view`; PR code is never read or checked out here.
#
# SECURITY: invoke a trusted copy. In a job that later checks out PR code, copy
# this file to $RUNNER_TEMP before that checkout and call the copy from the
# always step. See docs/AGENTS-OPS.md.
#
# Usage:
#   check-run.sh start  --name agent-review (--head-sha SHA | --pr NUMBER) [...]
#   check-run.sh finish --name agent-review --conclusion success [...]
#
# See docs/AGENTS-OPS.md for workflow snippets.
set -euo pipefail

prog="$(basename -- "$0")"
err() { printf '%s: %s\n' "$prog" "$*" >&2; }
die() { err "$*"; exit 1; }

usage() {
  cat <<'EOF'
Publish agent review progress as GitHub Check Runs.

Usage:
  check-run.sh start --name NAME (--head-sha SHA | --pr NUMBER) [options]
  check-run.sh finish --name NAME --conclusion VALUE [options]

Start options:
  --status queued|in_progress   default: in_progress

Finish options:
  --conclusion VALUE            success|failure|cancelled|neutral|skipped|timed_out|action_required
  --check-run-id ID             id returned by start (or use --id-file)
  --require-check               fail when no id is available
  --soft-fail                   log an API failure but exit 0

Common options:
  --repo OWNER/REPO             default: $GITHUB_REPOSITORY
  --details-url URL             default: current Actions run URL
  --title TEXT                  check output title
  --summary TEXT                check output summary
  --text TEXT                   optional check output text
  --review-comment-url URL      appended to the summary
  --attempt N --max-attempts M  suffix the title with "attempt N/M"
  --id-file FILE                write/read the check run id
  -h, --help                    show this help
EOF
}

if [ "${1:-}" = "-h" ] || [ "${1:-}" = "--help" ]; then
  usage
  exit 0
fi

action="${1:-}"
[ -n "$action" ] || die "missing action (start|finish)"
shift || true
case "$action" in
  start | finish) ;;
  *) die "unknown action: $action (expected start or finish)" ;;
esac

command -v gh >/dev/null 2>&1 || die "gh is required"
command -v jq >/dev/null 2>&1 || die "jq is required"

name=""
repo="${GITHUB_REPOSITORY:-}"
head_sha=""
pr=""
status="in_progress"
details_url=""
title=""
summary=""
text=""
conclusion=""
review_comment_url=""
attempt=""
max_attempts=""
check_run_id=""
id_file=""
require_check=0
soft_fail=0
retries="${CHECK_RUN_RETRIES:-3}"
retry_delay="${CHECK_RUN_RETRY_DELAY:-2}"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --name) name="${2:-}"; shift 2 ;;
    --repo) repo="${2:-}"; shift 2 ;;
    --head-sha) head_sha="${2:-}"; shift 2 ;;
    --pr) pr="${2:-}"; shift 2 ;;
    --status) status="${2:-}"; shift 2 ;;
    --details-url) details_url="${2:-}"; shift 2 ;;
    --title) title="${2:-}"; shift 2 ;;
    --summary) summary="${2:-}"; shift 2 ;;
    --text) text="${2:-}"; shift 2 ;;
    --conclusion) conclusion="${2:-}"; shift 2 ;;
    --review-comment-url) review_comment_url="${2:-}"; shift 2 ;;
    --attempt) attempt="${2:-}"; shift 2 ;;
    --max-attempts) max_attempts="${2:-}"; shift 2 ;;
    --check-run-id) check_run_id="${2:-}"; shift 2 ;;
    --id-file) id_file="${2:-}"; shift 2 ;;
    --require-check) require_check=1; shift ;;
    --soft-fail) soft_fail=1; shift ;;
    -h | --help) usage; exit 0 ;;
    *) die "unknown option: $1" ;;
  esac
done

[ -n "$name" ] || die "--name is required"
[ -n "$repo" ] || die "--repo or GITHUB_REPOSITORY is required"
case "$repo" in
  */*) ;;
  *) die "invalid repository: $repo" ;;
esac

[[ "$retries" =~ ^[1-9][0-9]*$ ]] || retries=1
[[ "$retry_delay" =~ ^[0-9]+$ ]] || retry_delay=0

if [ -z "$details_url" ] && [ -n "${GITHUB_SERVER_URL:-}" ] &&
  [ -n "${GITHUB_RUN_ID:-}" ]; then
  details_url="$GITHUB_SERVER_URL/$repo/actions/runs/$GITHUB_RUN_ID"
fi

attempt_suffix=""
if [ -n "$attempt" ] || [ -n "$max_attempts" ]; then
  [ -n "$attempt" ] && [ -n "$max_attempts" ] ||
    die "--attempt and --max-attempts must be used together"
  [[ "$attempt" =~ ^[1-9][0-9]*$ ]] || die "invalid attempt: $attempt"
  [[ "$max_attempts" =~ ^[1-9][0-9]*$ ]] || die "invalid max attempts: $max_attempts"
  attempt_suffix=" (attempt $attempt/$max_attempts)"
fi

if [ "$action" = "finish" ]; then
  case "$conclusion" in
    success | failure | cancelled | neutral | skipped | timed_out | action_required) ;;
    *) die "invalid or missing conclusion: ${conclusion:-<empty>}" ;;
  esac
else
  [ -n "$conclusion" ] && die "--conclusion is only valid with finish"
  case "$status" in
    queued | in_progress) ;;
    *) die "invalid status: $status" ;;
  esac
fi

if [ -z "$id_file" ] && [ "$action" = "start" ]; then
  id_file="${RUNNER_TEMP:-/tmp}/check-run-${name}.id"
fi
if [ "$action" = "finish" ] && [ -z "$check_run_id" ] && [ -z "$id_file" ]; then
  id_file="${RUNNER_TEMP:-/tmp}/check-run-${name}.id"
fi

if [ -n "$review_comment_url" ]; then
  if [ -n "$summary" ]; then
    summary+=$'\n\n'"Review comment: $review_comment_url"
  else
    summary="Review comment: $review_comment_url"
  fi
fi

if [ "$action" = "start" ]; then
  [ -n "$title" ] || title="Agent check running${attempt_suffix}"
  [ -n "$summary" ] || summary="\`$name\` is running."
else
  [ -n "$title" ] || title="Agent check ${conclusion}${attempt_suffix}"
  [ -n "$summary" ] || summary="\`$name\` completed with conclusion \`$conclusion\`."
fi

if [ -n "$attempt_suffix" ] && [[ "$title" != *"$attempt_suffix"* ]]; then
  title+="$attempt_suffix"
fi

if [ "$action" = "start" ]; then
  if [ -z "$head_sha" ]; then
    [ -n "$pr" ] || die "start requires --head-sha or --pr"
    [[ "$pr" =~ ^[1-9][0-9]*$ ]] || die "invalid PR number: $pr"
    head_sha="$(gh pr view "$pr" --repo "$repo" --json headRefOid --jq .headRefOid)" ||
      die "could not resolve head SHA for PR #$pr"
  fi
  [[ "$head_sha" =~ ^[0-9a-fA-F]{40}$ || "$head_sha" =~ ^[0-9a-fA-F]{64}$ ]] ||
    die "invalid head SHA: $head_sha"
  head_sha="${head_sha,,}"
else
  if [ -z "$check_run_id" ] && [ -n "$id_file" ] && [ -s "$id_file" ]; then
    check_run_id="$(tr -dc '0-9' < "$id_file" | head -c 20)"
  fi
  if [ -z "$check_run_id" ]; then
    if [ "$require_check" -eq 1 ]; then
      die "no check run id (start step may have been skipped)"
    fi
    err "no check run id; start step was skipped or failed, nothing to complete"
    exit 0
  fi
  [[ "$check_run_id" =~ ^[1-9][0-9]*$ ]] || die "invalid check run id: $check_run_id"
fi

tmpdir="$(mktemp -d "${TMPDIR:-/tmp}/check-run.XXXXXX")"
trap 'rm -rf -- "$tmpdir"' EXIT
payload="$tmpdir/payload.json"
response="$tmpdir/response.json"
errfile="$tmpdir/error.txt"

if [ "$action" = "start" ]; then
  endpoint="repos/$repo/check-runs"
  method=POST
  jq -n \
    --arg name "$name" \
    --arg sha "$head_sha" \
    --arg status "$status" \
    --arg details "$details_url" \
    --arg title "$title" \
    --arg summary "$summary" \
    --arg text "$text" \
    '{
      name: $name,
      head_sha: $sha,
      status: $status
    }
    + (if $details != "" then {details_url: $details} else {} end)
    + (if ($title != "" or $summary != "" or $text != "") then
        {output: ({title: $title, summary: $summary}
          + (if $text != "" then {text: $text} else {} end))}
       else {} end)' > "$payload"
else
  endpoint="repos/$repo/check-runs/$check_run_id"
  method=PATCH
  jq -n \
    --arg conclusion "$conclusion" \
    --arg details "$details_url" \
    --arg title "$title" \
    --arg summary "$summary" \
    --arg text "$text" \
    '{
      status: "completed",
      conclusion: $conclusion
    }
    + (if $details != "" then {details_url: $details} else {} end)
    + (if ($title != "" or $summary != "" or $text != "") then
        {output: ({title: $title, summary: $summary}
          + (if $text != "" then {text: $text} else {} end))}
       else {} end)' > "$payload"
fi

attempt_no=0
while :; do
  attempt_no=$((attempt_no + 1))
  if gh api --method "$method" \
    -H "X-GitHub-Api-Version: 2026-03-10" \
    --input "$payload" "$endpoint" > "$response" 2> "$errfile"; then
    break
  fi
  if [ "$attempt_no" -ge "$retries" ]; then
    cat "$errfile" >&2 || true
    if [ "$soft_fail" -eq 1 ]; then
      err "API $method $endpoint failed after $attempt_no attempt(s); ignoring"
      exit 0
    fi
    die "API $method $endpoint failed after $attempt_no attempt(s)"
  fi
  err "API $method $endpoint failed (attempt $attempt_no/$retries); retrying"
  cat "$errfile" >&2 || true
  if [ "$retry_delay" -gt 0 ]; then
    sleep $((retry_delay * attempt_no))
  fi
done

if [ "$action" = "start" ]; then
  check_run_id="$(jq -r '.id // empty' "$response")"
  [[ "$check_run_id" =~ ^[1-9][0-9]*$ ]] || die "check run API returned no id"
  if [ -n "$id_file" ]; then
    printf '%s\n' "$check_run_id" > "$id_file"
  fi
  if [ -n "${GITHUB_OUTPUT:-}" ]; then
    printf 'check_run_id=%s\n' "$check_run_id" >> "$GITHUB_OUTPUT"
  fi
  printf 'Started check run %s (%s) on %s\n' "$name" "$check_run_id" "$head_sha"
else
  printf 'Completed check run %s (%s): %s\n' "$name" "$check_run_id" "$conclusion"
fi
