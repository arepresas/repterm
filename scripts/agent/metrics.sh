#!/usr/bin/env bash
# Record per-issue agent timings and render a Markdown job summary.
#
# Usage:
#   scripts/agent/metrics.sh record --issue 65 --attempt 1 \
#     --duration 420 --fmt 12 --clippy 25 --test 90 --build 40
#   scripts/agent/metrics.sh summary --file agent-metrics.json \
#     >> "$GITHUB_STEP_SUMMARY"
#
# The artifact is a JSON array, one object per issue run. It is intentionally
# small so it can be uploaded as agent-metrics.json or charted later.
set -euo pipefail

FILE="agent-metrics.json"
ISSUE=""
MODEL="${MODEL_SELECTOR:-unknown}"
ATTEMPT=""
STATUS="success"
STARTED_AT=""
FINISHED_AT=""
DURATION=""
FMT=""
CLIPPY=""
TEST=""
BUILD=""

usage() {
  cat <<'EOF'
Usage: scripts/agent/metrics.sh record --issue N [options]
       scripts/agent/metrics.sh summary [--file PATH] [--output PATH]

Record options:
  --file PATH       JSON array path (default: agent-metrics.json)
  --issue N         Issue number (required)
  --model NAME      Model selector (default: $MODEL_SELECTOR)
  --attempt N       Attempt number
  --status STATUS   success, failed, skipped, stuck (default: success)
  --started-at ISO  Optional start timestamp
  --finished-at ISO Optional finish timestamp; duration is derived if omitted
  --duration S      Total duration in seconds
  --fmt S           cargo fmt duration in seconds
  --clippy S        cargo clippy duration in seconds
  --test S          cargo test duration in seconds
  --build S         cargo build duration in seconds
EOF
}

