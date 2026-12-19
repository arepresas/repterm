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

# BSD/macOS sed needs a backup suffix for -i; edit through a temp file instead.
sed_i() {
  local script="$1"
  local file="$2"
  sed "$script" "$file" > "$file.tmp"
  mv "$file.tmp" "$file"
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
cp -R "$ROOT/src" "$ROOT/crates" "$ROOT/docs" "$FIXTURE/"
cp "$ROOT/README.md" "$ROOT/settings.example.json" "$FIXTURE/"
cp "$FIXTURE/README.md" "$TMP/README.good"
cp "$FIXTURE/settings.example.json" "$TMP/settings.good"
cp "$FIXTURE/docs/SECURITY-AGENT.md" "$TMP/security.good"
cp "$FIXTURE/src/app/tools_turn.rs" "$TMP/tools_turn.good"
cp "$FIXTURE/crates/repterm-core/src/exec.rs" "$TMP/exec.good"
cp "$FIXTURE/src/app/footer.rs" "$TMP/footer.good"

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

sed_i '/Ctrl+F3/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "Ctrl+F3"; then
  pass "missing Controls row is reported"
else
  fail "missing Controls row is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i '/### SSH connections/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "missing the '### SSH connections' section"; then
  pass "missing SSH section is reported"
else
  fail "missing SSH section is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i '/ssh_marker_channel/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "SSH docs are missing: ssh_marker_channel"; then
  pass "missing SSH marker doc is reported"
else
  fail "missing SSH marker doc is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i '/font_size/ s/14\.0/13.0/' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "Settings file defaults"; then
  pass "README default drift is reported"
else
  fail "README default drift is reported (rc=$RC): $OUTPUT"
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

sed_i '/\*\*Deny\*\*/d' "$FIXTURE/docs/SECURITY-AGENT.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "PermissionDecision::Deny"; then
  pass "missing approval decision is reported"
else
  fail "missing approval decision is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/security.good" "$FIXTURE/docs/SECURITY-AGENT.md"

# A moved or missing source file must fail closed instead of skipping the check.
mv "$FIXTURE/src/app/tools_turn.rs" "$TMP/tools_turn.absent"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "missing $FIXTURE/src/app/tools_turn.rs"; then
  pass "missing PermissionDecision source is reported"
else
  fail "missing PermissionDecision source is reported (rc=$RC): $OUTPUT"
fi
mv "$TMP/tools_turn.absent" "$FIXTURE/src/app/tools_turn.rs"

mv "$FIXTURE/crates/repterm-core/src/exec.rs" "$TMP/exec.absent"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "missing $FIXTURE/crates/repterm-core/src/exec.rs"; then
  pass "missing ExecRisk source is reported"
else
  fail "missing ExecRisk source is reported (rc=$RC): $OUTPUT"
fi
mv "$TMP/exec.absent" "$FIXTURE/crates/repterm-core/src/exec.rs"

mv "$FIXTURE/src/app/footer.rs" "$TMP/footer.absent"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "missing $FIXTURE/src/app/footer.rs"; then
  pass "missing footer source is reported"
else
  fail "missing footer source is reported (rc=$RC): $OUTPUT"
fi
mv "$TMP/footer.absent" "$FIXTURE/src/app/footer.rs"

# A reformatted enum that yields no variants must not be treated as "nothing to
# document".
sed_i 's/pub enum PermissionDecision {/pub enum RenamedPermissionDecision {/' \
  "$FIXTURE/src/app/tools_turn.rs"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "could not read PermissionDecision variants"; then
  pass "empty PermissionDecision extraction is reported"
else
  fail "empty PermissionDecision extraction is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/tools_turn.good" "$FIXTURE/src/app/tools_turn.rs"

sed_i 's/pub enum ExecRisk {/pub enum RenamedExecRisk {/' \
  "$FIXTURE/crates/repterm-core/src/exec.rs"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "could not read ExecRisk variants"; then
  pass "empty ExecRisk extraction is reported"
else
  fail "empty ExecRisk extraction is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/exec.good" "$FIXTURE/crates/repterm-core/src/exec.rs"

sed_i 's/FOOTER_MIN_WIDTH: f32 = 700.0/FOOTER_MIN_WIDTH: f32 = 640.0/' \
  "$FIXTURE/src/app/footer.rs"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "FOOTER_MIN_WIDTH"; then
  pass "footer width drift is reported"
else
  fail "footer width drift is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/footer.good" "$FIXTURE/src/app/footer.rs"

sed_i 's/Drag a divider between panes with the mouse to resize them/Use splits/' \
  "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "divider resizing"; then
  pass "missing split divider docs are reported"
else
  fail "missing split divider docs are reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i 's/split tree/pane splits/g' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "persisted split trees"; then
  pass "missing session split tree docs are reported"
else
  fail "missing session split tree docs are reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i 's/unsupported newer version/unsupported new version/g' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "Sessions and workspaces section is missing: unsupported newer version"; then
  pass "missing session version recovery docs are reported"
else
  fail "missing session version recovery docs are reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i 's/recovery copy/recovery file/g' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "Sessions and workspaces section is missing: recovery copy"; then
  pass "missing session recovery copy docs are reported"
else
  fail "missing session recovery copy docs are reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i '/### Project environments/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "missing the '### Project environments' section"; then
  pass "missing project environment section is reported"
else
  fail "missing project environment section is reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

sed_i '/<redacted>/d' "$FIXTURE/README.md"
run_check
if [ "$RC" -ne 0 ] && contains "$OUTPUT" "project environment docs are missing: <redacted>"; then
  pass "missing project environment redaction docs are reported"
else
  fail "missing project environment redaction docs are reported (rc=$RC): $OUTPUT"
fi
cp "$TMP/README.good" "$FIXTURE/README.md"

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All docs drift tests passed."
