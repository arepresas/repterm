#!/usr/bin/env bash
# Build a Conventional Commit title from an issue.
#
# The commitlint config only accepts the scopes documented in CONTRIBUTING.md,
# so this helper maps the issue "Area" dropdown to one of those scopes instead
# of emitting an ad-hoc `issue-N` scope. No network access is required.
set -euo pipefail

MAX_HEADER=100
ISSUE=""
TITLE=""
AREA=""
TYPE=""
SCOPE=""

usage() {
  cat <<'EOF'
Usage: scripts/agent/commit-title.sh --title TITLE [--issue N] [--area AREA]
                                     [--type TYPE] [--scope SCOPE] [--max N]

Prints a commitlint-safe Conventional Commit title, for example:
  feat(ci): agent ci observability labels metrics lock janitor (#65)

Options:
  --issue N      Issue number to reference at the end of the subject.
  --area AREA    Issue "Area" dropdown value. Selects the scope.
  --type TYPE    Override the inferred type (feat, fix, docs, ci, ...).
  --scope SCOPE  Override the inferred scope.
  --max N        Maximum header length (default: 100).
EOF
}

die() {
  echo "commit-title: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

while (($#)); do
  case "$1" in
    --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
    --title) need_value "$1" "${2:-}"; TITLE="$2"; shift 2 ;;
    --area) AREA="${2:-}"; if (($# >= 2)); then shift 2; else shift; fi ;;
    --type) need_value "$1" "${2:-}"; TYPE="$2"; shift 2 ;;
    --scope) need_value "$1" "${2:-}"; SCOPE="$2"; shift 2 ;;
    --max) need_value "$1" "${2:-}"; MAX_HEADER="$2"; shift 2 ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ -n "$TITLE" ] || die "--title is required"
[[ "$MAX_HEADER" =~ ^[0-9]+$ ]] || die "--max must be an integer"
((MAX_HEADER > 0 && MAX_HEADER <= 100)) || die "--max must be between 1 and 100"

lower() {
  printf '%s' "$1" | tr '[:upper:]' '[:lower:]'
}

trim() {
  local value="$1"
  value="${value#"${value%%[![:space:]]*}"}"
  value="${value%"${value##*[![:space:]]}"}"
  printf '%s' "$value"
}

ALLOWED_TYPES="feat fix docs style refactor perf test build ci chore revert"
ALLOWED_SCOPES="app chat tools llm shell tabs git ci deps docs test release"
read -r -a TYPE_LIST <<< "$ALLOWED_TYPES"
read -r -a SCOPE_LIST <<< "$ALLOWED_SCOPES"

contains_word() {
  local needle="$1"
  shift
  local word
  for word in "$@"; do
    [ "$word" = "$needle" ] && return 0
  done
  return 1
}

if [ -n "$ISSUE" ]; then
  [[ "$ISSUE" =~ ^[0-9]+$ ]] || die "--issue must be numeric"
fi

if [ -z "$TYPE" ]; then
  case "$(lower "$TITLE")" in
    \[bug\]*|bug:*) TYPE="fix" ;;
    \[feature\]*|feature:*) TYPE="feat" ;;
    *) TYPE="fix" ;;
  esac
fi
TYPE="$(lower "$TYPE")"
contains_word "$TYPE" "${TYPE_LIST[@]}" || die "unsupported type: $TYPE"

if [ -z "$SCOPE" ]; then
  case "$(lower "$(trim "$AREA")")" in
    tabs*|pty*) SCOPE="tabs" ;;
    git*) SCOPE="git" ;;
    ai*|llm*|chat*) SCOPE="llm" ;;
    clipboard*) SCOPE="app" ;;
    shell*) SCOPE="shell" ;;
    build*|install*|ci*) SCOPE="ci" ;;
    docs*|documentation*) SCOPE="docs" ;;
    release*) SCOPE="release" ;;
    *) SCOPE="app" ;;
  esac
fi
SCOPE="$(lower "$SCOPE")"
contains_word "$SCOPE" "${SCOPE_LIST[@]}" || die "unsupported scope: $SCOPE"

# Drop the issue template prefix, punctuation and emoji, then collapse the
# remaining words. Keep spaces so the subject stays readable.
SUBJECT="$(
  printf '%s' "$TITLE" \
    | sed -E 's/^[[:space:]]*\[[^]]+\]:?[[:space:]]*//' \
    | tr '[:upper:]' '[:lower:]' \
    | sed -E 's/[^a-z0-9]+/ /g; s/^ +//; s/ +$//' \
    | tr -s ' '
)"

[ -n "$SUBJECT" ] || SUBJECT="update issue ${ISSUE:-work}"

ISSUE_SUFFIX=""
if [ -n "$ISSUE" ] \
  && ! printf '%s' "$TITLE" | grep -Eq "(^|[^0-9])#?${ISSUE}([^0-9]|$)"; then
  ISSUE_SUFFIX=" (#$ISSUE)"
fi

PREFIX="$TYPE($SCOPE): "
PREFIX_LEN=${#PREFIX}
SUFFIX_LEN=${#ISSUE_SUFFIX}
((MAX_HEADER > PREFIX_LEN + SUFFIX_LEN)) \
  || die "--max is too small for '$PREFIX...$ISSUE_SUFFIX'"
SUBJECT_MAX=$((MAX_HEADER - PREFIX_LEN - SUFFIX_LEN))

if ((${#SUBJECT} > SUBJECT_MAX)); then
  # Truncate at a word boundary; fall back to a hard cut for a single long word.
  ACC=""
  for WORD in $SUBJECT; do
    if [ -z "$ACC" ]; then
      CANDIDATE="$WORD"
    else
      CANDIDATE="$ACC $WORD"
    fi
    if ((${#CANDIDATE} > SUBJECT_MAX)); then
      break
    fi
    ACC="$CANDIDATE"
  done
  if [ -z "$ACC" ]; then
    ACC="${SUBJECT:0:SUBJECT_MAX}"
  fi
  SUBJECT="$ACC"
fi

printf '%s%s%s\n' "$PREFIX" "$SUBJECT" "$ISSUE_SUFFIX"
