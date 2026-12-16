#!/usr/bin/env bash
# Classify failed tests as flaky or deterministic, then triage them.
#
# The failed-test list holds plain test names (cargo `test foo ... FAILED` or
# nextest `FAIL ... binary test` lines). `failed` emits the test name without
# the binary id because nextest filtersets match on the test name.
#
# The maintainer-owned agent-flaky workflow calls this helper after the `test`
# job fails. It reruns the failed nextest cases, parses the JUnit output,
# comments on the PR, opens a `flaky-test:` issue on `main`, and records
# flaky-history.json for the job summary trend. This helper never edits
# .github/workflows/*; maintainers wire it into the protected workflow YAML.
#
# Classification is deterministic from the JUnit files (no model call): seeing
# the same test in every round is a real failure, while a partial or recovered
# failure is flaky. That keeps the job read-only apart from the explicit
# issue/PR writes and avoids spending a review run on a flake.
#
# Usage:
#   scripts/ci/flaky.sh run --failed-tests FILE --pr N [options]
#   scripts/ci/flaky.sh failed --log FILE [--output FILE]
#   scripts/ci/flaky.sh rerun --failed-tests FILE --junit-dir DIR [options]
#   scripts/ci/flaky.sh classify --failed-tests FILE --junit-dir DIR
#   scripts/ci/flaky.sh comment --pr N --classification FILE [options]
#   scripts/ci/flaky.sh quarantine --test NAME [--issue N] [--apply]
#   scripts/ci/flaky.sh history record --test NAME --status STATUS [options]
#   scripts/ci/flaky.sh history import --classification FILE [options]
#   scripts/ci/flaky.sh history summary --file FILE [--open N]
#   scripts/ci/flaky.sh badge [--open N | --repo OWNER/REPO]
#
# Classification:
#   deterministic  the test fails every rerun (for example 3/3)
#   flaky          the test fails some reruns, or fails an attempt and passes
#                  on retry (nextest <flakyFailure>); flaky tests quarantine
#   not-reproduced the test passes every rerun with no failed attempt;
#                  reported, never quarantined
#
# `run` exits 1 only when a deterministic failure is present. A flaky-only
# result exits 0 so a workflow can skip agent-fix-review instead of trying to
# fix code that is not broken. Operational errors exit 2.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
HISTORY_FILE="${FLAKY_HISTORY:-flaky-history.json}"
JUNIT_DIR="${FLAKY_JUNIT_DIR:-target/nextest/flaky}"
ROUNDS="${FLAKY_ROUNDS:-3}"
RETRIES="${FLAKY_RETRIES:-3}"
PARTITION="${FLAKY_PARTITION:-count:1/1}"
SEED="${FLAKY_SEED:-${GITHUB_RUN_ID:-}}"
BASE_REF="${FLAKY_BASE_REF:-main}"

usage() {
  cat <<'EOF'
Usage:
  scripts/ci/flaky.sh run --failed-tests FILE [--pr N] [options]
  scripts/ci/flaky.sh failed --log FILE [--output FILE]
  scripts/ci/flaky.sh rerun --failed-tests FILE --junit-dir DIR [options]
  scripts/ci/flaky.sh classify --failed-tests FILE --junit-dir DIR [options]
  scripts/ci/flaky.sh comment --pr N --classification FILE [options]
  scripts/ci/flaky.sh quarantine --test NAME [--issue N] [--apply]
  scripts/ci/flaky.sh history record --test NAME --status STATUS [options]
  scripts/ci/flaky.sh history import --classification FILE [options]
  scripts/ci/flaky.sh history summary --file FILE [--open N]
  scripts/ci/flaky.sh badge [--open N | --repo OWNER/REPO]

Commands:
  failed      Extract failed test names from a cargo test or nextest log.
  rerun       Rerun the failed tests for --rounds (default 3), each round with
              `cargo nextest run --retries 3 --partition ...` and a JUnit file.
  classify    Compare the rerun JUnit files and print TSV rows:
              status, failures, runs, test.
  comment     Post a PR comment that separates flaky from deterministic
              failures, with the seed, a log slice, and a RUST_BACKTRACE=1
              snippet.
  quarantine  Open (or reuse) `flaky-test: <name>` with the `flaky` label and
              prepare a quarantine change that adds `#[ignore]` plus a
              `TODO(#N)` link. Nothing is changed without --apply.
  history     Record one row per classified test in flaky-history.json, import
              a classification file, or render the trend and `flaky: N open`
              badge for the job summary.
  badge       Print the `flaky: N open` badge from --open or the GitHub API.
  run         Run rerun, classify, history, comment, and (on main) quarantine;
              exit 1 only when a deterministic failure remains.

Common options:
  --failed-tests FILE   One test name per line; `failed` emits the nextest test
                        name without the binary id (for example `tests::my_test`).
  --junit-dir DIR       Directory for round-N.xml files
                        (default: $FLAKY_JUNIT_DIR or target/nextest/flaky).
  --junit FILE          Explicit JUnit file (classify accepts more than one;
                        repeat the flag in round order instead of --junit-dir).
  --history FILE        flaky-history.json path (default: flaky-history.json).
  --log FILE            Original cargo test log used for the comment slice.
  --pr N                Pull request number; comment is posted here.
  --issue N             Existing flaky-test issue number for quarantine.
  --seed VALUE          Failing seed/run id included in comments and history.
  --rounds N            Rerun rounds (default 3).
  --retries N           nextest retries per round (default 3).
  --partition SPEC      nextest partition (default count:1/1).
  --base-ref REF        Quarantine PR base and main check (default main).
  --on-main             Quarantine flaky tests; the workflow sets this only for
                        a failed run on main, never for a pull request.
  --no-quarantine       Skip quarantine even with --on-main (triage-only runs).
  --file FILE           Source file for quarantine (otherwise search src/tests).
  --dry-run             Print actions and do not mutate files, comments, issues,
                        git, or history.
  --apply               Apply the quarantine edit. Without it quarantine is a
                        dry run. Add --no-pr to leave the edit uncommitted.
  --no-pr               Apply the source edit but do not branch/commit/push/PR.
                        Without GITHUB_REPOSITORY, pass --issue N as well.
  --format tsv|json     classify output format (default tsv).
  --output FILE         Write command output to FILE instead of stdout.
  --summary             Append the history summary to $GITHUB_STEP_SUMMARY.

Environment:
  GITHUB_REPOSITORY   Owner/repo for gh calls.
  GH_TOKEN            Token used by trusted gh calls.
  FLAKY_CARGO         Cargo executable (default: cargo).
  FLAKY_HISTORY       Default history path.
  FLAKY_JUNIT_DIR     Default JUnit directory.
  FLAKY_ROUNDS        Default rerun rounds.
  FLAKY_RETRIES       Default nextest retries per round.
  FLAKY_PARTITION     Default nextest partition.
  FLAKY_SEED          Default seed (falls back to $GITHUB_RUN_ID).

Security: the helper is intended to run with a trusted copy of this script.
The workflow YAML is maintainer-owned because agents cannot edit
.github/workflows/*. See docs/AGENTS-OPS.md.
EOF
}

die() {
  echo "flaky: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

require_int() {
  local name="$1" value="$2"
  [[ "$value" =~ ^[0-9]+$ ]] || die "$name must be a non-negative integer"
}

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

FLAKY_TMP_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/flaky.XXXXXX")"
cleanup_tmp() {
  rm -rf -- "$FLAKY_TMP_ROOT"
}
trap cleanup_tmp EXIT

tmp_root() {
  mktemp -d "${FLAKY_TMP_ROOT}/run.XXXXXX"
}

# Keep credential-like strings out of PR comments and logs. The original test
# log is untrusted input, even when the failure itself is real.
redact_stream() {
  sed -E \
    -e 's/github[_]pat_[A-Za-z0-9_]{20,}/[REDACTED]/g' \
    -e 's/gh[pousr]_[A-Za-z0-9]{20,}/[REDACTED]/g' \
    -e 's/(sk-(ant-)?)[A-Za-z0-9_-]{16,}/\1[REDACTED]/g' \
    -e 's/AKIA[0-9A-Z]{16}/[REDACTED]/g' \
    -e 's/([Bb][Ee][Aa][Rr][Ee][Rr][[:space:]]+)[A-Za-z0-9._~+\/=-]+/\1[REDACTED]/g' \
    -e 's/(([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy]|[Aa][Cc][Cc][Ee][Ss][Ss][_-]?[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's/([A-Z0-9_]*(KEY|TOKEN|SECRET|PASSWORD|PASSWD)[A-Z0-9_]*=)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's#(https?://)[^/@[:space:]]+@#\1[REDACTED]@#g' \
    -e 's/("(password|passwd|secret|token|api[_-]?key)"[[:space:]]*:[[:space:]]*")[^"]*/\1[REDACTED]/g' \
    -e 's/(--(token|password|api-key)[ =]+)[^[:space:]]+/\1[REDACTED]/g'
}

