#!/usr/bin/env bash
# shellcheck disable=SC2016
# The single-quoted jq and awk programs intentionally reference their own
# variables such as $title and $0 instead of shell expansions.
#
# Read-only issue intake gate for the agent workflows.
#
# The helper classifies a new or edited issue, applies intake labels, and posts
# one comment. It never closes an issue and never sets the status to Todo.
# Low-level commands are available for tests and for tuning a decision:
# analyze, duplicates, prompt, publish, and run.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
MODEL="${MODEL_SELECTOR:-opencode-go/deepseek-v4.1-flash}"
PROMPT_TEMPLATE="${SCRIPT_DIR}/triage-prompt.md"
DUPLICATE_THRESHOLD="${TRIAGE_DUPLICATE_THRESHOLD:-0.55}"
TITLE_THRESHOLD="${TRIAGE_TITLE_THRESHOLD:-0.50}"
LOOKUP_SEVERITY="${TRIAGE_LOOKUP_SEVERITY:-0}"
AGENT_TIMEOUT="${TRIAGE_AGENT_TIMEOUT:-300}"
WORK_DIR=""
LOCK_ISSUE=""
LOCK_HELD=0

AREA_LABELS=(area:tabs area:git area:llm area:clipboard area:shell area:build area:other)

cleanup() {
  release_lock || true
  if [ -n "${WORK_DIR:-}" ] && [ -d "$WORK_DIR" ]; then
    rm -rf -- "$WORK_DIR"
  fi
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
Usage:
  scripts/agent/triage.sh analyze    --issue N --title TITLE
                                      [--body-file FILE | --body TEXT]
                                      [--labels CSV] [--candidates FILE]
  scripts/agent/triage.sh duplicates --issue N --title TITLE
                                      [--body-file FILE | --body TEXT]
                                      [--candidates FILE]
  scripts/agent/triage.sh prompt     --issue N --title TITLE
                                      [--body-file FILE | --body TEXT]
                                      [--labels CSV] [--candidates FILE]
                                      [--output FILE]
  scripts/agent/triage.sh publish    --issue N --title TITLE
                                      [--body-file FILE | --body TEXT]
                                      [--labels CSV] [--candidates FILE]
                                      [--dry-run]
  scripts/agent/triage.sh run        --issue N [--title TITLE]
                                      [--body-file FILE | --body TEXT]
                                      [--labels CSV] [--candidates FILE]
                                      [--skip-agent] [--dry-run]

Environment:
  GITHUB_REPOSITORY             Owner/repo used for gh calls.
  GH_TOKEN                      Token for trusted gh calls, never passed to
                                opencode.
  MODEL_SELECTOR                OpenCode model selector.
  TRIAGE_DUPLICATE_THRESHOLD    Minimum Dice score (default: 0.55).
  TRIAGE_TITLE_THRESHOLD        Minimum title Dice score (default: 0.50).
  TRIAGE_LOOKUP_SEVERITY        Set to 1 to look up a GHSA severity.
  TRIAGE_SKIP_DUPLICATES        Set to 1 to skip the gh search lookup.

The helper is deliberately one-way: it may add labels and one comment, but it
never closes an issue and never moves an issue to Todo.
EOF
}

die() {
  echo "triage: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

need_nonflag_value() {
  need_value "$1" "${2:-}"
  case "${2:-}" in
    -*) die "$1 needs a value" ;;
  esac
}

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

# Claim the same compare-and-swap ref agent-todo uses. `run` claims it before
# fetching the issue and holds it through the agent call, label writes, status
# read/PATCH, and comment, so a concurrent issues.opened claim either loses the
# ref or keeps triage from mutating the status.
lock_issue() {
  local issue="$1" base_sha="$2" tree lock_sha existing age age_epoch
  [ -n "$REPO" ] || return 0
  [ -n "$base_sha" ] || return 1
  if ! tree="$(gh_api "repos/${REPO}/git/commits/${base_sha}" --jq '.tree.sha' 2>/dev/null)"; then
    return 1
  fi
  if ! lock_sha="$(gh_api -X POST "repos/${REPO}/git/commits" \
      -f message="agent-triage-lock issue ${issue} run ${GITHUB_RUN_ID:-0}" \
      -f tree="$tree" --jq '.sha' 2>/dev/null)"; then
    return 1
  fi
  if ! gh_api -X POST "repos/${REPO}/git/refs" \
      -f ref="refs/agent-locks/issue-${issue}" \
      -f sha="$lock_sha" >/dev/null 2>&1; then
    existing="$(gh_api "repos/${REPO}/git/ref/agent-locks/issue-${issue}" --jq '.object.sha' 2>/dev/null || true)"
    if [ -z "$existing" ]; then
      return 1
    fi
    age="$(gh_api "repos/${REPO}/git/commits/${existing}" --jq '.committer.date' 2>/dev/null || true)"
    # Fail closed when the host date cannot parse the ISO timestamp (for
    # example a non-GNU date implementation without GNU coreutils) so triage never steals a lock.
    if [ -z "$age" ] || ! age_epoch="$(date -u -d "$age" +%s 2>/dev/null)"; then
      return 1
    fi
    if [ "$(( $(date +%s) - age_epoch ))" -lt 4200 ]; then
      return 1
    fi
    if ! gh_api -X PATCH "repos/${REPO}/git/refs/agent-locks/issue-${issue}" \
        -f sha="$lock_sha" -F force=true >/dev/null 2>&1; then
      return 1
    fi
  fi
  LOCK_ISSUE="$issue"
  LOCK_HELD=1
  return 0
}

release_lock() {
  [ "${LOCK_HELD:-0}" -eq 1 ] || return 0
  local issue="$LOCK_ISSUE"
  LOCK_HELD=0
  LOCK_ISSUE=""
  [ -n "$REPO" ] || return 0
  gh_api -X DELETE "repos/${REPO}/git/refs/agent-locks/issue-${issue}" >/dev/null 2>&1 || true
}

