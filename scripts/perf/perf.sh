#!/usr/bin/env bash
# shellcheck disable=SC2016
# Record, compare, and report repterm performance metrics.
#
# `.github/workflows/agent-perf.yml` calls `measure` on every PR and nightly
# `main`, then `publish` to post a delta comment and apply `perf:regression`.
#
# Metrics are stored as one JSON object in perf.json:
#   binary size, release build time, CLI startup, peak RSS, frame time, LOC and
#   vendor size. Missing values are null so a partial local run still compares.
set -euo pipefail
# Comments and tests expect a dot decimal separator.
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
cd "$REPO_ROOT"
PROMPT_TEMPLATE="${SCRIPT_DIR}/perf-prompt.md"
REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
DEFAULT_PERF_FILE="perf.json"
TIMEOUT_SECONDS=10
TOP_N=5

BINARY_BUDGET_BYTES=$((25 * 1024 * 1024))
STARTUP_BUDGET_MS=800
FRAME_BUDGET_MS=16.7

usage() {
  cat <<'EOF'
Usage:
  scripts/perf/perf.sh measure [--output FILE] [--binary PATH] [--skip-build]
                               [--build-seconds N] [--startup-ms N] [--no-startup]
                               [--memory-kb N] [--frame-ms N] [--loc N]
                               [--timeout S] [--timings-dir DIR]
                               [--commit SHA] [--ref NAME]
  scripts/perf/perf.sh compare --base FILE [--current FILE] [--output FILE]
                               [--bloat FILE]
  scripts/perf/perf.sh bloat [--input FILE] [--top N]
  scripts/perf/perf.sh prompt --base FILE [--current FILE] [--output FILE]
  scripts/perf/perf.sh publish --pr N --base FILE [--current FILE]
                               [--bloat FILE] [--repo OWNER/REPO] [--dry-run]
  scripts/perf/perf.sh trend --input FILE [--output FILE]

Environment:
  GITHUB_REPOSITORY   Owner/repo used by publish.
  GH_TOKEN            Token for the comment and label; never passed to the
                      read-only bloat agent.

Thresholds:
  perf:regression     size, build or startup growth >10%, size >5 MB, or a
                      hard failure.
  hard job failure    size, build or startup growth >20%, or startup growth >100 ms.
  budgets             binary <25 MB, startup <800 ms Linux, frame <=16.7 ms.

measure writes perf.json by default. compare prints a Markdown report and exits
non-zero only for a hard regression, so <10% jitter stays advisory.
EOF
}

die() {
  echo "perf: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

require_number() {
  [[ "${2:-}" =~ ^-?[0-9]+([.][0-9]+)?$ ]] || die "$1 must be a number"
}

require_issue() {
  [[ "${1:-}" =~ ^[0-9]+$ ]] || die "--pr must be numeric"
}

is_number() {
  [[ "${1:-}" =~ ^-?[0-9]+([.][0-9]+)?$ ]]
}

over() {
  awk -v value="$1" -v limit="$2" 'BEGIN { exit !(value > limit) }'
}

now_ms() {
  local ns
  if ns="$(date +%s%N 2>/dev/null)" && [[ "$ns" =~ ^[0-9]+$ ]]; then
    printf '%s\n' "$((ns / 1000000))"
  else
    printf '%s000\n' "$(date +%s)"
  fi
}

file_bytes() {
  local path="$1" bytes
  [ -f "$path" ] || return 0
  if bytes="$(stat -c%s "$path" 2>/dev/null)" && [[ "$bytes" =~ ^[0-9]+$ ]]; then
    printf '%s\n' "$bytes"
  elif bytes="$(stat -f%z "$path" 2>/dev/null)" && [[ "$bytes" =~ ^[0-9]+$ ]]; then
    printf '%s\n' "$bytes"
  else
    wc -c < "$path" | tr -d ' '
  fi
}

du_bytes() {
  local path="$1" bytes
  [ -e "$path" ] || return 0
  if bytes="$(du -sb "$path" 2>/dev/null | awk '{print $1}')" && [ -n "$bytes" ]; then
    printf '%s\n' "$bytes"
  else
    bytes="$(du -sk "$path" 2>/dev/null | awk '{print $1}')" || return 0
    [ -n "$bytes" ] && printf '%s\n' "$((bytes * 1024))"
  fi
}

latest_timing() {
  local dir="$1"
  [ -d "$dir" ] || return 0
  find "$dir" -maxdepth 1 -type f -name 'cargo-timing-*.html' 2>/dev/null \
    | sort | tail -n 1 || true
}

fmt_mb() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN { printf "%.1f MB", n / 1048576 }'
}