# Print the names of failed testcases in one JUnit XML file.
junit_failed() {
  local file="$1"
  awk '
    function attr(line, key,    tag, m) {
      tag = substr(line, index(line, "<testcase"))
      if (match(tag, " " key "=\"[^\"]*\"")) {
        m = substr(tag, RSTART, RLENGTH)
        return substr(m, length(key) + 4, length(m) - length(key) - 4)
      }
      return ""
    }
    function unescape(s) {
      gsub(/&quot;/, "\"", s)
      gsub(/&apos;/, "\047", s)
      gsub(/&lt;/, "<", s)
      gsub(/&gt;/, ">", s)
      gsub(/&amp;/, "\\&", s)
      return s
    }
    /<testcase[[:space:]]/ {
      if (in_case && failed) print unescape(name)
      in_case = 1
      failed = 0
      name = attr($0, "name")
      if ($0 ~ /<(failure|error|flakyFailure|flakyError)([[:space:]>/])/) failed = 1
      if ($0 ~ /\/>[[:space:]]*$/) {
        if (failed) print unescape(name)
        in_case = 0
      }
      next
    }
    in_case && /<(failure|error|flakyFailure|flakyError)([[:space:]>/])/ { failed = 1 }
    in_case && /<\/testcase>/ {
      if (failed) print unescape(name)
      in_case = 0
      next
    }
    END {
      if (in_case && failed) print unescape(name)
    }
  ' "$file"
}

