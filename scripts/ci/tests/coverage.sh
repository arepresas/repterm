#!/usr/bin/env bash
# Exercise scripts/coverage.sh with a stub cargo and synthetic LCOV reports.
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/coverage.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

FAIL=0
pass() { echo "ok - $*"; }
fail() { echo "not ok - $*" >&2; FAIL=1; }
contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

if command -v shellcheck >/dev/null 2>&1; then
  if shellcheck -x "$HELPER" "$ROOT"/scripts/ci/tests/coverage.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

mkdir -p "$TMP/bin"
cat > "$TMP/bin/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  "llvm-cov --version"|"nextest --version")
    echo "stub 1.0"
    exit 0
    ;;
esac
if [ "$1" = "llvm-cov" ] && [ "$2" = "nextest" ]; then
  report=""
  prev=""
  for arg in "$@"; do
    if [ "$prev" = "--output-path" ]; then report="$arg"; fi
    prev="$arg"
  done
  [ -n "$report" ] || { echo "missing --output-path" >&2; exit 1; }
  cp "${STUB_LCOV:?}" "$report"
  exit 0
fi
echo "unexpected cargo invocation: $*" >&2
exit 1
STUB
chmod +x "$TMP/bin/cargo"

write_entry() {
  local file="$1" hit="$2" total="$3"
  {
    printf 'SF:/repo/%s\n' "$file"
    printf 'LH:%s\n' "$hit"
    printf 'LF:%s\n' "$total"
    printf 'end_of_record\n'
  } >> "$TMP/lcov.info"
}

: > "$TMP/lcov.info"
for file in tools llm gitinfo exec blocks; do
  write_entry "crates/repterm-core/src/${file}.rs" 80 100
done
for file in persistence workflows; do
  write_entry "src/${file}.rs" 80 100
done
write_entry "src/app/gui_only.rs" 0 100

write_only_scope() {
  local file="$1" hit="$2" total="$3"
  : > "$TMP/lcov.info"
  write_entry "$file" "$hit" "$total"
}

RC=0
OUT=""
run_coverage() {
  set +e
  OUT="$(
    env PATH="$TMP/bin:$PATH" \
      STUB_LCOV="$TMP/lcov.info" \
      COVERAGE_LCOV_PATH="$TMP/out.info" \
      "$@" \
      "$HELPER" 2>&1
  )"
  RC=$?
  set -e
}

run_coverage COVERAGE_THRESHOLD=80
if [ "$RC" -eq 0 ] && contains "$OUT" "line coverage: 80.00% (560/700)" \
  && contains "$OUT" "workspace line coverage (informational): 70.00% (560/800)"; then
  pass "gate enforces the seven critical modules and collects the workspace"
else
  fail "gate enforces the seven critical modules and collects the workspace (rc=$RC): $OUT"
fi
for module in exec persistence workflows blocks; do
  if contains "$OUT" "src/${module}.rs: 80.00% (80/100)"; then
    pass "per-module coverage reports src/${module}.rs"
  else
    fail "per-module coverage reports src/${module}.rs (rc=$RC): $OUT"
  fi
done

run_coverage COVERAGE_THRESHOLD=81
if [ "$RC" -ne 0 ] && contains "$OUT" "below the 81% threshold"; then
  pass "gate fails below the threshold"
else
  fail "gate fails below the threshold (rc=$RC): $OUT"
fi

run_coverage COVERAGE_THRESHOLD=80 COVERAGE_SCOPE='(^|/)(crates/repterm-core/)?src/(exec|persistence|workflows|blocks)[.]rs$'
if [ "$RC" -eq 0 ] && contains "$OUT" "line coverage: 80.00% (320/400)"; then
  pass "COVERAGE_SCOPE overrides the enforced modules"
else
  fail "COVERAGE_SCOPE overrides the enforced modules (rc=$RC): $OUT"
fi

write_only_scope "src/app/gui_only.rs" 10 100
run_coverage COVERAGE_THRESHOLD=80
if [ "$RC" -ne 0 ] && contains "$OUT" "contains no line data for scope"; then
  pass "gate fails closed when the scope has no line data"
else
  fail "gate fails closed when the scope has no line data (rc=$RC): $OUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All coverage helper tests passed."