fmt_delta_mb() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1f MB", n / 1048576;
    else printf "%.1f MB", n / 1048576
  }'
}

fmt_delta_mb_compact() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1fMB", n / 1048576;
    else printf "%.1fMB", n / 1048576
  }'
}

fmt_kb_mb() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN { printf "%.1f MB", n / 1024 }'
}

fmt_delta_kb_mb() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1f MB", n / 1024;
    else printf "%.1f MB", n / 1024
  }'
}

fmt_seconds() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN { printf "%.1f s", n }'
}

fmt_delta_seconds() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1f s", n;
    else printf "%.1f s", n
  }'
}

fmt_ms() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN { printf "%.1f ms", n }'
}

fmt_delta_ms() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1f ms", n;
    else printf "%.1f ms", n
  }'
}

fmt_delta_ms_compact() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.0fms", n;
    else printf "%.0fms", n
  }'
}

fmt_int() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN { printf "%.0f", n }'
}

fmt_delta_int() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.0f", n;
    else printf "%.0f", n
  }'
}

fmt_delta_pct() {
  if ! is_number "${1:-}"; then printf 'n/a'; return; fi
  awk -v n="$1" 'BEGIN {
    if (n > 0) printf "+%.1f%%", n;
    else printf "%.1f%%", n
  }'
}

measure_startup() {
  local binary="$1" timeout_s="$2" start end rc
  [ -x "$binary" ] || return 0
  if ! command -v timeout >/dev/null 2>&1; then
    echo "perf: timeout is not installed; skipping startup smoke" >&2
    return 0
  fi

  start="$(now_ms)"
  set +e
  timeout "$timeout_s" "$binary" --help >/dev/null 2>&1
  rc=$?
  set -e
  end="$(now_ms)"

  if ((rc == 124)); then
    echo "perf: startup smoke timed out after ${timeout_s}s; recording null" >&2
    return 0
  fi
  if ((rc != 0)); then
    echo "perf: startup smoke exited ${rc}; recording null" >&2
    return 0
  fi
  printf '%s\n' "$((end - start))"
}

detect_loc() {
  if command -v tokei >/dev/null 2>&1; then
    tokei --output json 2>/dev/null | jq -r '.Rust.code // empty' || true
  fi
}