# Print the names of skipped testcases in one JUnit XML file. A skipped rerun
# is not evidence of a pass, so classify_rows refuses to classify instead of
# calling it not-reproduced.
junit_skipped() {
  local file="$1"
  awk '
    function attr(tag,    m) {
      if (match(tag, / name="[^"]*"/)) return substr(tag, RSTART + 7, RLENGTH - 8)
      return ""
    }
    /<testcase[[:space:]]/ {
      if (in_case && skipped) print name
      in_case = 1
      skipped = 0
      tag = substr($0, index($0, "<testcase"))
      name = attr(tag)
      if ($0 ~ /<(skipped)([[:space:]>/])/) skipped = 1
      if ($0 ~ /\/>[[:space:]]*$/) {
        if (skipped) print name
        in_case = 0
      }
      next
    }
    in_case && /<(skipped)([[:space:]>/])/ { skipped = 1 }
    in_case && /<\/testcase>/ {
      if (skipped) print name
      in_case = 0
      next
    }
    END {
      if (in_case && skipped) print name
    }
  ' "$file"
}

# Print the names of testcases that failed an attempt but passed on retry
# (nextest <flakyFailure>/<flakyError>). A test that only ever produces these
# markers still flaked, so classify_rows forces status=flaky for it instead of
# letting a 3/3 count look deterministic.
junit_flaky() {
  local file="$1"
  awk '
    function attr(line,    tag, m) {
      tag = substr(line, index(line, "<testcase"))
      if (match(tag, / name="[^"]*"/)) {
        m = substr(tag, RSTART, RLENGTH)
        return substr(m, 8, length(m) - 8)
      }
      return ""
    }
    /<testcase[[:space:]]/ {
      if (in_case && flaky) print name
      in_case = 1
      flaky = 0
      name = attr($0)
      if ($0 ~ /<(flakyFailure|flakyError)([[:space:]>/])/) flaky = 1
      if ($0 ~ /\/>[[:space:]]*$/) {
        if (flaky) print name
        in_case = 0
      }
      next
    }
    in_case && /<(flakyFailure|flakyError)([[:space:]>/])/ { flaky = 1 }
    in_case && /<\/testcase>/ {
      if (flaky) print name
      in_case = 0
      next
    }
    END {
      if (in_case && flaky) print name
    }
  ' "$file"
}

# Print the name of every testcase in one JUnit XML file. classify_rows uses
# this to prove the test actually ran in every round instead of assuming a
# missing testcase is a pass.
junit_cases() {
  local file="$1"
  awk '
    function attr(s,    idx, rest) {
      idx = index(s, " name=\"")
      if (idx > 0) {
        rest = substr(s, idx + 7)
      } else if (substr(s, 1, 6) == "name=\"") {
        rest = substr(s, 7)
      } else {
        return ""
      }
      return substr(rest, 1, index(rest, "\"") - 1)
    }
    /<testcase[[:space:]]/ {
      tag = substr($0, index($0, "<testcase"))
      name = attr(tag)
      if (name != "") print name
    }
  ' "$file"
}

junit_files_for() {
  local dir="$1" only="${2:-}"
  local pattern='*.xml'
  [ "$only" = "--rounds-only" ] && pattern='round-*.xml'
  find "$dir" -maxdepth 1 -type f -name "$pattern" -print 2>/dev/null \
    | sort
}

read_test_list() {
  local file="$1"
  sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//' "$file" \
    | sed '/^$/d; /^#/d' \
    | sort -u
}

test_matches_failure() {
  # Exact full-name match only. A leaf-name fallback would let tests::foo pass
  # because an unrelated crate-root foo ran, hiding a deterministic failure.
  local test="$1" failed_file="$2"
  grep -Fxq -- "$test" "$failed_file" && return 0
  return 1
}

# Build the classification rows from a failed-test list and rerun JUnit files.
classify_rows() {
  local tests_file="$1" junit_dir="$2"
  local tmp files_file i runs=0 test failures present retried status
  local -a files=()
  tmp="$(tmp_root)"

  files_file="$tmp/junit-files"
  if [ -n "$junit_dir" ]; then
    junit_files_for "$junit_dir" --rounds-only > "$files_file"
  else
    : > "$files_file"
  fi
  while IFS= read -r file; do
    [ -n "$file" ] || continue
    files+=("$file")
    runs=$((runs + 1))
  done < "$files_file"
  if [ "$runs" -eq 0 ]; then
    die "no round-*.xml files found in ${junit_dir:-<unset>}"
  fi

  i=0
  for file in "${files[@]}"; do
    i=$((i + 1))
    junit_failed "$file" | sort -u > "$tmp/fail-$i"
    junit_flaky "$file" | sort -u > "$tmp/flake-$i"
    junit_cases "$file" | sort -u > "$tmp/cases-$i"
    junit_skipped "$file" | sort -u > "$tmp/skip-$i"
  done

  if [ -n "$tests_file" ] && [ -f "$tests_file" ]; then
    read_test_list "$tests_file" > "$tmp/tests"
  else
    cat "$tmp"/fail-* 2>/dev/null | sort -u > "$tmp/tests" || : > "$tmp/tests"
  fi
  if [ ! -s "$tmp/tests" ]; then
    return 0
  fi

  : > "$tmp/rows"
  while IFS= read -r test; do
    [ -n "$test" ] || continue
    failures=0
    retried=0
    present=0
    for ((i = 1; i <= runs; i++)); do
      if test_matches_failure "$test" "$tmp/cases-$i"; then
        present=$((present + 1))
      fi
      if test_matches_failure "$test" "$tmp/fail-$i"; then
        failures=$((failures + 1))
      fi
      if test_matches_failure "$test" "$tmp/flake-$i"; then
        retried=$((retried + 1))
      fi
    done
    if [ "$present" -lt "$runs" ]; then
      # A filter mismatch, skipped test, or partial JUnit must not look like a
      # pass: a deterministic failure could vanish and leave run exiting 0.
      die "test ${test} is missing from a rerun round; refusing to classify"
    fi
    for ((i = 1; i <= runs; i++)); do
      if test_matches_failure "$test" "$tmp/skip-$i"; then
        die "test ${test} was skipped in a rerun round; refusing to classify"
      fi
    done
    if [ "$retried" -gt 0 ]; then
      # At least one round failed an attempt and passed on retry: the test
      # flaked even if every round ended green, so never call it deterministic.
      status="flaky"
    elif [ "$failures" -ge "$runs" ]; then
      status="deterministic"
    elif [ "$failures" -eq 0 ]; then
      status="not-reproduced"
    else
      status="flaky"
    fi
    printf '%s\t%d\t%d\t%s\n' "$status" "$failures" "$runs" "$test" >> "$tmp/rows"
  done < "$tmp/tests"

  sort -t $'\t' -k4,4 "$tmp/rows"
}

rows_to_json() {
  jq -Rn '
    [inputs | split("\t")
      | {status: .[0], failures: (.[1] | tonumber), runs: (.[2] | tonumber), test: .[3]}]
  '
}

rerun_tests() {
  local tests_file="$1" junit_dir="$2" rounds="$3" retries="$4" partition="$5"
  local seed="$6" dry_run="$7"
  local tmp test expression="" first=1 term cargo_bin round rc config junit_abs
  local -a cmd
  tmp="$(tmp_root)"

  read_test_list "$tests_file" > "$tmp/tests"
  if [ ! -s "$tmp/tests" ]; then
    die "no failed tests to rerun in $tests_file"
  fi

  while IFS= read -r test; do
    [ -n "$test" ] || continue
    # nextest filterset strings are unquoted; Rust test names need no quotes.
    term="test(=${test})"
    if [ "$first" -eq 1 ]; then
      expression="$term"
      first=0
    else
      expression="$expression | $term"
    fi
  done < "$tmp/tests"
  expression="(${expression})"

  cargo_bin="${FLAKY_CARGO:-cargo}"
  if [ "$dry_run" -eq 0 ] && ! command -v "$cargo_bin" >/dev/null 2>&1; then
    die "cargo executable not found: $cargo_bin"
  fi
  mkdir -p "$junit_dir"
  if [ "$dry_run" -eq 0 ]; then
    # Only classify the rounds this run writes; drop stale files from an
    # earlier invocation so they cannot skew the verdict.
    find "$junit_dir" -maxdepth 1 -type f -name 'round-*.xml' -delete 2>/dev/null || true
  fi

  for ((round = 1; round <= rounds; round++)); do
    # nextest takes the JUnit path from config, not the CLI: write a
    # per-round config pointing at this round's file.
    config="$tmp/nextest-round-$round.toml"
    junit_abs="$(cd "$junit_dir" && pwd)/round-$round.xml"
    printf '[profile.flaky]\n[profile.flaky.junit]\npath = "%s"\n' "$junit_abs" > "$config"
    cmd=(
      "$cargo_bin" nextest run
      --config-file "$config"
      --profile flaky
      --retries "$retries"
      --partition "$partition"
      --no-fail-fast
      -E "$expression"
    )
    if [ "$dry_run" -eq 1 ]; then
      printf 'dry-run: seed=%s round=%s/%s: ' "$seed" "$round" "$rounds"
      printf '%q ' "${cmd[@]}"
      printf '\n'
      continue
    fi
    echo "Rerunning failed tests with seed ${seed} (round ${round}/${rounds})..." >&2
    # Test binaries inherit the job environment; keep the PAT out of reach of
    # compromised dependencies while cargo and the tests execute. FLAKY_SEED
    # is exported so harnesses that honor a seed env can reproduce the run.
    set +e
    env -u GH_TOKEN FLAKY_SEED="$seed" "${cmd[@]}" 2>&1 | tee "$tmp/round-$round.log"
    rc="${PIPESTATUS[0]}"
    set -e
    # A failed round is expected: every failure is evidence for the classifier.
    echo "Rerun round ${round}/${rounds} exited ${rc}; JUnit: $junit_dir/round-$round.xml" >&2
  done

  # A crashed rerun leaves fewer files than requested. Classifying those would
  # turn a partial result into a false deterministic verdict, so refuse.
  if [ "$dry_run" -eq 0 ]; then
    for ((round = 1; round <= rounds; round++)); do
      [ -f "$junit_dir/round-$round.xml" ] \
        || die "missing JUnit for round $round (${junit_dir}/round-$round.xml); refusing to classify"
    done
  fi
}

ensure_history() {
  local file="$1"
  if [ ! -s "$file" ]; then
    printf '[]\n' > "$file"
  fi
}

history_record() {
  local file="$1" test="$2" status="$3" failures="$4" runs="$5"
  local seed="$6" pr="$7" issue="$8" commit="$9" branch="${10}"
  local entry tmp
  ensure_history "$file"
  entry="$(
    jq -nc \
      --arg test "$test" \
      --arg status "$status" \
      --arg failures "$failures" \
      --arg runs "$runs" \
      --arg seed "$seed" \
      --arg pr "$pr" \
      --arg issue "$issue" \
      --arg commit "$commit" \
      --arg branch "$branch" \
      --arg recorded_at "$(date -u +%Y-%m-%dT%H:%M:%SZ)" \
      --arg repository "${REPO:-}" \
      --arg workflow "${GITHUB_WORKFLOW:-}" \
      --arg run_id "${GITHUB_RUN_ID:-}" \
      --arg run_url "${GITHUB_SERVER_URL:-https://github.com}/${REPO:-}/actions/runs/${GITHUB_RUN_ID:-}" \
      '{
        test: $test,
        status: $status,
        failures: ($failures | tonumber),
        runs: ($runs | tonumber),
        seed: (if $seed == "" then null else $seed end),
        pr: (if $pr == "" then null else ($pr | tonumber) end),
        issue: (if $issue == "" then null else ($issue | tonumber) end),
        commit: (if $commit == "" then null else $commit end),
        branch: (if $branch == "" then null else $branch end),
        repository: $repository,
        workflow: $workflow,
        run_id: $run_id,
        run_url: $run_url,
        recorded_at: $recorded_at
      }'
  )"
  tmp="${file}.tmp.$$"
  jq --argjson entry "$entry" '. + [$entry]' "$file" > "$tmp"
  mv "$tmp" "$file"
}

