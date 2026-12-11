#!/usr/bin/env bash
# Exercise scripts/check-docs.sh against a temporary copy of the docs.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping docs drift tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/check-docs.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

FAIL=0

pass() {
  echo "ok - $*"
}

fail() {
  echo "not ok - $*" >&2
  FAIL=1
}

contains() {
  case "$1" in
    *"$2"*) return 0 ;;
    *) return 1 ;;
  esac
}

if command -v shellcheck >/dev/null 2>&1; then
  if shellcheck -x "$HELPER" "$ROOT/scripts/docs/tests/"*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

FIXTURE="$TMP/repo"
mkdir -p "$FIXTURE"
cp -R "$ROOT/src" "$ROOT/docs" "$FIXTURE/"
cp "$ROOT/README.md" "$ROOT/settings.example.json" "$FIXTURE/"
cp "$FIXTURE/README.md" "$TMP/README.good"
cp "$FIXTURE/settings.example.json" "$TMP/settings.good"
cp "$FIXTURE/docs/SECURITY-AGENT.md" "$TMP/security.good"

run_check() {
  set +e
  OUTPUT="$(bash "$HELPER" --root "$FIXTURE" 2>&1)"
  RC=$?
  set -e
}

run_check
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "docs match code"; then
  pass "clean tree passes"
else
  fail "clean tree passes (rc=$RC): $OUTPUT"
fi

sed -i '/Ctrl+F3/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "Ctrl+F3"; then
  pass "missing Controls row is reported"
else
  fail "missing Controls row is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

jq '.unexpected_key = true' "$TMP/settings.good" > "$TMP/settings.extra"
mv "$TMP/settings.extra" "$FIXTURE/settings.example.json"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "unexpected_key"; then
  pass "undocumented sample key is reported"
else
  fail "undocumented sample key is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/settings.good" "$FIXTURE/settings.example.json"

sed -i '/\*\*Deny\*\*/d' "$FIXTURE/docs/SECURITY-AGENT.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "PermissionDecision::Deny"; then
  pass "missing approval decision is reported"
else
  fail "missing approval decision is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/security.good" "$FIXTURE/docs/SECURITY-AGENT.md"

sed -i 's/FOOTER_MIN_WIDTH: f32 = 700.0/FOOTER_MIN_WIDTH: f32 = 640.0/' \
  "$FIXTURE/src/app/footer.rs"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "FOOTER_MIN_WIDTH"; then
  pass "footer width drift is reported"
else
  fail "footer width drift is reported (rc=$RC): $OUTPUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All docs drift tests passed."