measure_perf() {
  local output="$DEFAULT_PERF_FILE" binary="target/release/repterm"
  local do_build=1 do_startup=1 build_seconds="" startup_ms="" memory_kb=""
  local frame_ms="" loc="" timeout_s="$TIMEOUT_SECONDS"
  local timings_dir="target/cargo-timings"
  local commit="" ref="" start end binary_bytes vendor_bytes timings platform
  local timestamp

  while (($#)); do
    case "$1" in
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --binary) need_value "$1" "${2:-}"; binary="$2"; shift 2 ;;
      --skip-build) do_build=0; shift ;;
      --build-seconds) need_value "$1" "${2:-}"; require_number "$1" "$2"; build_seconds="$2"; do_build=0; shift 2 ;;
      --startup-ms) need_value "$1" "${2:-}"; require_number "$1" "$2"; startup_ms="$2"; shift 2 ;;
      --no-startup) do_startup=0; shift ;;
      --memory-kb) need_value "$1" "${2:-}"; require_number "$1" "$2"; memory_kb="$2"; shift 2 ;;
      --frame-ms) need_value "$1" "${2:-}"; require_number "$1" "$2"; frame_ms="$2"; shift 2 ;;
      --loc) need_value "$1" "${2:-}"; require_number "$1" "$2"; loc="$2"; shift 2 ;;
      --timeout) need_value "$1" "${2:-}"; require_number "$1" "$2"; timeout_s="$2"; shift 2 ;;
      --timings-dir) need_value "$1" "${2:-}"; timings_dir="$2"; shift 2 ;;
      --commit) need_value "$1" "${2:-}"; commit="$2"; shift 2 ;;
      --ref) need_value "$1" "${2:-}"; ref="$2"; shift 2 ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown measure argument: $1" ;;
    esac
  done

  mkdir -p "$(dirname -- "$output")"

  if ((do_build)); then
    start="$(now_ms)"
    cargo build --release --timings
    end="$(now_ms)"
    build_seconds="$(awk -v start="$start" -v end="$end" 'BEGIN { printf "%.1f", (end - start) / 1000 }')"
  fi

  [ -z "$commit" ] && commit="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || true)"
  [ -z "$ref" ] && ref="${GITHUB_REF_NAME:-$(git -C "$REPO_ROOT" rev-parse --abbrev-ref HEAD 2>/dev/null || true)}"

  binary_bytes="$(file_bytes "$binary")"
  if [ -z "$binary_bytes" ]; then
    die "release binary not found: $binary (run cargo build --release)"
  fi

  if [ -z "$startup_ms" ] && ((do_startup)); then
    startup_ms="$(measure_startup "$binary" "$timeout_s")"
  fi
  [ -z "$loc" ] && loc="$(detect_loc)"
  vendor_bytes="$(du_bytes "$REPO_ROOT/vendor")"
  # Cargo's --timings report is HTML, so keep its path as an artifact and use
  # the wall-clock build_seconds value above for the comparison.
  timings="$(latest_timing "$timings_dir")"
  platform="${RUNNER_OS:-$(uname -s 2>/dev/null || true)}"
  platform="$(printf '%s' "$platform" | tr '[:upper:]' '[:lower:]')"
  timestamp="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

  jq -n \
    --arg commit "$commit" \
    --arg ref "$ref" \
    --arg timestamp "$timestamp" \
    --arg platform "$platform" \
    --arg binary_bytes "$binary_bytes" \
    --arg build_seconds "$build_seconds" \
    --arg startup_ms "$startup_ms" \
    --arg memory_kb "$memory_kb" \
    --arg frame_ms "$frame_ms" \
    --arg loc "$loc" \
    --arg vendor_bytes "$vendor_bytes" \
    --arg timings "$timings" \
    'def num: if . == "" then null else tonumber end;
     {
       schema: 1,
       commit: (if $commit == "" then null else $commit end),
       ref: (if $ref == "" then null else $ref end),
       timestamp: $timestamp,
       platform: (if $platform == "" then null else $platform end),
       profile: "release",
       binary_bytes: ($binary_bytes | num),
       build_seconds: ($build_seconds | num),
       startup_ms: ($startup_ms | num),
       memory_kb: ($memory_kb | num),
       frame_ms: ($frame_ms | num),
       loc: ($loc | num),
       vendor_bytes: ($vendor_bytes | num),
       cargo_timings: (if $timings == "" then null else $timings end)
     }' > "${output}.tmp.$$"
  mv "${output}.tmp.$$" "$output"
  echo "Wrote perf metrics to ${output}."
}

bloat_report() {
  local input="${1:-}" top="${2:-$TOP_N}" tmp="" lines
  if [ -n "$input" ]; then
    [ -f "$input" ] || { printf '### Bloat\n\n_No bloat report: %s is missing._\n' "$input"; return; }
    tmp="$input"
  elif command -v cargo-bloat >/dev/null 2>&1 && [ -x "$REPO_ROOT/target/release/repterm" ]; then
    tmp="$(mktemp "${TMPDIR:-/tmp}/perf-bloat.XXXXXX")"
    if ! (cd "$REPO_ROOT" && cargo bloat --release --crates -n 20) > "$tmp" 2>/dev/null; then
      rm -f -- "$tmp"
      tmp=""
    fi
  fi

  if [ -n "$tmp" ]; then
    lines="$(grep -E '^[[:space:]]*[0-9]+([.][0-9]+)?%' "$tmp" | head -n "$top" || true)"
    if [ -n "$lines" ]; then
      printf '### Bloat (top %s)\n\n```text\n%s\n```\n\n' "$top" "$lines"
      printf 'Hints: `cargo tree -i <new-dep>`, `git diff --stat vendor/`, `cargo bloat --release -n 5`.\n'
      [ "$tmp" = "$input" ] || rm -f -- "$tmp"
      return
    fi
    [ "$tmp" = "$input" ] || rm -f -- "$tmp"
  fi

  printf '### Bloat\n\nRun `cargo bloat --release --crates -n 20`, `cargo bloat --release -n 5`, `cargo tree -i <new-dep>`, and `git diff --stat vendor/` to locate the culprit.\n'
}