md_code() {
  # Escape untrusted text for a Markdown table cell: strip control chars,
  # HTML-escape, and neutralize pipes so a crafted row cannot inject markup.
  printf '%s' "$1" | tr '\n\r\t' '   ' | jq -Rsr '@html' | sed 's/|/\&#124;/g'
}

history_summary() {
  # `open` defaults to unique flaky names in this file, not open `flaky`
  # issues: pass --open from the workflow (which queries the API) when the
  # badge must reflect the tracker instead of local history.
  local file="$1" open="$2"
  if [ ! -s "$file" ]; then
    echo "### Flaky test history"
    echo
    echo "No flaky-test history recorded yet."
    return 0
  fi

  local total flaky rate unique_open
  total="$(jq 'length' "$file")"
  flaky="$(jq '[.[] | select(.status == "flaky")] | length' "$file")"
  unique_open="$(jq '[.[] | select(.status == "flaky") | .test] | unique | length' "$file")"
  if [ "$total" -gt 0 ]; then
    rate="$(awk -v f="$flaky" -v t="$total" 'BEGIN { printf "%.1f", (f * 100) / t }')"
  else
    rate="0.0"
  fi
  if [ -z "$open" ] && [ -n "$REPO" ] && command -v gh >/dev/null 2>&1; then
    open="$(gh_api "search/issues?q=repo:${REPO}+is:issue+is:open+label:flaky" \
      --jq '.total_count // empty' 2>/dev/null || true)"
  fi
  [[ "${open:-}" =~ ^[0-9]+$ ]] || open="$unique_open"

  echo "### Flaky test history"
  echo
  echo "\`flaky: ${open} open\`"
  echo
  echo "Flaky rate: **${rate}%** (${flaky} flaky / ${total} classified; target <5%)."
  echo
  if awk -v r="$rate" 'BEGIN { exit !(r >= 5) }'; then
    echo "> **Warning:** the flaky rate is at or above the 5% target."
    echo
  fi
  echo "| Date | Test | Result | Failures | Issue |"
  echo "| --- | --- | --- | --- | --- |"
  jq -r '.[-20:][] | "| \(.recorded_at[0:10]) | <code>\(.test | @html | gsub("\\|"; "&#124;"))</code> | \(.status | @html | gsub("\\|"; "&#124;")) | \(.failures)/\(.runs) | \(if .issue then "#\(.issue)" else "-" end) |"' "$file"
  echo
  echo "| Date | Flaky | Classified |"
  echo "| --- | --- | --- |"
  jq -r '
    [.[] | {date: .recorded_at[0:10], flaky: (.status == "flaky")}]
    | group_by(.date)
    | .[-14:][]
    | "| \(.[0].date) | \(map(select(.flaky)) | length) | \(length) |"
  ' "$file"
}

history_import() {
  local file="$1" classification="$2" seed="$3" pr="$4" issue="$5"
  local commit="$6" branch="$7" status failures runs test
  while IFS=$'\t' read -r status failures runs test; do
    [ -n "${test:-}" ] || continue
    case "$status" in
      flaky | deterministic | not-reproduced) ;;
      *) die "invalid classification status: $status" ;;
    esac
    history_record "$file" "$test" "$status" "$failures" "$runs" \
      "$seed" "$pr" "$issue" "$commit" "$branch"
  done < "$classification"
}

comment_body() {
  local classification="$1" log="$2" seed="$3" junit_dir="$4"
  local flaky deterministic test status failures runs
  flaky="$(awk -F '\t' '$1 == "flaky" { count++ } END { print count + 0 }' "$classification")"
  deterministic="$(awk -F '\t' '$1 == "deterministic" { count++ } END { print count + 0 }' "$classification")"

  echo "## Flaky test triage"
  echo
  if [ "$deterministic" -gt 0 ]; then
    echo "**Deterministic failures (${deterministic}):** these fail in every rerun and are real failures; [\`agent-fix-review\`](../actions/workflows/agent-fix-review.yml) may proceed."
    echo
  fi
  if [ "$flaky" -gt 0 ]; then
    echo "**Flaky failures (${flaky}):** these did not fail consistently. Do not open a \`fix(ci)\` retry loop; quarantine the test and fix it separately."
    echo
  fi
  echo "| Test | Classification | Failures |"
  echo "| --- | --- | --- |"
  while IFS=$'\t' read -r status failures runs test; do
    [ -n "${test:-}" ] || continue
    case "$status" in
      flaky | deterministic | not-reproduced) ;;
      *) status="unknown" ;;
    esac
    # The classification comes from a PR-influenced artifact; escape the test
    # name so a crafted row cannot inject Markdown/HTML into the comment.
    echo "| <code>$(md_code "$test")</code> | ${status} | ${failures}/${runs} |"
  done < "$classification"
  echo
  echo "Failing seed: \`${seed:-unknown}\`"
  echo
  echo "Reproduce with \`RUST_BACKTRACE=1\`:"
  echo
  echo '```bash'
  echo 'RUST_BACKTRACE=1 cargo nextest run --retries 3 --partition count:1/1 -E "test(=<name>)"'
  echo '```'
  echo
  if [ -n "$junit_dir" ] && [ -d "$junit_dir" ]; then
    echo "JUnit artifacts: \`${junit_dir}/round-*.xml\`"
    echo
  fi
  if [ -n "$log" ] && [ -s "$log" ]; then
    echo "<details><summary>Log slice (last 100 lines)</summary>"
    echo
    echo '<pre>'
    # HTML-escape the slice: a raw fence lets ``` or HTML in the log break
    # out of the block and inject content into a PAT-posted comment.
    tail -n 100 "$log" | redact_stream | jq -Rsr '@html'
    echo '</pre>'
    echo
    echo "</details>"
  fi
}

