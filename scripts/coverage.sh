#!/usr/bin/env bash
# Coverage gate for repterm.
#
# Runs the workspace test suite under llvm-cov, writes an LCOV report, and
# enforces line coverage for the critical domain modules: tools, llm, gitinfo
# (issue #63) plus exec, persistence, workflows, and blocks (issue #156). The
# threshold starts at 70% at 0.5.0 and is ratcheted by +2% per minor release
# until it reaches 85%. Coverage is still collected across the whole workspace;
# GUI code and the ignored E2E suite are deliberately outside the gate instead
# of weakening it with display-dependent tests.
#
# Usage:
#   scripts/coverage.sh
#   COVERAGE_THRESHOLD=72 scripts/coverage.sh
#   COVERAGE_SCOPE='(^|/)(crates/repterm-core/)?src/(tools|llm|gitinfo|exec|persistence|workflows|blocks)[.]rs$' scripts/coverage.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

# Ratchet the default threshold by +2% per minor release from 0.5.0, capped at
# 85%. Releases at 1.0.0 and later use the final 85% threshold.
read -r major minor < <(awk -F'[."]' '
  /^\[package\]/ { in_package = 1; next }
  in_package && /^version = / { print $2, $3; exit }
' Cargo.toml)
if (( major == 0 )); then
  default_threshold=$((70 + 2 * (minor - 5)))
else
  default_threshold=85
fi
if (( default_threshold > 85 )); then
  default_threshold=85
fi
if (( default_threshold < 70 )); then
  default_threshold=70
fi
threshold="${COVERAGE_THRESHOLD:-$default_threshold}"
report="${COVERAGE_LCOV_PATH:-lcov.info}"
# Critical domain modules from issues #63 and #156. Override to inspect a
# narrower or wider set without changing the default gate.
scope="${COVERAGE_SCOPE:-(^|/)(crates/repterm-core/)?src/(tools|llm|gitinfo|exec|persistence|workflows|blocks)[.]rs\$}"

if ! cargo llvm-cov --version >/dev/null 2>&1; then
  echo "error: cargo-llvm-cov is not installed; run: cargo install cargo-llvm-cov --locked" >&2
  exit 2
fi
if ! cargo nextest --version >/dev/null 2>&1; then
  echo "error: cargo-nextest is not installed; run: cargo install cargo-nextest --locked" >&2
  exit 2
fi

# Select the nextest profile through the environment: `cargo llvm-cov` treats
# `--profile` as the Cargo profile, so passing `--profile ci` would look for a
# nonexistent `ci` Cargo profile instead of the nextest one.
NEXTEST_PROFILE=ci cargo llvm-cov nextest --workspace --lcov --output-path "$report"

if [[ ! -s "$report" ]]; then
  echo "error: no coverage report was written to $report" >&2
  exit 1
fi

read -r hit total < <(awk -F: -v scope="$scope" '
  /^SF:/ { keep = ($2 ~ scope) }
  keep && /^LH:/ { hit += $2 }
  keep && /^LF:/ { total += $2 }
  END { print hit + 0, total + 0 }
' "$report")

read -r workspace_hit workspace_total < <(awk -F: '
  /^LH:/ { hit += $2 }
  /^LF:/ { total += $2 }
  END { print hit + 0, total + 0 }
' "$report")

if (( total == 0 )); then
  echo "error: coverage report contains no line data for scope: $scope" >&2
  exit 1
fi

percent="$(awk -v hit="$hit" -v total="$total" 'BEGIN { printf "%.2f", 100 * hit / total }')"
workspace_percent="$(awk -v hit="$workspace_hit" -v total="$workspace_total" 'BEGIN { printf "%.2f", 100 * hit / total }')"
echo "coverage scope: ${scope}"
echo "line coverage: ${percent}% (${hit}/${total}) - minimum ${threshold}%"
echo "workspace line coverage (informational): ${workspace_percent}% (${workspace_hit}/${workspace_total})"
echo "coverage by module:"
awk -F: -v scope="$scope" '
  /^SF:/ {
    keep = ($2 ~ scope)
    name = $2
    if (match(name, /src\/.*$/)) name = substr(name, RSTART)
  }
  keep && /^LH:/ { hit[name] += $2 }
  keep && /^LF:/ { total[name] += $2 }
  END {
    for (name in total) {
      if (total[name] > 0) {
        printf "  %s: %.2f%% (%d/%d)\n", name, 100 * hit[name] / total[name], hit[name] + 0, total[name]
      }
    }
  }
' "$report" | sort

if awk -v percent="$percent" -v threshold="$threshold" 'BEGIN { exit !(percent < threshold) }'; then
  echo "error: line coverage ${percent}% is below the ${threshold}% threshold" >&2
  exit 1
fi