require_issue() {
  [[ "${1:-}" =~ ^[0-9]+$ ]] || die "--issue must be numeric"
}

ensure_workdir() {
  if [ -z "$WORK_DIR" ]; then
    WORK_DIR="$(mktemp -d "${TMPDIR:-/tmp}/triage.XXXXXX")"
  fi
}

lower() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

# Match a keyword as a whole token. Substring globs made "digit" and
# "register" select area:git because both contain the letters "git".
area_matches() {
  grep -Eqi -- "$2" <<< "$1"
}

trim() {
  local value="$1"
  value="${value#"${value%%[![:space:]]*}"}"
  value="${value%"${value##*[![:space:]]}"}"
  printf '%s' "$value"
}

# Redact common credential shapes from stdin. Agent notes can echo the issue
# text or a readable file, so the public comment must never contain a live
# token. Keep these patterns in sync with scripts/repro/repro.sh.
redact_stream() {
  sed -E \
    -e 's/github[_]pat_[A-Za-z0-9_]{20,}/[REDACTED]/g' \
    -e 's/gh[pousr]_[A-Za-z0-9]{20,}/[REDACTED]/g' \
    -e 's/(sk-(ant-)?)[A-Za-z0-9_-]{16,}/\1[REDACTED]/g' \
    -e 's/AKIA[0-9A-Z]{16}/[REDACTED]/g' \
    -e 's/([Bb][Ee][Aa][Rr][Ee][Rr][[:space:]]+)[A-Za-z0-9._~+\/=-]+/\1[REDACTED]/g' \
    -e 's/("[^"]*([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Tt][Oo][Kk][Ee][Nn]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy])[^"]*"[[:space:]]*:[[:space:]]*)"[^"]*"/\1"[REDACTED]"/g' \
    -e "s/(([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy]|[Aa][Cc][Cc][Ee][Ss][Ss][_-]?[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)(\"[^\"]*\"|'[^']*')/\1[REDACTED]/g" \
    -e 's/(([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy]|[Aa][Cc][Cc][Ee][Ss][Ss][_-]?[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's/([A-Z0-9_]*(KEY|TOKEN|SECRET|PASSWORD|PASSWD)[A-Z0-9_]*=)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's#(https?://)[^/@[:space:]]+@#\1[REDACTED]@#g' \
    -e 's/(--(token|password|api-key)[ =]+)[^[:space:]]+/\1[REDACTED]/g'
}

strip_title_prefix() {
  printf '%s' "$1" | sed -E 's/^[[:space:]]*\[[^]]+\]:?[[:space:]]*//'
}

# Return the body of an issue-form section. The heading match is
# case-insensitive so edits such as "Steps To Reproduce" still count.
section_value() {
  local file="$1" heading="$2"
  awk -v want="$heading" '
    function norm(value) {
      value = tolower(value)
      sub(/^[[:space:]]+/, "", value)
      sub(/[[:space:]]+$/, "", value)
      return value
    }
    /^###[[:space:]]/ {
      if (capture) {
        exit
      }
      heading = $0
      sub(/^###[[:space:]]*/, "", heading)
      capture = (norm(heading) == norm(want))
      next
    }
    capture { print }
  ' "$file"
}

section_first() {
  local file="$1" heading="$2"
  section_value "$file" "$heading" | awk '
    {
      line = $0
      sub(/^[[:space:]]+/, "", line)
      sub(/[[:space:]]+$/, "", line)
      if (line == "" || line ~ /^<!--/) {
        next
      }
      print line
      exit
    }
  '
}

has_section() {
  local file="$1" heading="$2"
  awk -v want="$heading" '
    function norm(value) {
      value = tolower(value)
      sub(/^[[:space:]]+/, "", value)
      sub(/[[:space:]]+$/, "", value)
      return value
    }
    /^###[[:space:]]/ {
      heading = $0
      sub(/^###[[:space:]]*/, "", heading)
      if (norm(heading) == norm(want)) {
        found = 1
        exit
      }
    }
    END { exit found ? 0 : 1 }
  ' "$file"
}

# Print the file without the named issue-form section, so title/body keyword
# inference is not influenced by the reporter's Area dropdown.
body_without_section() {
  local file="$1" heading="$2"
  awk -v want="$heading" '
    function norm(value) {
      value = tolower(value)
      sub(/^[[:space:]]+/, "", value)
      sub(/[[:space:]]+$/, "", value)
      return value
    }
    /^###[[:space:]]/ {
      heading = $0
      sub(/^###[[:space:]]*/, "", heading)
      skip = (norm(heading) == norm(want))
      if (skip) {
        next
      }
    }
    !skip { print }
  ' "$file"
}

# Print the area label inferred from text. The order is deliberate: specific
# matches win over generic ones.
infer_area() {
  local text="$1"
  if area_matches "$text" '(^|[^a-z0-9])(tabs?|pty)([^a-z0-9]|$)'; then
    printf 'area:tabs\n'
  elif area_matches "$text" '(^|[^a-z0-9])(git|github)([^a-z0-9]|$)'; then
    printf 'area:git\n'
  elif area_matches "$text" '(^|[^a-z0-9])(ai chat|litellm|llm)([^a-z0-9]|$)'; then
    printf 'area:llm\n'
  elif area_matches "$text" '(^|[^a-z0-9])(clipboard|osc 52)([^a-z0-9]|$)'; then
    printf 'area:clipboard\n'
  elif area_matches "$text" '(^|[^a-z0-9])(shell|zsh|bash)([^a-z0-9]|$)'; then
    printf 'area:shell\n'
  elif area_matches "$text" '(^|[^a-z0-9])(build|install|cargo)([^a-z0-9]|$)'; then
    printf 'area:build\n'
  else
    printf 'area:other\n'
  fi
}

is_blank_text() {
  local value
  value="$(printf '%s' "$1" \
    | sed -E 's/<!--[^>]*-->//g' \
    | tr -d '[:space:]')"
  case "$value" in
    ''|'_Noresponse_'|'Noresponse'|'None'|'N/A'|'NA') return 0 ;;
    *) return 1 ;;
  esac
}