source_file_for_test() {
  local test="$1" explicit="$2"
  local name="${test##*::}"
  local escaped
  # shellcheck disable=SC2016 # the sed character class is literal, not an expansion
  escaped="$(printf '%s' "$name" | sed -E 's/[][(){}.^$*+?|\\]/\\&/g')"
  if [ -n "$explicit" ]; then
    [ -f "$explicit" ] || die "source file not found: $explicit"
    printf '%s\n' "$explicit"
    return 0
  fi
  local matches
  matches="$(
    grep -RlE --include='*.rs' "(^|[[:space:]])fn[[:space:]]+${escaped}([[:space:]]*[(<])" \
      "$REPO_ROOT/src" "$REPO_ROOT/crates" "$REPO_ROOT/tests" 2>/dev/null || true
  )"
  local count
  count="$(printf '%s\n' "$matches" | sed '/^$/d' | wc -l | tr -d ' ')"
  case "$count" in
    0) die "could not find a test function named ${name}; pass --file" ;;
    1) printf '%s\n' "$matches" ;;
    *) die "test function ${name} appears in ${count} files; pass --file" ;;
  esac
}

quarantine_body() {
  local test="$1" issue="$2" seed="$3"
  cat <<EOF
### Flaky test

\`${test}\` failed intermittently and was quarantined by the flaky-test hunter.

- Classification: flaky
- Failing seed: \`${seed:-unknown}\`
- Quarantine issue: #${issue}

Reproduce with the exact test repeated to expose the race:

\`\`\`bash
for i in \$(seq 1 20); do
  RUST_BACKTRACE=1 cargo nextest run --retries 3 --partition count:1/1 -E 'test(=${test})'
done
\`\`\`

A single run with a backtrace:

\`\`\`bash
RUST_BACKTRACE=1 cargo test '${test}' -- --exact --nocapture
\`\`\`

Optional Miri check (when the crate supports it):

\`\`\`bash
cargo +nightly miri test '${test}'
\`\`\`

The quarantine PR adds \`#[ignore]\` plus a \`TODO(#${issue})\` link so the test keeps its history. A human merges the PR; remove the ignore after the fix.
EOF
}

find_or_create_flaky_issue() {
  local test="$1" body="$2" existing
  [ -n "$REPO" ] || die "set GITHUB_REPOSITORY to create a flaky-test issue"
  FLAKY_ISSUE_CREATED=0
  existing="$(
    gh_api --paginate "repos/${REPO}/issues?state=open&labels=flaky&per_page=100" \
      | jq -r --arg title "flaky-test: ${test}" 'first(.[] | select(.title == $title) | .number) // empty'
  )"
  if [ -n "$existing" ]; then
    printf '%s\n' "$existing"
    return 0
  fi
  gh label create flaky --force \
    --color 'D93F0B' --description 'Intermittent test failure' >/dev/null 2>&1 || true
  FLAKY_ISSUE_CREATED=1
  gh_api -X POST "repos/${REPO}/issues" \
    -f "title=flaky-test: ${test}" \
    -f "body=${body}" \
    -f "labels[]=flaky" \
    --jq '.number'
}

quarantine_test() {
  local test="$1" issue="$2" apply="$3" no_pr="$4" explicit_file="$5"
  local seed="$6" base_ref="$7" patch_output="$8" body_output="$9"
  local file name line tmp branch title body existing_pr skip_edit issue_file adopted
  FLAKY_ISSUE_CREATED=0
  name="${test##*::}"
  file="$(source_file_for_test "$test" "$explicit_file")"
  # shellcheck disable=SC2016 # the sed character class is literal, not an expansion
  line="$(grep -m1 -nE "(^|[[:space:]])fn[[:space:]]+$(printf '%s' "$name" | sed -E 's/[][(){}.^$*+?|\\]/\\&/g')([[:space:]]*[(<])" "$file" | cut -d: -f1)"
  [ -n "$line" ] || die "could not locate fn ${name} in ${file}"

  if [ "$line" -gt 1 ] && sed -n "$((line - 1))p" "$file" | grep -q '^[[:space:]]*#\[ignore'; then
    echo "Quarantine already present for ${test} in ${file}; checking the PR." >&2
    skip_edit=1
  else
    skip_edit=0
  fi

  if [ "$apply" -eq 0 ]; then
    issue="${issue:-new}"
  elif [ -z "$issue" ] && [ -n "$REPO" ]; then
    body="$(quarantine_body "$test" "new" "$seed")"
    # Run in this shell, not a command substitution subshell, so FLAKY_ISSUE_CREATED
    # survives for the issue-body PATCH below.
    issue_file="$(tmp_root)/flaky-issue"
    find_or_create_flaky_issue "$test" "$body" > "$issue_file"
    issue="$(cat "$issue_file")"
    [[ "$issue" =~ ^[0-9]+$ ]] || die "could not create or find a flaky-test issue"
  elif [ -z "$issue" ]; then
    die "--apply without GITHUB_REPOSITORY requires --issue N"
  fi

  body="$(quarantine_body "$test" "$issue" "$seed")"
  if [ "${FLAKY_ISSUE_CREATED:-0}" -eq 1 ]; then
    gh_api -X PATCH "repos/${REPO}/issues/${issue}" -f "body=${body}" >/dev/null \
      || echo "::warning::Could not update the flaky issue body for #${issue}" >&2
  fi
  if [ -n "$body_output" ]; then
    printf '%s\n' "$body" > "$body_output"
  fi

  branch="agent/quarantine-${issue}"
  # Keep the title inside the 100-char commitlint limit for long test paths.
  title="test(ci): quarantine flaky test ${name:0:55}"

  # Check for an open PR before touching the worktree. If one exists there is
  # nothing to do, and editing first could discard uncommitted work.
  if [ "$apply" -eq 1 ] && [ "$no_pr" -eq 0 ] && [ -n "$REPO" ]; then
    if ! existing_pr="$(
      gh pr list --repo "$REPO" --head "$branch" --state open \
        --json number --jq '.[0].number // empty'
    )"; then
      die "could not query the quarantine PR for ${test}; refusing to rewrite the branch"
    fi
    if [[ "$existing_pr" =~ ^[0-9]+$ ]]; then
      echo "Quarantine PR for ${test} already open (#${existing_pr}); skipping." >&2
      return 0
    fi
    if ! git -C "$REPO_ROOT" diff --quiet -- "$file"; then
      die "refusing to quarantine ${file}: it has uncommitted changes"
    fi
  fi

  tmp="$(tmp_root)/quarantined.rs"
  if [ "$skip_edit" -eq 0 ]; then
    awk -v line="$line" -v issue="$issue" '
      NR == line {
        print "// TODO(#" issue "): remove #[ignore] after fixing this flaky test."
        print "#[ignore = \"flaky: #" issue "\"]"
      }
      { print }
    ' "$file" > "$tmp"
  else
    cp -- "$file" "$tmp"
  fi

  if [ -n "$patch_output" ]; then
    diff -u "$file" "$tmp" > "$patch_output" || true
  fi

  if [ "$apply" -eq 0 ]; then
    echo "dry-run: would add #[ignore] + TODO(#${issue}) to ${file}:${line}" >&2
    diff -u "$file" "$tmp" || true
    return 0
  fi

  if [ "$skip_edit" -eq 0 ]; then
    chmod --reference="$file" "$tmp"
    mv "$tmp" "$file"
  fi

  if [ "$no_pr" -eq 1 ] || [ -z "$REPO" ]; then
    echo "Applied quarantine to ${file}:${line} (no PR)." >&2
    return 0
  fi

  # #[ignore] is already committed locally, or the quarantine branch already
  # holds it remotely (a previous push failed on an ephemeral runner whose
  # local branch is gone): push the branch and open the PR instead of
  # reporting that nothing changed.
  recover=0
  if git -C "$REPO_ROOT" diff --quiet -- "$file"; then
    if [ "$skip_edit" -eq 1 ]; then
      recover=1
    elif git -C "$REPO_ROOT" fetch --quiet origin "$branch" 2>/dev/null \
      && git -C "$REPO_ROOT" show "origin/${branch}:./${file#"$REPO_ROOT"/}" 2>/dev/null | grep -q '^[[:space:]]*#\[ignore'; then
      recover=1
    fi
  fi
  if [ "$recover" -eq 1 ] && [ "$apply" -ne 0 ] && [ "$no_pr" -eq 0 ] && [ -n "$REPO" ]; then
    echo "Quarantine branch ${branch} exists without an open PR; recovering it." >&2
    if git -C "$REPO_ROOT" rev-parse --verify --quiet "refs/heads/$branch" >/dev/null; then
      git -C "$REPO_ROOT" checkout "$branch"
    else
      git -C "$REPO_ROOT" checkout -B "$branch" "origin/${branch}"
    fi
    git -C "$REPO_ROOT" push --force-with-lease -u origin "$branch"
    gh label create 'agent:quarantine' --force \
      --color 'FBCA04' --description 'Agent quarantine PR for human review' \
      >/dev/null 2>&1 || true
    gh pr create --repo "$REPO" --base "$base_ref" --head "$branch" \
      --title "${title} (#${issue})" --body "$body" \
      --label 'agent:quarantine'
    return 0
  fi
  adopted=0
  if ! git -C "$REPO_ROOT" diff --quiet -- "$file"; then
    if git -C "$REPO_ROOT" ls-remote --exit-code --heads origin "$branch" >/dev/null 2>&1; then
      # A previous run already pushed this exact edit (fresh runner after a
      # failed push): adopt the remote branch instead of force-pushing over
      # possibly human-touched work. Content must match byte for byte.
      git -C "$REPO_ROOT" fetch --quiet origin "$branch" 2>/dev/null || true
      if diff <(git -C "$REPO_ROOT" show "origin/${branch}:./${file#"$REPO_ROOT"/}" 2>/dev/null) "$file" >/dev/null 2>&1; then
        # Discard the identical uncommitted edit so the branch switch below
        # cannot fail on local changes; nothing is lost, the bytes match.
        git -C "$REPO_ROOT" checkout -- "$file"
        git -C "$REPO_ROOT" checkout -B "$branch" "origin/${branch}"
        adopted=1
      else
        die "quarantine branch ${branch} already exists with different content; refusing to force-push"
      fi
    elif [ -n "$base_ref" ]; then
      git -C "$REPO_ROOT" checkout -B "$branch" "origin/${base_ref}"
    else
      git -C "$REPO_ROOT" checkout -B "$branch"
    fi
    if [ "$adopted" -eq 0 ]; then
      git -C "$REPO_ROOT" add -- "$file"
      git -C "$REPO_ROOT" -c user.name="github-actions[bot]" \
        -c user.email="github-actions[bot]@users.noreply.github.com" \
        commit -m "${title} (#${issue})"
    fi
    git -C "$REPO_ROOT" push --force-with-lease -u origin "$branch"
    gh label create 'agent:quarantine' --force \
      --color 'FBCA04' --description 'Agent quarantine PR for human review' \
      >/dev/null 2>&1 || true
    gh pr create --repo "$REPO" --base "$base_ref" --head "$branch" \
      --title "${title} (#${issue})" --body "$body" \
      --label 'agent:quarantine'
  else
    echo "Quarantine edit did not change ${file}; no PR created." >&2
  fi
}

# --- commands --------------------------------------------------------------

cmd_failed() {
  local log="" output=""
  while (($#)); do
    case "$1" in
      --log) need_value "$1" "${2:-}"; log="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown failed argument: $1" ;;
    esac
  done
  [ -n "$log" ] || die "--log is required"
  [ -f "$log" ] || die "log not found: $log"
  local tests clean
  clean="$(sed -e 's/\x1b\[[0-9;]*[A-Za-z]//g' -e 's/\r//g' "$log")"
  tests="$(
    printf '%s\n' "$clean" | sed -nE \
      -e 's/^test[[:space:]]+(.+)[[:space:]]+\.\.\.[[:space:]]+FAILED.*/\1/p' \
      -e 's/^[[:space:]]*(TRY[[:space:]]+[0-9]+[[:space:]]+)?FAIL[[:space:]]+\[[^]]*\][[:space:]]+[^[:space:]]+[[:space:]]+(.+)$/\2/p' \
      | sort -u
  )"
  if [ -z "$tests" ]; then
    if [ -n "$output" ]; then
      : > "$output"
    fi
    return 0
  fi
  if [ -n "$output" ]; then
    printf '%s\n' "$tests" > "$output"
  else
    printf '%s\n' "$tests"
  fi
}

cmd_rerun() {
  local failed_tests="" junit_dir="$JUNIT_DIR" rounds="$ROUNDS" retries="$RETRIES"
  local partition="$PARTITION" seed="$SEED" dry_run=0
  while (($#)); do
    case "$1" in
      --failed-tests) need_value "$1" "${2:-}"; failed_tests="$2"; shift 2 ;;
      --junit-dir) need_value "$1" "${2:-}"; junit_dir="$2"; shift 2 ;;
      --rounds) need_value "$1" "${2:-}"; rounds="$2"; shift 2 ;;
      --retries) need_value "$1" "${2:-}"; retries="$2"; shift 2 ;;
      --partition) need_value "$1" "${2:-}"; partition="$2"; shift 2 ;;
      --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
      --dry-run) dry_run=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown rerun argument: $1" ;;
    esac
  done
  [ -n "$failed_tests" ] || die "--failed-tests is required"
  [ -f "$failed_tests" ] || die "failed-test list not found: $failed_tests"
  require_int "--rounds" "$rounds"
  require_int "--retries" "$retries"
  ((rounds > 0)) || die "--rounds must be greater than zero"
  rerun_tests "$failed_tests" "$junit_dir" "$rounds" "$retries" "$partition" "$seed" "$dry_run"
}

cmd_classify() {
  local failed_tests="" junit_dir="" format="tsv" output=""
  local -a junit_files=()
  while (($#)); do
    case "$1" in
      --failed-tests) need_value "$1" "${2:-}"; failed_tests="$2"; shift 2 ;;
      --junit-dir) need_value "$1" "${2:-}"; junit_dir="$2"; shift 2 ;;
      --junit) need_value "$1" "${2:-}"; junit_files+=("$2"); shift 2 ;;
      --format) need_value "$1" "${2:-}"; format="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown classify argument: $1" ;;
    esac
  done
  if [ -n "$failed_tests" ] && [ ! -f "$failed_tests" ]; then
    die "failed-test list not found: $failed_tests"
  fi
  if [ "${#junit_files[@]}" -gt 0 ]; then
    local tmp i=0 file
    tmp="$(tmp_root)"
    for file in "${junit_files[@]}"; do
      i=$((i + 1))
      [ -f "$file" ] || die "JUnit file not found: $file"
      cp "$file" "$tmp/round-$i.xml"
    done
    junit_dir="$tmp"
  fi
  [ -n "$junit_dir" ] || die "--junit-dir or --junit is required"
  local rows
  rows="$(classify_rows "$failed_tests" "$junit_dir")"
  case "$format" in
    tsv)
      if [ -z "$rows" ]; then
        [ -z "$output" ] || : > "$output"
      elif [ -n "$output" ]; then
        printf '%s\n' "$rows" > "$output"
      else
        printf '%s\n' "$rows"
      fi
      ;;
    json)
      local out="[]"
      [ -z "$rows" ] || out="$(printf '%s\n' "$rows" | rows_to_json)"
      if [ -n "$output" ]; then printf '%s\n' "$out" > "$output"; else printf '%s\n' "$out"; fi
      ;;
    *) die "--format must be tsv or json" ;;
  esac
}

cmd_history() {
  (($# >= 1)) || die "history needs record, import, or summary"
  local sub="$1"
  shift
  case "$sub" in
    record)
      local file="$HISTORY_FILE" test="" status="" failures="0" runs="1"
      local seed="$SEED" pr="" issue="" commit="" branch="" dry_run=0
      while (($#)); do
        case "$1" in
          --file) need_value "$1" "${2:-}"; file="$2"; shift 2 ;;
          --test) need_value "$1" "${2:-}"; test="$2"; shift 2 ;;
          --status) need_value "$1" "${2:-}"; status="$2"; shift 2 ;;
          --failures) need_value "$1" "${2:-}"; failures="$2"; shift 2 ;;
          --runs) need_value "$1" "${2:-}"; runs="$2"; shift 2 ;;
          --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
          --pr) need_value "$1" "${2:-}"; pr="$2"; shift 2 ;;
          --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
          --commit) need_value "$1" "${2:-}"; commit="$2"; shift 2 ;;
          --branch) need_value "$1" "${2:-}"; branch="$2"; shift 2 ;;
          --dry-run) dry_run=1; shift ;;
          -h | --help) usage; exit 0 ;;
          *) die "unknown history record argument: $1" ;;
        esac
      done
      [ -n "$test" ] || die "--test is required"
      case "$status" in
        flaky | deterministic | not-reproduced) ;;
        *) die "--status must be flaky, deterministic, or not-reproduced" ;;
      esac
      require_int "--failures" "$failures"
      require_int "--runs" "$runs"
      if [ "$dry_run" -eq 1 ]; then
        echo "dry-run: would record ${status} ${failures}/${runs} for ${test} in ${file}"
      else
        history_record "$file" "$test" "$status" "$failures" "$runs" \
          "$seed" "$pr" "$issue" "$commit" "$branch"
        echo "Recorded ${status} ${failures}/${runs} for ${test} in ${file}." >&2
      fi
      ;;
    import)
      local file="$HISTORY_FILE" classification="" seed="$SEED" pr="" issue=""
      local commit="" branch="" dry_run=0
      while (($#)); do
        case "$1" in
          --file) need_value "$1" "${2:-}"; file="$2"; shift 2 ;;
          --classification) need_value "$1" "${2:-}"; classification="$2"; shift 2 ;;
          --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
          --pr) need_value "$1" "${2:-}"; pr="$2"; shift 2 ;;
          --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
          --commit) need_value "$1" "${2:-}"; commit="$2"; shift 2 ;;
          --branch) need_value "$1" "${2:-}"; branch="$2"; shift 2 ;;
          --dry-run) dry_run=1; shift ;;
          -h | --help) usage; exit 0 ;;
          *) die "unknown history import argument: $1" ;;
        esac
      done
      [ -n "$classification" ] || die "--classification is required"
      [ -f "$classification" ] || die "classification not found: $classification"
      if [ "$dry_run" -eq 1 ]; then
        echo "dry-run: would import ${classification} into ${file}"
      else
        history_import "$file" "$classification" "$seed" "$pr" "$issue" "$commit" "$branch"
        echo "Imported ${classification} into ${file}." >&2
      fi
      ;;
    summary)
      local file="$HISTORY_FILE" open="" output="" summary=0
      while (($#)); do
        case "$1" in
          --file) need_value "$1" "${2:-}"; file="$2"; shift 2 ;;
          --open) need_value "$1" "${2:-}"; open="$2"; shift 2 ;;
          --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
          --summary) summary=1; shift ;;
          -h | --help) usage; exit 0 ;;
          *) die "unknown history summary argument: $1" ;;
        esac
      done
      local rendered
      rendered="$(history_summary "$file" "$open")"
      if [ "$summary" -eq 1 ] && [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
        printf '%s\n' "$rendered" >> "$GITHUB_STEP_SUMMARY"
      fi
      if [ -n "$output" ]; then
        printf '%s\n' "$rendered" > "$output"
      elif [ "$summary" -eq 0 ]; then
        printf '%s\n' "$rendered"
      fi
      ;;
    -h | --help) usage ;;
    *) die "unknown history command: $sub" ;;
  esac
}

cmd_badge() {
  local open="" repo="$REPO"
  while (($#)); do
    case "$1" in
      --open) need_value "$1" "${2:-}"; open="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; repo="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown badge argument: $1" ;;
    esac
  done
  if [ -z "$open" ] && [ -n "$repo" ] && command -v gh >/dev/null 2>&1; then
    open="$(gh_api "search/issues?q=repo:${repo}+is:issue+is:open+label:flaky" --jq '.total_count // 0' 2>/dev/null || true)"
  fi
  [[ "${open:-}" =~ ^[0-9]+$ ]] || open=0
  # shellcheck disable=SC2016 # literal Markdown backticks
  printf '`flaky: %s open`\n' "$open"
}

cmd_comment() {
  local pr="" repo="$REPO" classification="" log="" seed="$SEED"
  local junit_dir="$JUNIT_DIR" output="" dry_run=0
  while (($#)); do
    case "$1" in
      --pr) need_value "$1" "${2:-}"; pr="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; repo="$2"; shift 2 ;;
      --classification) need_value "$1" "${2:-}"; classification="$2"; shift 2 ;;
      --log) need_value "$1" "${2:-}"; log="$2"; shift 2 ;;
      --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
      --junit-dir) need_value "$1" "${2:-}"; junit_dir="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --dry-run) dry_run=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown comment argument: $1" ;;
    esac
  done
  [ -n "$classification" ] || die "--classification is required"
  [ -f "$classification" ] || die "classification not found: $classification"
  local tmp body
  tmp="$(tmp_root)"
  body="$tmp/comment.md"
  comment_body "$classification" "$log" "$seed" "$junit_dir" > "$body"
  if [ -n "$output" ]; then
    cp "$body" "$output"
  fi
  if [ "$dry_run" -eq 1 ] || [ -z "$pr" ]; then
    cat "$body"
    return 0
  fi
  [ -n "$repo" ] || die "set GITHUB_REPOSITORY or pass --repo"
  local payload="$tmp/payload.json"
  jq -Rs '{body: .}' "$body" > "$payload"
  gh_api --method POST --input "$payload" "repos/${repo}/issues/${pr}/comments" >/dev/null
  echo "Posted flaky-test triage comment on PR #${pr}." >&2
}

cmd_quarantine() {
  local test="" issue="" apply=0 no_pr=0 file="" seed="$SEED" base_ref="$BASE_REF"
  local patch_output="" body_output="" dry_run=0
  while (($#)); do
    case "$1" in
      --test) need_value "$1" "${2:-}"; test="$2"; shift 2 ;;
      --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
      --file) need_value "$1" "${2:-}"; file="$2"; shift 2 ;;
      --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
      --base-ref) need_value "$1" "${2:-}"; base_ref="$2"; shift 2 ;;
      --patch-output) need_value "$1" "${2:-}"; patch_output="$2"; shift 2 ;;
      --body-output) need_value "$1" "${2:-}"; body_output="$2"; shift 2 ;;
      --apply) apply=1; shift ;;
      --no-pr) no_pr=1; shift ;;
      --dry-run) dry_run=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown quarantine argument: $1" ;;
    esac
  done
  [ -n "$test" ] || die "--test is required"
  [ -z "$issue" ] || require_int "--issue" "$issue"
  if [ "$dry_run" -eq 1 ]; then
    apply=0
  fi
  quarantine_test "$test" "$issue" "$apply" "$no_pr" "$file" "$seed" \
    "$base_ref" "$patch_output" "$body_output"
}

cmd_run() {
  local failed_tests="" junit_dir="$JUNIT_DIR" history="$HISTORY_FILE"
  local log="" pr="" seed="$SEED" rounds="$ROUNDS" retries="$RETRIES"
  local partition="$PARTITION" base_ref="$BASE_REF" on_main=0 dry_run=0
  local no_quarantine=0 output=""
  while (($#)); do
    case "$1" in
      --failed-tests) need_value "$1" "${2:-}"; failed_tests="$2"; shift 2 ;;
      --junit-dir) need_value "$1" "${2:-}"; junit_dir="$2"; shift 2 ;;
      --history) need_value "$1" "${2:-}"; history="$2"; shift 2 ;;
      --log) need_value "$1" "${2:-}"; log="$2"; shift 2 ;;
      --pr) need_value "$1" "${2:-}"; pr="$2"; shift 2 ;;
      --seed) need_value "$1" "${2:-}"; seed="$2"; shift 2 ;;
      --rounds) need_value "$1" "${2:-}"; rounds="$2"; shift 2 ;;
      --retries) need_value "$1" "${2:-}"; retries="$2"; shift 2 ;;
      --partition) need_value "$1" "${2:-}"; partition="$2"; shift 2 ;;
      --base-ref) need_value "$1" "${2:-}"; base_ref="$2"; shift 2 ;;
      --on-main) on_main=1; shift ;;
      --no-quarantine) no_quarantine=1; shift ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --dry-run) dry_run=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown run argument: $1" ;;
    esac
  done
  [ -n "$failed_tests" ] || die "--failed-tests is required"
  [ -f "$failed_tests" ] || die "failed-test list not found: $failed_tests"
  require_int "--rounds" "$rounds"
  require_int "--retries" "$retries"
  ((rounds > 0)) || die "--rounds must be greater than zero"

  local tmp rows classification flaky deterministic notreproduced branch
  local -a comment_args
  tmp="$(tmp_root)"
  classification="$tmp/classification.tsv"

  if [ "$dry_run" -eq 0 ]; then
    rerun_tests "$failed_tests" "$junit_dir" "$rounds" "$retries" "$partition" "$seed" 0
  else
    rerun_tests "$failed_tests" "$junit_dir" "$rounds" "$retries" "$partition" "$seed" 1
    if [ -z "$(junit_files_for "$junit_dir")" ]; then
      echo "dry-run: no JUnit files to classify; pass --junit-dir with round-*.xml." >&2
      return 0
    fi
  fi
  rows="$(classify_rows "$failed_tests" "$junit_dir")"
  printf '%s\n' "$rows" > "$classification"

  flaky="$(awk -F '\t' '$1 == "flaky" { count++ } END { print count + 0 }' "$classification")"
  deterministic="$(awk -F '\t' '$1 == "deterministic" { count++ } END { print count + 0 }' "$classification")"
  notreproduced="$(awk -F '\t' '$1 == "not-reproduced" { count++ } END { print count + 0 }' "$classification")"

  branch="${GITHUB_REF_NAME:-$(git -C "$REPO_ROOT" branch --show-current 2>/dev/null || true)}"
  if [ "$dry_run" -eq 0 ]; then
    history_import "$history" "$classification" "$seed" "$pr" "" \
      "${GITHUB_SHA:-$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || true)}" "$branch"
  fi

  if [ -n "$pr" ]; then
    comment_args=(
      --pr "$pr" --classification "$classification" --junit-dir "$junit_dir"
    )
    if [ -n "$log" ]; then comment_args+=(--log "$log"); fi
    if [ -n "$seed" ]; then comment_args+=(--seed "$seed"); fi
    if [ -n "$output" ]; then comment_args+=(--output "$output"); fi
    if [ "$dry_run" -eq 1 ]; then
      comment_args+=(--dry-run)
    fi
    cmd_comment "${comment_args[@]}"
  elif [ -n "$output" ]; then
    comment_body "$classification" "$log" "$seed" "$junit_dir" > "$output"
  fi

  if [ "$on_main" -eq 1 ]; then
    if [ "$no_quarantine" -eq 0 ] && [ "$flaky" -gt 0 ]; then
      while IFS=$'\t' read -r _status _failures _runs test; do
        [ -n "${test:-}" ] || continue
        [ "$_status" = "flaky" ] || continue
        # Base each quarantine PR on the base ref, not the previous
        # quarantine commit, so stacked branches never share commits.
        if [ -n "$base_ref" ] && [ "$dry_run" -eq 0 ]; then
          git -C "$REPO_ROOT" checkout --detach "origin/${base_ref}" >/dev/null
        fi
        quarantine_test "$test" "" $((dry_run == 0 ? 1 : 0)) 0 "" "$seed" \
          "$base_ref" "" ""
      done < "$classification"
    fi
  fi

  if [ "$dry_run" -eq 0 ]; then
    local summary
    summary="$(history_summary "$history" "")"
    printf '%s\n' "$summary" >&2
    if [ -n "${GITHUB_STEP_SUMMARY:-}" ]; then
      printf '%s\n' "$summary" >> "$GITHUB_STEP_SUMMARY"
    fi
  fi

  if [ "$deterministic" -gt 0 ]; then
    echo "flaky: ${deterministic} deterministic failure(s); agent-fix-review may proceed." >&2
    return 1
  fi
  echo "flaky: ${flaky} flaky, ${notreproduced} not-reproduced test(s); no deterministic failure, skip agent-fix-review." >&2
  return 0
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift
case "$COMMAND" in
  failed) cmd_failed "$@" ;;
  rerun) cmd_rerun "$@" ;;
  classify) cmd_classify "$@" ;;
  comment) cmd_comment "$@" ;;
  quarantine) cmd_quarantine "$@" ;;
  history) cmd_history "$@" ;;
  badge) cmd_badge "$@" ;;
  run) cmd_run "$@" ;;
  -h | --help) usage ;;
  *) die "unknown command: $COMMAND" ;;
esac