evaluate() {
  local base="$1" current="$2" bloat="${3:-}"
  local tsv
  local S_BASE S_CUR S_DELTA S_PCT
  local B_BASE B_CUR B_DELTA B_PCT
  local ST_BASE ST_CUR ST_DELTA ST_PCT
  local M_BASE M_CUR M_DELTA M_PCT
  local F_BASE F_CUR F_DELTA F_PCT
  local L_BASE L_CUR L_DELTA L_PCT
  local V_BASE V_CUR V_DELTA V_PCT

  [ -f "$base" ] || die "base perf file is missing: $base"
  [ -f "$current" ] || die "current perf file is missing: $current"
  for file in "$base" "$current"; do
    jq -e -s 'length == 1 and (.[0] | type == "object")' "$file" >/dev/null 2>&1 \
      || die "base and current perf files must be JSON objects"
  done

  tsv="$(
    jq -nr --slurpfile b "$base" --slurpfile c "$current" '
      def val($o; $k):
        if (($o[0] | type) == "object") and ($o[0] | has($k)) and ($o[0][$k] != null)
        then ($o[0][$k] | tonumber) else null end;
      def delta($a; $z): if $a == null or $z == null then null else $z - $a end;
      def pct($a; $z):
        if $a == null or $z == null or $a == 0 then null
        else (($z - $a) / $a * 100) end;
      def gt($v; $n): if $v == null then false else $v > $n end;
      (val($b; "binary_bytes")) as $sb
      | (val($c; "binary_bytes")) as $sc
      | (val($b; "build_seconds")) as $bb
      | (val($c; "build_seconds")) as $bc
      | (val($b; "startup_ms")) as $stb
      | (val($c; "startup_ms")) as $stc
      | (val($b; "memory_kb")) as $mb
      | (val($c; "memory_kb")) as $mc
      | (val($b; "frame_ms")) as $fb
      | (val($c; "frame_ms")) as $fc
      | (val($b; "loc")) as $lb
      | (val($c; "loc")) as $lc
      | (val($b; "vendor_bytes")) as $vb
      | (val($c; "vendor_bytes")) as $vc
      | (delta($sb; $sc)) as $sd
      | (delta($bb; $bc)) as $bd
      | (delta($stb; $stc)) as $std
      | (delta($mb; $mc)) as $md
      | (delta($fb; $fc)) as $fd
      | (delta($lb; $lc)) as $ld
      | (delta($vb; $vc)) as $vd
      | [
          $sb, $sc, $sd, (pct($sb; $sc)),
          $bb, $bc, $bd, (pct($bb; $bc)),
          $stb, $stc, $std, (pct($stb; $stc)),
          $mb, $mc, $md, (pct($mb; $mc)),
          $fb, $fc, $fd, (pct($fb; $fc)),
          $lb, $lc, $ld, (pct($lb; $lc)),
          $vb, $vc, $vd, (pct($vb; $vc)),
          (if (gt((pct($sb; $sc)); 10) or gt((pct($bb; $bc)); 10)
               or gt((pct($stb; $stc)); 10)
               or ($sd != null and $sd > 5242880)) then 1 else 0 end),
          (if (gt((pct($sb; $sc)); 20)
               or (gt((pct($bb; $bc)); 20) and $bb != null and $bb >= 30)
               or (gt((pct($stb; $stc)); 20) and $stb != null and $stb >= 100)
               or ($std != null and $std > 100)) then 1 else 0 end),
          (if (($sc != null and $sc > 26214400)
               or ($stc != null and $stc > 800)
               or ($fc != null and $fc > 16.7)) then 1 else 0 end)
        ]
      | map(if . == null then "null" else . end)
      | @tsv
    '
  )"

  IFS=$'\t' read -r \
    S_BASE S_CUR S_DELTA S_PCT \
    B_BASE B_CUR B_DELTA B_PCT \
    ST_BASE ST_CUR ST_DELTA ST_PCT \
    M_BASE M_CUR M_DELTA M_PCT \
    F_BASE F_CUR F_DELTA F_PCT \
    L_BASE L_CUR L_DELTA L_PCT \
    V_BASE V_CUR V_DELTA V_PCT \
    PERF_REGRESSION PERF_HARD_FAIL PERF_BUDGET <<< "$tsv"

  PERF_SUMMARY="Size $(fmt_delta_mb_compact "$S_DELTA") ($(fmt_delta_pct "$S_PCT")), build $(fmt_delta_seconds "$B_DELTA"), startup $(fmt_delta_ms_compact "$ST_DELTA")"

  PERF_REPORT="$(cat <<EOF