field_missing() {
  local file="$1" heading="$2" value
  if ! has_section "$file" "$heading"; then
    return 0
  fi
  value="$(section_value "$file" "$heading")"
  is_blank_text "$value"
}

first_rx() {
  local pattern="$1" file="$2"
  grep -Eio "$pattern" "$file" 2>/dev/null | head -n 1 || true
}

advisory_id() {
  local file="$1"
  first_rx 'RUSTSEC-[0-9]{4}-[0-9]{4}' "$file" | tr '[:lower:]' '[:upper:]'
}

# Print "number<TAB>score<TAB>title<TAB>url" for the best duplicate candidate,
# or "none". The score is a conservative Dice overlap of title and body tokens.
find_duplicate() {
  local candidates_file="$1" title="$2" body_file="$3" issue="$4"
  if [ ! -s "$candidates_file" ]; then
    printf 'none\n'
    return 0
  fi
  jq -r \
    --arg title "$(strip_title_prefix "$title")" \
    --rawfile body "$body_file" \
    --arg issue "$issue" \
    --argjson threshold "$DUPLICATE_THRESHOLD" \
    --argjson title_threshold "$TITLE_THRESHOLD" '
      def tokens:
        ascii_downcase
        | gsub("[^a-z0-9]+"; " ")
        | split(" ")
        | map(select(length >= 3))
        | unique;
      def dice($a; $b):
        ($a | length) as $la
        | ($b | length) as $lb
        | if ($la + $lb) == 0 then 0
          else
            ([ $a[] as $x | select($b | index($x)) ] | length) as $intersection
            | (2 * $intersection) / ($la + $lb)
          end;
      (if type == "array" then .
       elif (.items? | type) == "array" then .items
       else [] end)
      | map(select(((.number // 0) | tostring) != $issue))
      | map(select((.pull_request? // null) == null))
      | map(. + {
          title_score: dice($title | tokens; ((.title // "") | tokens)),
          body_score: dice($body | tokens; ((.body // "") | tokens))
        })
      | map(. + { score: ((.title_score + .body_score) / 2) })
      | map(select(.title_score >= $title_threshold and .score >= $threshold))
      | sort_by(-.score, (.number // 0))
      | if length == 0 then "none"
        else .[0]
          | "\(.number)\t\((.score * 100 | round) / 100)\t\(.title // "")\t\(.url // "")"
        end
    ' "$candidates_file" 2>/dev/null || printf 'none\n'
}

# Populate the analysis globals from the issue text.
analyze_issue() {
  local title="$1" body_file="$2" labels="$3" candidates_file="$4"
  local body_text has_bug has_feature heading area_field area_keywords normalized
  local advisory ghsa lookup severity_line crate_line

  KIND="other"
  MISMATCH=0
  NEEDS_INFO=0
  MISSING=()
  SECURITY=0
  ADVISORY=""
  CRATE=""
  AFFECTED=""
  PATCHED=""
  SEVERITY=""
  SECURITY_HINT=""
  DUP_NUMBER=""
  DUP_SCORE=""
  DUP_TITLE=""
  DUP_URL=""

  body_text="$(cat "$body_file" 2>/dev/null || true)"
  normalized="$(lower "$title $labels $body_text")"

  has_bug=0
  for heading in "Steps to reproduce" "Expected behavior" "Actual behavior"; do
    if has_section "$body_file" "$heading"; then
      has_bug=1
    fi
  done
  has_feature=0
  for heading in "Problem / motivation" "Proposed solution" "Success criteria"; do
    if has_section "$body_file" "$heading"; then
      has_feature=1
    fi
  done

  case "$(lower "$title")" in
    \[bug\]*|bug:*) KIND="bug" ;;
    \[feature\]*|\[enhancement\]*|feature:*) KIND="feature" ;;
    *)
      if [ "$has_bug" -eq 1 ]; then
        KIND="bug"
      elif [ "$has_feature" -eq 1 ]; then
        KIND="feature"
      elif grep -Eq '(^|[^a-z])(bug|crash|panic|regression)([^a-z]|$)' <<< "$normalized"; then
        KIND="bug"
      elif grep -Eq '(^|[^a-z])(feature|enhancement|request)([^a-z]|$)' <<< "$normalized"; then
        KIND="feature"
      fi
      ;;
  esac

  if [ "$KIND" = "bug" ] && [ "$has_feature" -eq 1 ] && [ "$has_bug" -eq 0 ]; then
    MISMATCH=1
  elif [ "$KIND" = "feature" ] && [ "$has_bug" -eq 1 ] && [ "$has_feature" -eq 0 ]; then
    MISMATCH=1
  fi

  case "$KIND" in
    bug)
      for heading in \
        "Description" \
        "Steps to reproduce" \
        "Expected behavior" \
        "Actual behavior" \
        "Area" \
        "Operating system" \
        "Host terminal emulator" \
        "repterm version or commit"; do
        if field_missing "$body_file" "$heading"; then
          MISSING+=("$heading")
        fi
      done
      ;;
    feature)
      for heading in \
        "Problem / motivation" \
        "Proposed solution" \
        "Area" \
        "Success criteria"; do
        if field_missing "$body_file" "$heading"; then
          MISSING+=("$heading")
        fi
      done
      ;;
    *)
      if is_blank_text "$body_text"; then
        MISSING+=("Description")
      fi
      ;;
  esac

  if [ "$MISMATCH" -eq 1 ]; then
    NEEDS_INFO=1
  fi
  if [ "${#MISSING[@]}" -gt 0 ]; then
    NEEDS_INFO=1
  fi

  area_field="$(section_first "$body_file" "Area")"
  if is_blank_text "$area_field"; then
    AREA_LABEL="$(infer_area "$(lower "$title $body_text")")"
  else
    AREA_LABEL="$(infer_area "$(lower "$area_field")")"
    # Trust title keywords over a conflicting dropdown only when they point
    # at a specific area. Body text is ignored here so URLs, `cargo run`
    # snippets, or optional Shell sections do not override a correct Area.
    area_keywords="$(infer_area "$(lower "$title")")"
    if [ "$area_keywords" != "area:other" ] && [ "$area_keywords" != "$AREA_LABEL" ]; then
      AREA_LABEL="$area_keywords"
    fi
  fi

  advisory="$(advisory_id "$body_file")"
  if [ -z "$advisory" ]; then
    advisory="$(printf '%s' "$title" | grep -Eio 'RUSTSEC-[0-9]{4}-[0-9]{4}' | head -n 1 | tr '[:lower:]' '[:upper:]' || true)"
  fi
  if [ -n "$advisory" ]; then
    SECURITY=1
    ADVISORY="$advisory"
    crate_line="$(grep -iE '^[[:space:]]*-?[[:space:]]*(package|crate)[[:space:]]*:' "$body_file" 2>/dev/null | head -n 1 || true)"
    CRATE="$(printf '%s' "$crate_line" | sed -E 's/^[^:]*:[[:space:]]*//; s/[[:space:](].*$//' | tr -d '`' || true)"
    [[ "$CRATE" =~ ^[A-Za-z0-9_.-]+$ ]] || CRATE=""
    if [ -z "$CRATE" ]; then
      CRATE="$(printf '%s' "$body_text" | grep -Eio 'cargo update -p [A-Za-z0-9_.-]+' | head -n 1 | sed -E 's/.* -p //' || true)"
      [[ "$CRATE" =~ ^[A-Za-z0-9_.-]+$ ]] || CRATE=""
    fi
    AFFECTED="$(grep -iE '^[[:space:]]*(affected[[:space:]]+)?versions?[[:space:]]*:|^[[:space:]]*version[[:space:]]*:' "$body_file" 2>/dev/null | head -n 1 | sed -E 's/^[^:]*:[[:space:]]*//; s/[[:space:]]+$//' | tr -d '`' || true)"
    PATCHED="$(grep -iE '^[[:space:]]*(patched|fixed)[[:space:]]+(versions?|in)[[:space:]]*:' "$body_file" 2>/dev/null | head -n 1 | sed -E 's/^[^:]*:[[:space:]]*//; s/[[:space:]]+$//' | tr -d '`' || true)"
    local patched_version
    patched_version="$(printf '%s' "$PATCHED" | grep -Eo '[0-9]+(\.[0-9]+){1,3}' | head -n 1 || true)"
    if [ -n "$patched_version" ]; then
      PATCHED="$patched_version"
    fi
    if [ -n "$CRATE" ]; then
      if [ -n "$PATCHED" ]; then
        SECURITY_HINT="cargo update -p ${CRATE} --precise ${PATCHED}"
      else
        SECURITY_HINT="cargo update -p ${CRATE}"
      fi
    fi
    severity_line="$(grep -iE '^[[:space:]]*severity[[:space:]]*:' "$body_file" 2>/dev/null | head -n 1 | sed -E 's/^[^:]*:[[:space:]]*//; s/[[:space:]]+$//' | tr '[:upper:]' '[:lower:]' || true)"
    SEVERITY="$severity_line"
    ghsa="$(first_rx 'GHSA(-[0-9a-z]{4}){3}' "$body_file" | tr '[:lower:]' '[:upper:]')"
    if [ "$LOOKUP_SEVERITY" = "1" ] && [ -n "$ghsa" ]; then
      lookup="$(gh api "advisories/${ghsa}" \
        --jq '((.severity // "") + " " + ((.cvss.score // "") | tostring))' \
        2>/dev/null || true)"
      if [ -n "$(trim "$lookup")" ]; then
        SEVERITY="$(trim "$lookup")"
      fi
    fi
    if [ -z "$SEVERITY" ]; then
      SEVERITY="unknown"
    fi
  fi

  # The scheduled audit workflow opens "Dependency audit failed" with only a
  # run URL and the security label, so no advisory id is present. Treat that
  # as a security report, but keep the severity unknown and omit the crate/fix
  # hint until someone adds the advisory details.
  if [ "$SECURITY" -eq 0 ] \
    && printf '%s' "$labels" | tr ',' '\n' | tr -d '[:space:]' | grep -Fxq security; then
    SECURITY=1
    ADVISORY="security label (RUSTSEC id absent from body)"
    SEVERITY="${SEVERITY:-unknown}"
  fi

  if [ "$SECURITY" -eq 1 ]; then
    PRIORITY="P0"
  elif [ "$KIND" = "bug" ]; then
    if grep -Eq '(crash|panic|data loss|security|leak|freeze|hang|deadlock)' <<< "$normalized"; then
      PRIORITY="P1"
    else
      PRIORITY="P2"
    fi
  else
    PRIORITY="P3"
  fi

  local duplicate
  duplicate="$(find_duplicate "$candidates_file" "$title" "$body_file" "$ISSUE")"
  if [ "$duplicate" != "none" ]; then
    IFS=$'\t' read -r DUP_NUMBER DUP_SCORE DUP_TITLE DUP_URL <<< "$duplicate"
  fi
}

missing_summary() {
  local item
  if [ "${#MISSING[@]}" -eq 0 ]; then
    return 0
  fi
  for item in "${MISSING[@]}"; do
    printf -- '- [ ] %s\n' "$item"
  done
}

build_comment() {
  local output="$1" missing duplicate security mismatch agent_notes
  missing="$(missing_summary)"
  duplicate=""
  if [ -n "$DUP_NUMBER" ]; then
    duplicate="#${DUP_NUMBER}"
  fi
  security=""
  if [ "$SECURITY" -eq 1 ]; then
    security="1"
  fi
  mismatch=""
  if [ "$MISMATCH" -eq 1 ]; then
    mismatch="1"
  fi
  agent_notes=""
  if [ -n "${AGENT_NOTES:-}" ]; then
    # Truncate from a file: piping into `head -c` closes the pipe early and
    # raises SIGPIPE under pipefail for long agent notes.
    printf '%s' "$AGENT_NOTES" | redact_stream > "${WORK_DIR}/agent-notes.md"
    agent_notes="$(head -c 8000 "${WORK_DIR}/agent-notes.md")"
  fi

  jq -nr \
    --arg kind "$KIND" \
    --arg area "$AREA_LABEL" \
    --arg priority "$PRIORITY" \
    --arg missing "$missing" \
    --arg duplicate "$duplicate" \
    --arg duplicate_score "$DUP_SCORE" \
    --arg duplicate_title "$DUP_TITLE" \
    --arg mismatch "$mismatch" \
    --arg security "$security" \
    --arg advisory "$ADVISORY" \
    --arg crate "$CRATE" \
    --arg affected "$AFFECTED" \
    --arg patched "$PATCHED" \
    --arg severity "$SEVERITY" \
    --arg hint "$SECURITY_HINT" \
    --arg needs_info "$NEEDS_INFO" \
    --arg agent_notes "$agent_notes" '
      "## Agent triage\n\n" +
      "<!-- agent-triage -->\n\n" +
      "- Kind: `\($kind)`\n" +
      "- Area: `\($area)`\n" +
      "- Priority suggestion: `\($priority)`\n\n" +
      (if $mismatch == "1" then
        "### Template mismatch\n\nThe title and body use different issue templates. " +
        "Please move the report into the matching template instead of forcing it into the wrong form.\n\n"
      else "" end) +
      (if $needs_info == "1" then
        "### Needs info\n\n" +
        "This issue is missing required template fields. Fill the checklist below, " +
        "then let the repro gate or a maintainer move it forward. Triage never sets `Todo`.\n\n" +
        (if $missing == "" then "- [ ] Complete the missing template sections\n" else $missing end) +
        "\n"
      else "" end) +
      (if $duplicate != "" then
        "### Duplicate candidate\n\n" +
        "Duplicate of \($duplicate) (similarity \($duplicate_score)). " +
        (if $duplicate_title != "" then "Candidate title: \($duplicate_title). " else "" end) +
        "This issue was not closed; a maintainer confirms the link.\n\n"
      else "" end) +
      (if $security == "1" then
        "### Security\n\n" +
        "Advisory: `\($advisory)`\n\n" +
        (if $crate != "" then "Crate: `\($crate)`\n\n" else "" end) +
        (if $affected != "" then "Affected version: `\($affected)`\n\n" else "" end) +
        (if $patched != "" then "Patched version: `\($patched)`\n\n" else "" end) +
        "Severity: `\($severity)`\n\n" +
        (if $hint != "" then "Fix hint:\n\n```bash\n\($hint)\n```\n\n" else "" end)
      else "" end) +
      (if $agent_notes != "" then
        "<details><summary>Agent notes</summary>\n\n<pre>\n\($agent_notes | @html)\n</pre>\n\n</details>\n\n"
      else "" end) +
      "---\n_Read-only triage. No issue is closed and the status is never set to `Todo`._\n"
    ' > "$output"
}

write_summary() {
  local candidates_file="$1" elapsed="$2" count
  [ -n "${GITHUB_STEP_SUMMARY:-}" ] || return 0
  [ -w "${GITHUB_STEP_SUMMARY}" ] || return 0
  count="$(jq -r \
    'if type == "array" then length
     elif (.items? | type) == "array" then (.items | length)
     else 0 end' "$candidates_file" 2>/dev/null || printf '0')"
  {
    printf '### agent-triage\n\n'
    printf -- '- Issue: #%s\n' "$ISSUE"
    printf -- '- Latency: %ss\n' "$elapsed"
    printf -- '- Duplicate candidates: %s\n' "$count"
    printf -- '- Selected duplicate score: %s\n' "${DUP_SCORE:-none}"
    printf -- '- Needs info: %s\n' "$NEEDS_INFO"
    printf '\nDuplicate matches stay advisory until a maintainer confirms the label.\n'
  } >> "$GITHUB_STEP_SUMMARY"
}

print_analysis() {
  local missing_join="" duplicate_value
  if [ "${#MISSING[@]}" -gt 0 ]; then
    missing_join="$(printf '%s; ' "${MISSING[@]}")"
    missing_join="${missing_join%; }"
  fi
  duplicate_value="none"
  if [ -n "$DUP_NUMBER" ]; then
    duplicate_value="#${DUP_NUMBER} score=${DUP_SCORE} title=${DUP_TITLE}"
  fi
  printf 'issue=%s\n' "$ISSUE"
  printf 'kind=%s\n' "$KIND"
  printf 'template_mismatch=%s\n' "$MISMATCH"
  printf 'area=%s\n' "$AREA_LABEL"
  printf 'priority=%s\n' "$PRIORITY"
  printf 'needs_info=%s\n' "$NEEDS_INFO"
  printf 'missing=%s\n' "$missing_join"
  printf 'duplicate=%s\n' "$duplicate_value"
  printf 'security=%s\n' "$SECURITY"
  printf 'advisory=%s\n' "$ADVISORY"
  printf 'crate=%s\n' "$CRATE"
  printf 'affected=%s\n' "$AFFECTED"
  printf 'patched=%s\n' "$PATCHED"
  printf 'severity=%s\n' "$SEVERITY"
  printf 'hint=%s\n' "$SECURITY_HINT"
}

ensure_label() {
  local label="$1" color="$2" description="$3"
  gh label create "$label" --force --repo "$REPO" \
    --color "$color" --description "$description" >/dev/null 2>&1 || true
}

remove_label() {
  local issue="$1" label="$2" out
  if ! out="$(gh_api -X DELETE "repos/${REPO}/issues/${issue}/labels/${label}" 2>&1)"; then
    case "$out" in
      *"HTTP 404"*|*"Not Found"*) ;;
      *)
        echo "::warning::could not remove ${label} from #${issue}: ${out}" >&2
        return 1
        ;;
    esac
  fi
}

target_labels() {
  printf '%s\n' 'agent:triaged' "$AREA_LABEL"
  if [ "$NEEDS_INFO" -eq 1 ]; then
    printf '%s\n' 'needs-info'
  fi
  if [ -n "$DUP_NUMBER" ]; then
    printf '%s\n' 'duplicate'
  fi
  if [ "$SECURITY" -eq 1 ]; then
    printf '%s\n' 'security'
  fi
}

apply_triage_labels() {
  local issue="$1" label
  local -a desired=()
  while IFS= read -r label; do
    desired+=("$label")
  done < <(target_labels)

  ensure_label 'agent:triaged' '1D76DB' 'agent-triage classified this issue'
  ensure_label 'needs-info' 'D4C5F9' 'Triage needs more information before Todo'
  ensure_label 'duplicate' 'CFD3D7' 'Triage found a duplicate candidate'
  ensure_label 'security' 'B60205' 'Triage detected a security advisory'
  ensure_label 'area:tabs' 'C2E0C6' 'Tabs / PTY'
  ensure_label 'area:git' 'C2E0C6' 'Git and GitHub status bar'
  ensure_label 'area:llm' 'C2E0C6' 'AI chat / LiteLLM'
  ensure_label 'area:clipboard' 'C2E0C6' 'Clipboard (OSC 52)'
  ensure_label 'area:shell' 'C2E0C6' 'Shell setup'
  ensure_label 'area:build' 'C2E0C6' 'Build / install'
  ensure_label 'area:other' 'C2E0C6' 'Other area'

  # Replace the previous area label and clear the stale needs-info gate. Leave
  # duplicate and security to maintainers: they are advisory and a later edit
  # must not erase a confirmed link or a maintainer-applied security label.
  # Missing labels return 404, which is safe to ignore.
  for label in "${AREA_LABELS[@]}" needs-info; do
    if ! printf '%s\n' "${desired[@]}" | grep -Fxq "$label"; then
      remove_label "$issue" "$label" || return 1
    fi
  done

  for label in "${desired[@]}"; do
    gh_api -X POST "repos/${REPO}/issues/${issue}/labels" \
      -f "labels[]=${label}" >/dev/null || return 1
  done
}

publish_result() {
  local issue="$1" dry_run="$2" comment current base_sha acquired_here=0
  ensure_workdir
  comment="${WORK_DIR}/comment.md"
  build_comment "$comment"

  if [ "$dry_run" -eq 1 ]; then
    cat "$comment"
    printf '\nLabels: %s\n' "$(target_labels | paste -sd, -)"
    if [ "$NEEDS_INFO" -eq 1 ]; then
      printf 'Status: Backlog\n'
    else
      printf 'Status: unchanged\n'
    fi
    return 0
  fi

  [ -n "$REPO" ] || die "set GITHUB_REPOSITORY"

  if ! apply_triage_labels "$issue"; then
    die "could not apply triage labels to #${issue}; refusing to update status or post a comment"
  fi

  if [ "$NEEDS_INFO" -eq 1 ]; then
    # `run` already claimed the lock before fetching the issue. Only the
    # standalone `publish` command needs to claim it here.
    if [ "$LOCK_HELD" -ne 1 ]; then
      base_sha="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || true)"
      if [ -z "$base_sha" ] || ! lock_issue "$issue" "$base_sha"; then
        echo "::warning::Could not claim the agent lock for #${issue}; rolling back needs-info label" >&2
        remove_label "$issue" needs-info || true
      else
        acquired_here=1
      fi
    fi
    if [ "$LOCK_HELD" -eq 1 ]; then
      if ! current="$(gh_api "repos/${REPO}/issues/${issue}" \
        --jq '.status.name // ""' 2>/dev/null)"; then
        remove_label "$issue" needs-info || true
        die "could not read the status of #${issue}; refusing to publish"
      fi
      case "$current" in
        ""|Todo|Backlog)
          if [ "$current" != "Backlog" ]; then
            if ! gh_api -X PATCH "repos/${REPO}/issues/${issue}" \
                -f status=Backlog --jq '.status.name' >/dev/null; then
              remove_label "$issue" needs-info || true
              die "could not update #${issue} status to Backlog; refusing to post a comment"
            fi
          fi
          ;;
        *)
          echo "::warning::Issue #${issue} status is '${current}'; leaving it unchanged" >&2
          ;;
      esac
    fi
  fi

  if ! gh_api "repos/${REPO}/issues/${issue}/comments" \
      -F body=@"$comment" >/dev/null; then
    die "could not post the triage comment on #${issue}"
  fi

  if [ "$acquired_here" -eq 1 ]; then
    release_lock
  fi

  echo "Triaged #${issue}: kind=${KIND} area=${AREA_LABEL} needs_info=${NEEDS_INFO} duplicate=${DUP_NUMBER:-none} security=${SECURITY}."
}

write_prompt() {
  local output="$1" body_file="$2" candidates_file="$3"
  [ -s "$PROMPT_TEMPLATE" ] || die "missing prompt template: $PROMPT_TEMPLATE"
  printf '[]\n' > "${WORK_DIR}/empty-candidates.json"
  [ -n "$candidates_file" ] || candidates_file="${WORK_DIR}/empty-candidates.json"
  [ -s "$candidates_file" ] || printf '[]\n' > "$candidates_file"
  jq -nr \
    --arg repo "${REPO:-arepresas/repterm}" \
    --arg issue "$ISSUE" \
    --arg title "$TITLE" \
    --arg labels "${LABELS:-}" \
    --rawfile body "$body_file" \
    --rawfile candidates "$candidates_file" \
    --rawfile template "$PROMPT_TEMPLATE" \
    '$template
      | gsub("\\{\\{REPO\\}\\}"; $repo)
      | gsub("\\{\\{ISSUE\\}\\}"; $issue)
      | gsub("\\{\\{TITLE\\}\\}"; $title)
      | gsub("\\{\\{LABELS\\}\\}"; $labels)
      | gsub("\\{\\{BODY\\}\\}"; $body)
      | gsub("\\{\\{CANDIDATES\\}\\}"; $candidates)' > "$output"
}

agent_config() {
  local issue="$1"
  jq -nc \
    --arg model "$MODEL" \
    --arg sid "ses_agent_triage_${issue}" \
    '{
      "$schema": "https://opencode.ai/config.json",
      "model": $model,
      "providers": {
        "opencode-go": {
          "headers": {
            "x-opencode-session": $sid
          }
        }
      },
      "permissions": [
        {"action": "*", "resource": "*", "effect": "deny"},
        {"action": "external_directory", "resource": "*", "effect": "deny"},
        {"action": "read", "resource": "*", "effect": "allow"},
        {"action": "read", "resource": ".env*", "effect": "deny"},
        {"action": "read", "resource": "*.env*", "effect": "deny"},
        {"action": "glob", "resource": "*", "effect": "deny"},
        {"action": "grep", "resource": "*", "effect": "deny"}
      ]
    }'
}

run_agent() {
  local issue="$1" prompt="$2" output="$3" rc=0
  if ! command -v opencode >/dev/null 2>&1; then
    echo "::warning::opencode is not installed; publishing the deterministic triage decision" >&2
    return 0
  fi
  OPENCODE_CONFIG_CONTENT="$(agent_config "$issue")"
  export OPENCODE_CONFIG_CONTENT
  local -a command=(opencode --standalone run
    --model "$MODEL"
    --auto
    --session "ses_agent_triage_${issue}"
    --archived
    -f "$prompt"
    "Triage issue #${issue} following the attached prompt file.")
  if command -v timeout >/dev/null 2>&1; then
    command=(timeout --kill-after=15 "$AGENT_TIMEOUT" "${command[@]}")
  fi
  set +e
  env -u GH_TOKEN -u GITHUB_TOKEN -u AGENT_PAT -u TINYFISH_API_KEY \
    -u ACTIONS_RUNTIME_TOKEN -u ACTIONS_ID_TOKEN_REQUEST_TOKEN \
    -u ACTIONS_ID_TOKEN_REQUEST_URL \
    OPENCODE_DISABLE_PROJECT_CONFIG=1 \
    "${command[@]}" > "$output" 2>&1
  rc=$?
  set -e
  if [ "$rc" -ne 0 ]; then
    echo "::warning::triage agent exited ${rc}; using the deterministic decision" >&2
  fi
}

candidate_file_for_run() {
  local candidates="$1" output="$2"
  if [ -n "$candidates" ]; then
    [ -f "$candidates" ] || die "candidate file is missing: $candidates"
    printf '%s\n' "$candidates"
    return 0
  fi
  if [ "${TRIAGE_SKIP_DUPLICATES:-0}" = "1" ] || [ -z "$REPO" ]; then
    printf '[]\n' > "$output"
    printf '%s\n' "$output"
    return 0
  fi
  if ! gh search issues "$(strip_title_prefix "$TITLE")" \
      --repo "$REPO" --limit 20 --state open \
      --json number,title,body,url,state > "$output" 2>/dev/null; then
    echo "::warning::duplicate search failed; continuing without duplicate candidates" >&2
    printf '[]\n' > "$output"
  fi
  printf '%s\n' "$output"
}

fetch_issue() {
  local issue="$1"
  [ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --repo"
  ensure_workdir
  gh_api "repos/${REPO}/issues/${issue}" > "${WORK_DIR}/issue.json" \
    || die "could not fetch issue #${issue}"
  if [ "$(jq -r '.state // ""' "${WORK_DIR}/issue.json")" != "open" ]; then
    echo "Issue #${issue} is not open; skipping triage."
    exit 0
  fi
  TITLE="$(jq -r '.title // ""' "${WORK_DIR}/issue.json")"
  BODY_FILE="${WORK_DIR}/issue.md"
  jq -r '.body // ""' "${WORK_DIR}/issue.json" > "$BODY_FILE"
  if [ -z "$LABELS" ]; then
    LABELS="$(jq -r '[(.labels // [])[].name] | join(",")' "${WORK_DIR}/issue.json")"
  fi
}

resolve_body() {
  local body_arg="$1" body_set="$2" body_file="$3"
  ensure_workdir
  if [ "$body_set" -eq 1 ]; then
    [ -f "$body_file" ] || die "issue body file is missing: $body_file"
    printf '%s\n' "$body_file"
  elif [ "$body_set" -eq 2 ]; then
    printf '%s\n' "$body_arg" > "${WORK_DIR}/body.md"
    printf '%s\n' "${WORK_DIR}/body.md"
  else
    printf '%s\n' "" > "${WORK_DIR}/body.md"
    printf '%s\n' "${WORK_DIR}/body.md"
  fi
}

# Shared parser for the low-level commands.
parse_issue_options() {
  OPT_ISSUE=""
  OPT_TITLE=""
  OPT_LABELS=""
  OPT_CANDIDATES=""
  OPT_BODY_FILE=""
  OPT_BODY=""
  OPT_BODY_SET=0
  OPT_OUTPUT=""
  OPT_DRY_RUN=0
  OPT_SKIP_AGENT=0

  while (($#)); do
    case "$1" in
      --issue) need_value "$1" "${2:-}"; OPT_ISSUE="$2"; shift 2 ;;
      --title) need_value "$1" "${2:-}"; OPT_TITLE="$2"; shift 2 ;;
      --labels) need_nonflag_value "$1" "${2:-}"; OPT_LABELS="$2"; shift 2 ;;
      --candidates) need_value "$1" "${2:-}"; OPT_CANDIDATES="$2"; shift 2 ;;
      --body-file) need_value "$1" "${2:-}"; OPT_BODY_FILE="$2"; OPT_BODY_SET=1; shift 2 ;;
      --body) need_value "$1" "${2:-}"; OPT_BODY="$2"; OPT_BODY_SET=2; shift 2 ;;
      --output) need_value "$1" "${2:-}"; OPT_OUTPUT="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
      --dry-run) OPT_DRY_RUN=1; shift ;;
      --skip-agent) OPT_SKIP_AGENT=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown argument: $1" ;;
    esac
  done
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift

