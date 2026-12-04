#!/usr/bin/env bash
# Coverage gate for repterm.
#
# Runs the workspace test suite under llvm-cov, writes an LCOV report, and
# fails when line coverage drops below the configured threshold. The threshold
# starts at 70% and is ratcheted by +2% per release until it reaches 85%.
#
# Usage:
#   scripts/coverage.sh
#   COVERAGE_THRESHOLD=72 scripts/coverage.sh
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root"

threshold="${COVERAGE_THRESHOLD:-70}"
report="${COVERAGE_LCOV_PATH:-lcov.info}"

if ! cargo llvm-cov --version >/dev/null 2>&1; then
  echo "error: cargo-llvm-cov is not installed; run: cargo install cargo-llvm-cov --locked" >&2
  exit 2
fi

cargo llvm-cov --workspace --lcov --output-path "$report"

if [[ ! -s "$report" ]]; then
  echo "error: no coverage report was written to $report" >&2
  exit 1
fi

read -r hit total < <(awk -F: '
  /^LH:/ { hit += $2 }
  /^LF:/ { total += $2 }
  END { print hit + 0, total + 0 }
' "$report")

if (( total == 0 )); then
  echo "error: coverage report contains no line data" >&2
  exit 1
fi

percent="$(awk -v hit="$hit" -v total="$total" 'BEGIN { printf "%.2f", 100 * hit / total }')"
echo "line coverage: ${percent}% (${hit}/${total}) - minimum ${threshold}%"

if awk -v percent="$percent" -v threshold="$threshold" 'BEGIN { exit !(percent < threshold) }'; then
  echo "error: line coverage ${percent}% is below the ${threshold}% threshold" >&2
  exit 1
fi