## Performance report

${PERF_SUMMARY}.

| Metric | Base | Current | Delta | Budget |
| --- | --- | --- | --- | --- |
| Binary size | $(fmt_mb "$S_BASE") | $(fmt_mb "$S_CUR") | $(fmt_delta_mb "$S_DELTA") ($(fmt_delta_pct "$S_PCT")) | < 25 MB |
| Build time | $(fmt_seconds "$B_BASE") | $(fmt_seconds "$B_CUR") | $(fmt_delta_seconds "$B_DELTA") ($(fmt_delta_pct "$B_PCT")) | advisory |
| Startup | $(fmt_ms "$ST_BASE") | $(fmt_ms "$ST_CUR") | $(fmt_delta_ms "$ST_DELTA") ($(fmt_delta_pct "$ST_PCT")) | < 800 ms |
| Peak RSS | $(fmt_kb_mb "$M_BASE") | $(fmt_kb_mb "$M_CUR") | $(fmt_delta_kb_mb "$M_DELTA") ($(fmt_delta_pct "$M_PCT")) | n/a |
| Frame time | $(fmt_ms "$F_BASE") | $(fmt_ms "$F_CUR") | $(fmt_delta_ms "$F_DELTA") ($(fmt_delta_pct "$F_PCT")) | <= 16.7 ms |
| LOC | $(fmt_int "$L_BASE") | $(fmt_int "$L_CUR") | $(fmt_delta_int "$L_DELTA") ($(fmt_delta_pct "$L_PCT")) | n/a |
| Vendor | $(fmt_mb "$V_BASE") | $(fmt_mb "$V_CUR") | $(fmt_delta_mb "$V_DELTA") ($(fmt_delta_pct "$V_PCT")) | n/a |

$(if [ "$PERF_REGRESSION" -eq 1 ] || [ "$PERF_HARD_FAIL" -eq 1 ]; then printf 'Regression: `perf:regression` label (growth >10%%, size >5 MB, or a hard failure).'; else printf 'No regression: below the 10%% / 5 MB advisory threshold.'; fi)

$(if [ "$PERF_HARD_FAIL" -eq 1 ]; then printf 'Gate: **FAIL** (growth >20%% or startup >100 ms).'; else printf 'Gate: pass (advisory).'; fi)
EOF
)"

  if [ "$PERF_BUDGET" -eq 1 ]; then
    PERF_REPORT+=$'\n\nBudget warnings:'
    if is_number "$S_CUR" && over "$S_CUR" "$BINARY_BUDGET_BYTES"; then
      PERF_REPORT+=" binary $(fmt_mb "$S_CUR") > 25 MB;"
    fi
    if is_number "$ST_CUR" && over "$ST_CUR" "$STARTUP_BUDGET_MS"; then
      PERF_REPORT+=" startup $(fmt_ms "$ST_CUR") > 800 ms;"
    fi
    if is_number "$F_CUR" && over "$F_CUR" "$FRAME_BUDGET_MS"; then
      PERF_REPORT+=" frame $(fmt_ms "$F_CUR") > 16.7 ms;"
    fi
  fi

  if [ -n "$bloat" ]; then
    PERF_REPORT+=$'\n\n'"$(bloat_report "$bloat" "$TOP_N")"
  fi
}