die() {
  echo "metrics: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

positive_int_or_empty() {
  local name="$1" value="$2"
  if [ -n "$value" ]; then
    [[ "$value" =~ ^[0-9]+$ ]] || die "$name must be a non-negative integer"
  fi
}

if (($# < 1)); then
  usage
  exit 2
fi
COMMAND="$1"
shift

case "$COMMAND" in
  record)
    while (($#)); do
      case "$1" in
        --file) need_value "$1" "${2:-}"; FILE="$2"; shift 2 ;;
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --model) need_value "$1" "${2:-}"; MODEL="$2"; shift 2 ;;
        --attempt) need_value "$1" "${2:-}"; ATTEMPT="$2"; shift 2 ;;
        --status) need_value "$1" "${2:-}"; STATUS="$2"; shift 2 ;;
        --started-at) need_value "$1" "${2:-}"; STARTED_AT="$2"; shift 2 ;;
        --finished-at) need_value "$1" "${2:-}"; FINISHED_AT="$2"; shift 2 ;;
        --duration) need_value "$1" "${2:-}"; DURATION="$2"; shift 2 ;;
        --fmt) need_value "$1" "${2:-}"; FMT="$2"; shift 2 ;;
        --clippy) need_value "$1" "${2:-}"; CLIPPY="$2"; shift 2 ;;
        --test) need_value "$1" "${2:-}"; TEST="$2"; shift 2 ;;
        --build) need_value "$1" "${2:-}"; BUILD="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown record argument: $1" ;;
      esac
    done

    [ -n "$ISSUE" ] || die "--issue is required"
    [[ "$ISSUE" =~ ^[0-9]+$ ]] || die "--issue must be numeric"
    [ -n "$ATTEMPT" ] && { [[ "$ATTEMPT" =~ ^[0-9]+$ ]] || die "--attempt must be numeric"; }
    positive_int_or_empty --duration "$DURATION"
    positive_int_or_empty --fmt "$FMT"
    positive_int_or_empty --clippy "$CLIPPY"
    positive_int_or_empty --test "$TEST"
    positive_int_or_empty --build "$BUILD"

    if [ -z "$DURATION" ] && [ -n "$STARTED_AT" ] && [ -n "$FINISHED_AT" ]; then
      START_EPOCH="$(date -u -d "$STARTED_AT" +%s 2>/dev/null)" \
        || die "could not parse --started-at: $STARTED_AT"
      FINISH_EPOCH="$(date -u -d "$FINISHED_AT" +%s 2>/dev/null)" \
        || die "could not parse --finished-at: $FINISHED_AT"
      DURATION=$((FINISH_EPOCH - START_EPOCH))
      ((DURATION >= 0)) || die "--finished-at is before --started-at"
    fi

    ENTRY="$(
      jq -nc \
        --arg issue "$ISSUE" \
        --arg model "$MODEL" \
        --arg attempt "$ATTEMPT" \
        --arg status "$STATUS" \
        --arg started_at "$STARTED_AT" \
        --arg finished_at "$FINISHED_AT" \
        --arg duration "$DURATION" \
        --arg fmt "$FMT" \
        --arg clippy "$CLIPPY" \
        --arg test "$TEST" \
        --arg build "$BUILD" \
        --arg recorded_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
        --arg repository "${GITHUB_REPOSITORY:-}" \
        --arg workflow "${GITHUB_WORKFLOW:-}" \
        --arg run_id "${GITHUB_RUN_ID:-}" \
        --arg run_url "${GITHUB_SERVER_URL:-https://github.com}/${GITHUB_REPOSITORY:-}/actions/runs/${GITHUB_RUN_ID:-}" \
        '{
          issue: ($issue | tonumber),
          model: $model,
          attempt: (if $attempt == "" then null else ($attempt | tonumber) end),
          status: $status,
          started_at: (if $started_at == "" then null else $started_at end),
          finished_at: (if $finished_at == "" then null else $finished_at end),
          duration_seconds: (if $duration == "" then null else ($duration | tonumber) end),
          timings_seconds: {
            fmt: (if $fmt == "" then null else ($fmt | tonumber) end),
            clippy: (if $clippy == "" then null else ($clippy | tonumber) end),
            test: (if $test == "" then null else ($test | tonumber) end),
            build: (if $build == "" then null else ($build | tonumber) end)
          },
          repository: $repository,
          workflow: $workflow,
          run_id: $run_id,
          run_url: $run_url,
          recorded_at: $recorded_at
        }'
    )"

    if [ ! -s "$FILE" ]; then
      printf '[]\n' > "$FILE"
    fi
    TMP="${FILE}.tmp.$$"
    jq --argjson entry "$ENTRY" '. + [$entry]' "$FILE" > "$TMP"
    mv "$TMP" "$FILE"
    echo "Recorded metrics for #${ISSUE} in ${FILE}."
    ;;
  summary)
    OUTPUT=""
    while (($#)); do
      case "$1" in
        --file) need_value "$1" "${2:-}"; FILE="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown summary argument: $1" ;;
      esac
    done

    if [ ! -s "$FILE" ]; then
      echo "No agent metrics recorded yet."
      exit 0
    fi

    TABLE="$(
      jq -r '
        def n: if . == null then "-" else tostring end;
        def secs: if . == null then "-" else "\(n)s" end;
        [
          "| Issue | Model | Attempt | Status | Duration | fmt | clippy | test | build |",
          "| --- | --- | --- | --- | --- | --- | --- | --- | --- |"
        ] + [
          .[] | [
            "#\(.issue)",
            "`\(.model)`",
            (.attempt | n),
            .status,
            (.duration_seconds | secs),
            (.timings_seconds.fmt | secs),
            (.timings_seconds.clippy | secs),
            (.timings_seconds.test | secs),
            (.timings_seconds.build | secs)
          ] | "| " + join(" | ") + " |"
        ] | .[]
      ' "$FILE"
    )"

    if [ -n "$OUTPUT" ]; then
      printf '%s\n' "$TABLE" > "$OUTPUT"
      echo "Wrote metrics summary to ${OUTPUT}."
    else
      printf '%s\n' "$TABLE"
    fi
    ;;
  -h|--help)
    usage
    ;;
  *)
    die "unknown command: $COMMAND"
    ;;
esac