case "$COMMAND" in
  analyze|duplicates|prompt|publish)
    parse_issue_options "$@"
    require_issue "$OPT_ISSUE"
    [ -n "$OPT_TITLE" ] || die "--title is required for ${COMMAND}"
    ISSUE="$OPT_ISSUE"
    TITLE="$OPT_TITLE"
    LABELS="$OPT_LABELS"
    BODY_FILE="$(resolve_body "$OPT_BODY" "$OPT_BODY_SET" "$OPT_BODY_FILE")"
    ensure_workdir
    candidates="$(candidate_file_for_run "$OPT_CANDIDATES" "${WORK_DIR}/candidates.json")"
    analyze_issue "$TITLE" "$BODY_FILE" "$LABELS" "$candidates"
    case "$COMMAND" in
      analyze)
        print_analysis
        ;;
      duplicates)
        if [ -n "$DUP_NUMBER" ]; then
          printf 'duplicate: #%s score=%s title=%s url=%s\n' \
            "$DUP_NUMBER" "$DUP_SCORE" "$DUP_TITLE" "$DUP_URL"
        else
          printf 'duplicate: none\n'
        fi
        ;;
      prompt)
        prompt_file="${WORK_DIR}/prompt.md"
        write_prompt "$prompt_file" "$BODY_FILE" "$candidates"
        if [ -n "$OPT_OUTPUT" ]; then
          cp "$prompt_file" "$OPT_OUTPUT"
          echo "Wrote triage prompt to ${OPT_OUTPUT}."
        else
          cat "$prompt_file"
        fi
        ;;
      publish)
        publish_result "$ISSUE" "$OPT_DRY_RUN"
        ;;
    esac
    ;;
  run)
    parse_issue_options "$@"
    require_issue "$OPT_ISSUE"
    ISSUE="$OPT_ISSUE"
    PROVIDED_TITLE="$OPT_TITLE"
    TITLE="$OPT_TITLE"
    LABELS="$OPT_LABELS"
    RUN_STARTED=$SECONDS
    ensure_workdir
    # Claim the agent lock before the issue fetch, duplicate search, and agent
    # run so a concurrent issues.opened claim cannot take a Todo issue while
    # triage is still deciding whether to park it in Backlog. The lock stays
    # held through the label writes, status update, and comment below.
    if [ "$OPT_DRY_RUN" -eq 0 ]; then
      GATE_SHA="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || true)"
      if [ -n "$GATE_SHA" ] && [ -n "$REPO" ]; then
        if ! lock_issue "$ISSUE" "$GATE_SHA"; then
          echo "::warning::Triage lock busy for #${ISSUE}; leaving its status unchanged" >&2
        fi
      fi
    fi
    if [ "$OPT_BODY_SET" -eq 0 ]; then
      fetch_issue "$ISSUE"
      # fetch_issue reads the issue title, but an explicit --title wins.
      if [ -n "$PROVIDED_TITLE" ]; then
        TITLE="$PROVIDED_TITLE"
      fi
    else
      BODY_FILE="$(resolve_body "$OPT_BODY" "$OPT_BODY_SET" "$OPT_BODY_FILE")"
    fi
    if [ -z "$TITLE" ]; then
      PROVIDED_BODY="$BODY_FILE"
      fetch_issue "$ISSUE"
      if [ -n "$PROVIDED_BODY" ]; then
        BODY_FILE="$PROVIDED_BODY"
      fi
      if [ -n "$PROVIDED_TITLE" ]; then
        TITLE="$PROVIDED_TITLE"
      fi
    fi
    [ -n "$TITLE" ] || die "the issue has no title"
    candidates="$(candidate_file_for_run "$OPT_CANDIDATES" "${WORK_DIR}/candidates.json")"
    analyze_issue "$TITLE" "$BODY_FILE" "$LABELS" "$candidates"

    AGENT_NOTES=""
    if [ "$OPT_SKIP_AGENT" -eq 0 ]; then
      prompt_file="${WORK_DIR}/prompt.md"
      agent_output="${WORK_DIR}/agent.md"
      write_prompt "$prompt_file" "$BODY_FILE" "$candidates"
      run_agent "$ISSUE" "$prompt_file" "$agent_output"
      if [ -s "$agent_output" ]; then
        AGENT_NOTES="$(cat "$agent_output")"
      fi
    fi

    write_summary "$candidates" "$((SECONDS - RUN_STARTED))"
    publish_result "$ISSUE" "$OPT_DRY_RUN"
    release_lock
    ;;
  -h|--help)
    usage
    ;;
  *)
    die "unknown command: $COMMAND"
    ;;
esac
