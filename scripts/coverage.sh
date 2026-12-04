#!/usr/bin/env bash
# Coverage gate for repterm.
#
# Runs the workspace test suite under llvm-cov, writes an LCOV report, and
# enforces line coverage for the initial target modules (tools, llm, gitinfo)
# from issue #63. The threshold starts at 70% and is ratcheted by +2% per minor
# release until it reaches 85%. The full workspace report is still written for
# browsing and future expansion.
#
# Usage:
#   scripts/coverage.sh
#   COVERAGE_THRESHOLD=72 scripts/coverage.sh
#   COVERAGE_SCOPE='src/(tools|llm|gitinfo)[.]rs$' scripts/coverage.sh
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
# Initial scope from issue #63; widen it as coverage improves.
scope="${COVERAGE_SCOPE:-src/(tools|llm|gitinfo)[.]rs\$}"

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

if awk -v percent="$percent" -v threshold="$threshold" 'BEGIN { exit !(percent < threshold) }'; then
  echo "error: line coverage ${percent}% is below the ${threshold}% threshold" >&2
  exit 1
fi