print_report() {
  local output="$1"
  if [ -n "$output" ]; then
    printf '%s\n' "$PERF_REPORT" > "$output"
    echo "Wrote performance report to ${output}."
  else
    printf '%s\n' "$PERF_REPORT"
  fi
}

write_prompt() {
  local base="$1" current="$2" output="$3"
  [ -f "$PROMPT_TEMPLATE" ] || die "missing prompt template: $PROMPT_TEMPLATE"
  jq -nr \
    --arg repo "${REPO:-arepresas/repterm}" \
    --arg summary "$PERF_SUMMARY" \
    --rawfile base "$base" \
    --rawfile current "$current" \
    --rawfile template "$PROMPT_TEMPLATE" \
    '$template
      | gsub("\\{\\{REPO\\}\\}"; $repo)
      | gsub("\\{\\{SUMMARY\\}\\}"; $summary)
      | gsub("\\{\\{BASE\\}\\}"; $base)
      | gsub("\\{\\{CURRENT\\}\\}"; $current)' > "$output"
  echo "Wrote performance prompt to ${output}."
}

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

publish_report() {
  local pr="$1" base="$2" current="$3" bloat="$4" repo="$5" dry_run="$6"
  local comment label="perf:regression" encoded_label

  evaluate "$base" "$current" "$bloat"

  if [ "$dry_run" -eq 1 ]; then
    printf '%s\n' "$PERF_REPORT"
    if [ "$PERF_REGRESSION" -eq 1 ] || [ "$PERF_HARD_FAIL" -eq 1 ]; then
      printf '\nLabel: %s\n' "$label"
    else
      printf '\nLabel: none\n'
    fi
    if [ "$PERF_HARD_FAIL" -eq 1 ]; then
      printf 'Gate: fail\n'
    else
      printf 'Gate: pass\n'
    fi
    return 0
  fi

  [ -n "$repo" ] || die "set GITHUB_REPOSITORY or pass --repo"
  comment="$(mktemp "${TMPDIR:-/tmp}/perf-comment.XXXXXX")"
  printf '%s\n' "$PERF_REPORT" > "$comment"

  gh_api "repos/${repo}/issues/${pr}/comments" -F body=@"$comment" >/dev/null
  gh label create "$label" --repo "$repo" --force \
    --color 'B60205' \
    --description 'Performance regression above the advisory threshold' \
    >/dev/null 2>&1 || true

  encoded_label="$(printf '%s' "$label" | jq -sRr @uri)"
  if [ "$PERF_REGRESSION" -eq 1 ] || [ "$PERF_HARD_FAIL" -eq 1 ]; then
    gh_api -X POST "repos/${repo}/issues/${pr}/labels" \
      -f "labels[]=${label}" >/dev/null \
      || echo "::warning::Could not apply the ${label} label to #${pr}" >&2
  else
    gh_api -X DELETE "repos/${repo}/issues/${pr}/labels/${encoded_label}" \
      >/dev/null 2>&1 || true
  fi

  rm -f -- "$comment"
  echo "Posted performance report for #${pr}."

  if [ "$PERF_HARD_FAIL" -eq 1 ]; then
    echo "perf: hard regression (growth >20% or startup growth >100 ms)" >&2
    exit 1
  fi
}

trend_report() {
  local input="$1" output="$2"
  [ -f "$input" ] || die "perf file is missing: $input"
  jq '[
    {name: "binary_bytes", unit: "bytes", value: .binary_bytes},
    {name: "build_seconds", unit: "seconds", value: .build_seconds},
    {name: "startup_ms", unit: "milliseconds", value: .startup_ms},
    {name: "memory_kb", unit: "kilobytes", value: .memory_kb},
    {name: "frame_ms", unit: "milliseconds", value: .frame_ms},
    {name: "loc", unit: "lines", value: .loc},
    {name: "vendor_bytes", unit: "bytes", value: .vendor_bytes}
  ] | map(select(.value != null))' "$input" > "$output"
  echo "Wrote benchmark trend input to ${output}."
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift

