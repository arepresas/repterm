#!/usr/bin/env bash
# Exercise scripts/release/sbom.sh and sign.sh without network access.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping SBOM/sign tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
SBOM="$ROOT/scripts/release/sbom.sh"
SIGN="$ROOT/scripts/release/sign.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

FAIL=0
pass() { echo "ok - $*"; }
fail() { echo "not ok - $*" >&2; FAIL=1; }

OUT=""
RC=0
run() {
  set +e
  OUT="$("$@" 2>&1)"
  RC=$?
  set -e
}

printf 'artifact\n' > "$TMP/artifact.tar.gz"
run env SBOM_GENERATOR=metadata "$SBOM" generate \
  --repo-root "$ROOT" --artifact "$TMP/artifact.tar.gz"
SBOM_FILE="$TMP/artifact.tar.gz.sbom.json"
if [ "$RC" -eq 0 ] && [ -s "$SBOM_FILE" ] \
  && jq -e '.bomFormat == "CycloneDX" and .metadata.component.name == "repterm"
    and (.components | length > 0)' "$SBOM_FILE" >/dev/null 2>&1; then
  pass "metadata fallback writes a CycloneDX SBOM next to the artifact"
else
  fail "metadata fallback writes a CycloneDX SBOM (rc=$RC): $OUT"
fi
if jq -e '.metadata.component.properties[] | select(.name == "repterm:sha256")' \
  "$SBOM_FILE" >/dev/null 2>&1; then
  pass "SBOM records the artifact checksum"
else
  fail "SBOM records the artifact checksum"
fi

run env SBOM_GENERATOR=metadata "$SBOM" generate \
  --repo-root "$ROOT" --artifact "$TMP/artifact.tar.gz" \
  --output "$TMP/explicit.sbom.json" --format spdx-json
if [ "$RC" -eq 0 ] && jq -e '
    .spdxVersion == "SPDX-2.3"
    and (.packages | length > 1)
    and ([.packages[] | has("licenseConcluded") and has("licenseDeclared")
      and has("copyrightText")] | all)
    and (.relationships | length > 1)
  ' "$TMP/explicit.sbom.json" >/dev/null 2>&1; then
  pass "explicit SPDX output includes dependency packages and required fields"
else
  fail "explicit SPDX output includes dependency packages and required fields (rc=$RC): $OUT"
fi

run "$SBOM" generate --artifact "$TMP/missing.tar.gz"
if [ "$RC" -ne 0 ]; then
  pass "missing artifact is rejected"
else
  fail "missing artifact is rejected (rc=$RC): $OUT"
fi

if command -v gpg >/dev/null 2>&1; then
  export GNUPGHOME="$TMP/gnupg"
  mkdir -p "$GNUPGHOME"
  chmod 700 "$GNUPGHOME"
  gpg --batch --passphrase '' --quick-generate-key \
    'Repterm Test <test@example.invalid>' rsa2048 sign 0 >/dev/null 2>&1

  run "$SIGN" sign "$TMP/artifact.tar.gz"
  if [ "$RC" -eq 0 ] && [ -s "$TMP/artifact.tar.gz.asc" ]; then
    pass "sign writes a detached .asc signature"
  else
    fail "sign writes a detached .asc signature (rc=$RC): $OUT"
  fi

  run "$SIGN" verify "$TMP/artifact.tar.gz.asc"
  if [ "$RC" -eq 0 ]; then
    pass "verify accepts a valid signature"
  else
    fail "verify accepts a valid signature (rc=$RC): $OUT"
  fi

  printf 'changed\n' >> "$TMP/artifact.tar.gz"
  run "$SIGN" verify "$TMP/artifact.tar.gz.asc"
  if [ "$RC" -ne 0 ]; then
    pass "verify rejects a modified artifact"
  else
    fail "verify rejects a modified artifact (rc=$RC): $OUT"
  fi

  mkdir -p "$TMP/dist"
  printf 'one\n' > "$TMP/dist/one"
  printf 'two\n' > "$TMP/dist/two"
  run "$SIGN" sign --dir "$TMP/dist"
  if [ "$RC" -eq 0 ] && [ -s "$TMP/dist/one.asc" ] && [ -s "$TMP/dist/two.asc" ]; then
    pass "sign --dir signs every release file"
  else
    fail "sign --dir signs every release file (rc=$RC): $OUT"
  fi
else
  echo "gpg not installed; skipping signature tests"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi
echo "SBOM/sign tests passed"
