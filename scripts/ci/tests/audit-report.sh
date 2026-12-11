#!/usr/bin/env bash
# Exercise scripts/ci/audit-report.sh without network access.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping audit report tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/ci/audit-report.sh"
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

cat > "$TMP/audit.json" <<'EOF'
{
  "vulnerabilities": {
    "found": true,
    "count": 1,
    "list": [
      {
        "advisory": {
          "id": "RUSTSEC-2026-0001",
          "package": "foo",
          "title": "foo is vulnerable",
          "url": "https://rustsec.org/advisories/RUSTSEC-2026-0001",
          "cvss": "CVSS:3.1/AV:N/AC:L/PR:N/UI:N/S:U/C:H/I:H/A:H"
        },
        "versions": {"patched": [">= 1.2.3"]},
        "package": {"name": "foo", "version": "1.0.0"}
      }
    ]
  }
}
EOF

RC=0
OUT=""
run() {
  set +e
  OUT="$("$HELPER" "$@" 2>&1)"
  RC=$?
  set -e
}

run render --input "$TMP/audit.json"
if [ "$RC" -eq 0 ] && contains "$OUT" "RUSTSEC-2026-0001" \
  && contains "$OUT" "foo" && contains "$OUT" "CVSS:3.1" \
  && contains "$OUT" "cargo update -p foo" \
  && contains "$OUT" ">= 1.2.3"; then
  pass "render includes advisory, crate, CVSS, patched range, and fix command"
else
  fail "render includes advisory, crate, CVSS, patched range, and fix command (rc=$RC): $OUT"
fi

set +e
OUT="$("$HELPER" render < "$TMP/audit.json" 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$OUT" "RUSTSEC-2026-0001"; then
  pass "render reads audit JSON from stdin"
else
  fail "render reads audit JSON from stdin (rc=$RC): $OUT"
fi

printf '{"vulnerabilities":{"found":false,"count":0,"list":[]}}\n' > "$TMP/clean.json"
run render --input "$TMP/clean.json"
if [ "$RC" -eq 0 ] && contains "$OUT" "no known vulnerabilities"; then
  pass "render reports a clean audit"
else
  fail "render reports a clean audit (rc=$RC): $OUT"
fi

printf 'not json\n' > "$TMP/bad.json"
run render --input "$TMP/bad.json"
if [ "$RC" -ne 0 ]; then
  pass "render rejects invalid JSON"
else
  fail "render rejects invalid JSON (rc=$RC): $OUT"
fi

run render --input "$TMP/missing.json"
if [ "$RC" -ne 0 ]; then
  pass "render rejects a missing input file"
else
  fail "render rejects a missing input file (rc=$RC): $OUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi
echo "audit report tests passed"