case "$COMMAND" in
  measure)
    measure_perf "$@"
    ;;
  compare)
    BASE=""
    CURRENT="$DEFAULT_PERF_FILE"
    OUTPUT=""
    BLOAT=""
    while (($#)); do
      case "$1" in
        --base) need_value "$1" "${2:-}"; BASE="$2"; shift 2 ;;
        --current) need_value "$1" "${2:-}"; CURRENT="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        --bloat) need_value "$1" "${2:-}"; BLOAT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown compare argument: $1" ;;
      esac
    done
    [ -n "$BASE" ] || die "--base is required"
    evaluate "$BASE" "$CURRENT" "$BLOAT"
    print_report "$OUTPUT"
    if [ "$PERF_HARD_FAIL" -eq 1 ]; then
      echo "perf: hard regression (growth >20% or startup growth >100 ms)" >&2
      exit 1
    fi
    ;;
  bloat)
    INPUT=""
    TOP="$TOP_N"
    while (($#)); do
      case "$1" in
        --input) need_value "$1" "${2:-}"; INPUT="$2"; shift 2 ;;
        --top) need_value "$1" "${2:-}"; TOP="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown bloat argument: $1" ;;
      esac
    done
    [[ "$TOP" =~ ^[0-9]+$ ]] || die "--top must be an integer"
    bloat_report "$INPUT" "$TOP"
    ;;
  prompt)
    BASE=""
    CURRENT="$DEFAULT_PERF_FILE"
    OUTPUT=""
    while (($#)); do
      case "$1" in
        --base) need_value "$1" "${2:-}"; BASE="$2"; shift 2 ;;
        --current) need_value "$1" "${2:-}"; CURRENT="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown prompt argument: $1" ;;
      esac
    done
    [ -n "$BASE" ] || die "--base is required"
    evaluate "$BASE" "$CURRENT" ""
    if [ -n "$OUTPUT" ]; then
      write_prompt "$BASE" "$CURRENT" "$OUTPUT"
    else
      TMP_PROMPT="$(mktemp "${TMPDIR:-/tmp}/perf-prompt.XXXXXX")"
      write_prompt "$BASE" "$CURRENT" "$TMP_PROMPT" >/dev/null
      cat "$TMP_PROMPT"
      rm -f -- "$TMP_PROMPT"
    fi
    ;;
  publish)
    PR=""
    BASE=""
    CURRENT="$DEFAULT_PERF_FILE"
    BLOAT=""
    REPO_OPT="$REPO"
    DRY_RUN=0
    while (($#)); do
      case "$1" in
        --pr|--issue) need_value "$1" "${2:-}"; PR="$2"; shift 2 ;;
        --base) need_value "$1" "${2:-}"; BASE="$2"; shift 2 ;;
        --current) need_value "$1" "${2:-}"; CURRENT="$2"; shift 2 ;;
        --bloat) need_value "$1" "${2:-}"; BLOAT="$2"; shift 2 ;;
        --repo) need_value "$1" "${2:-}"; REPO_OPT="$2"; shift 2 ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown publish argument: $1" ;;
      esac
    done
    require_issue "$PR"
    [ -n "$BASE" ] || die "--base is required"
    publish_report "$PR" "$BASE" "$CURRENT" "$BLOAT" "$REPO_OPT" "$DRY_RUN"
    ;;
  trend)
    INPUT="$DEFAULT_PERF_FILE"
    OUTPUT="benchmark.json"
    while (($#)); do
      case "$1" in
        --input) need_value "$1" "${2:-}"; INPUT="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown trend argument: $1" ;;
      esac
    done
    trend_report "$INPUT" "$OUTPUT"
    ;;
  -h|--help)
    usage
    ;;
  *)
    die "unknown command: $COMMAND"
    ;;
esac
