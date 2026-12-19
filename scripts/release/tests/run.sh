#!/usr/bin/env bash
# shellcheck disable=SC2016
# Exercise scripts/release/release-check.sh without network or Docker.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping release helper tests"; exit 0; }
command -v git >/dev/null 2>&1 || { echo "git not installed; skipping release helper tests"; exit 0; }
command -v sha256sum >/dev/null 2>&1 || { echo "sha256sum not installed; skipping release helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/release/release-check.sh"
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
  if shellcheck -x "$ROOT"/scripts/release/*.sh "$ROOT"/scripts/release/tests/*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

write_repo_files() {
  local dir="$1" version="$2" previous_clause="$3"
  cat > "$dir/Cargo.toml" <<EOF
[package]
name = "repterm"
version = "$version"
edition = "2021"
EOF
  cat > "$dir/CHANGELOG.md" <<EOF
# Changelog

## [$version](https://example.test/compare/v0.7.0...v$version) (2026-12-10)

### Features

* add release readiness

### Bug Fixes

* handle startup
EOF
  if [ "$previous_clause" = "previous" ]; then
    cat >> "$dir/CHANGELOG.md" <<'EOF'

## [0.7.0](https://example.test/compare/v0.6.0...v0.7.0) (2026-12-08)
EOF
  fi
  cat > "$dir/.release-please-manifest.json" <<EOF
{
  ".": "$version"
}
EOF
}

REPO_DIR="$TMP/repo"
mkdir -p "$REPO_DIR"
cp "$ROOT/commitlint.config.js" "$ROOT/release-please-config.json" "$REPO_DIR/"
git -C "$REPO_DIR" init -q
git -C "$REPO_DIR" config user.name "Release Test"
git -C "$REPO_DIR" config user.email "release-test@example.test"
git -C "$REPO_DIR" config commit.gpgsign false

write_repo_files "$REPO_DIR" "0.7.0" "previous"
git -C "$REPO_DIR" add -A
git -C "$REPO_DIR" commit -q -m "chore: initial release"
git -C "$REPO_DIR" tag v0.7.0

git -C "$REPO_DIR" commit -q --allow-empty -m "feat(ci): add release readiness"
git -C "$REPO_DIR" commit -q --allow-empty -m "fix(app): handle startup"

write_repo_files "$REPO_DIR" "0.8.0" "none"
cat >> "$REPO_DIR/CHANGELOG.md" <<'EOF'

## [0.7.0](https://example.test/compare/v0.6.0...v0.7.0) (2026-12-08)
EOF
git -C "$REPO_DIR" add -A
git -C "$REPO_DIR" commit -q -m "chore(release): release 0.8.0"

RC=0
OUTPUT=""
run_check() {
  local name="$1"
  shift
  set +e
  OUTPUT="$(bash "$HELPER" check --repo-root "$REPO_DIR" "$@" 2>&1)"
  RC=$?
  set -e
  printf '%s\n' "$OUTPUT" > "$TMP/check-$name.out"
}

run_check ok --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 0 ] && contains "$OUTPUT" '**Result:** `ready`' \
  && contains "$OUTPUT" 'Cargo.toml version matches 0.8.0'; then
  pass "valid Release PR passes"
else
  fail "valid Release PR passes (rc=$RC): $OUTPUT"
fi

run_check issue-title --title "chore(release): 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 0 ]; then
  pass "title without the word release is accepted"
else
  fail "title without the word release is accepted (rc=$RC): $OUTPUT"
fi

run_check shallow --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref HEAD
if [ "$RC" -eq 0 ] && contains "$OUTPUT" 'inferred the feat bump from CHANGELOG.md'; then
  pass "shallow history falls back to the CHANGELOG bump"
else
  fail "shallow history falls back to the CHANGELOG bump (rc=$RC): $OUTPUT"
fi

run_check bad-title --title "chore(release): release 0.8.1" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" 'does not match the Release PR version 0.8.1'; then
  pass "version mismatch is blocked"
else
  fail "version mismatch is blocked (rc=$RC): $OUTPUT"
fi

printf '{".": ""}\n' > "$REPO_DIR/.release-please-manifest.json"
run_check bad-manifest --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" 'could not read a root version'; then
  pass "unreadable manifest is blocked"
else
  fail "unreadable manifest is blocked (rc=$RC): $OUTPUT"
fi
git -C "$REPO_DIR" checkout -- .release-please-manifest.json

run_check bad-bump --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --previous-version 0.6.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" 'expected feat bump 0.7.0'; then
  pass "semver bump mismatch is blocked"
else
  fail "semver bump mismatch is blocked (rc=$RC): $OUTPUT"
fi

awk '/^### Features$/ && !done { print; print "TODO: fill this in"; done = 1; next } { print }' \
  "$REPO_DIR/CHANGELOG.md" > "$TMP/CHANGELOG.todo"
mv "$TMP/CHANGELOG.todo" "$REPO_DIR/CHANGELOG.md"
run_check todo --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" 'TODO'; then
  pass "changelog TODO is blocked"
else
  fail "changelog TODO is blocked (rc=$RC): $OUTPUT"
fi
git -C "$REPO_DIR" checkout -- CHANGELOG.md

git -C "$REPO_DIR" commit -q --allow-empty -m "feat(always): invalid scope"
run_check bad-scope --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" "scope 'always' not allowed"; then
  pass "invalid commitlint scope is blocked"
else
  fail "invalid commitlint scope is blocked (rc=$RC): $OUTPUT"
fi
git -C "$REPO_DIR" reset -q --hard HEAD~1

git -C "$REPO_DIR" commit -q --allow-empty -m "fixup! feat(ci): add release readiness"
run_check fixup --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 1 ] && contains "$OUTPUT" 'fixup/squash commit'; then
  pass "fixup commit is blocked"
else
  fail "fixup commit is blocked (rc=$RC): $OUTPUT"
fi
git -C "$REPO_DIR" reset -q --hard HEAD~1

set +e
NOTES="$(bash "$HELPER" notes --repo-root "$REPO_DIR" --base-ref v0.7.0 \
  --version 0.8.0 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$NOTES" "### Highlights" \
  && contains "$NOTES" "add release readiness" \
  && contains "$NOTES" "handle startup" \
  && contains "$NOTES" "### Breaking" \
  && contains "$NOTES" "### Platform support" \
  && contains "$NOTES" "build-only release targets" \
  && contains "$NOTES" "Linux-only" \
  && contains "$NOTES" "### Upgrade steps"; then
  pass "notes drafts Highlights, Breaking, Platform support and Upgrade steps"
else
  fail "notes drafts Highlights, Breaking, Platform support and Upgrade steps (rc=$RC): $NOTES"
fi

git -C "$REPO_DIR" commit -q --allow-empty -m "feat(ci)!: drop legacy config"
set +e
NOTES="$(bash "$HELPER" notes --repo-root "$REPO_DIR" --base-ref v0.7.0 \
  --version 0.8.0 2>&1)"
RC=$?
set -e
BREAKING_SECTION="$(printf '%s\n' "$NOTES" \
  | awk '/^### Breaking$/{inside=1; next} /^### (Platform support|Upgrade steps)$/{inside=0} inside')"
if [ "$RC" -eq 0 ] && contains "$BREAKING_SECTION" "drop legacy config"; then
  pass "notes lists breaking commits under Breaking"
else
  fail "notes lists breaking commits under Breaking (rc=$RC): $NOTES"
fi
run_check breaking --title "chore(release): release 0.8.0" \
  --base-ref v0.7.0 --commit-base-ref v0.7.0
if [ "$RC" -eq 0 ]; then
  pass "pre-1.0 breaking commit bumps the minor version"
else
  fail "pre-1.0 breaking commit bumps the minor version (rc=$RC): $OUTPUT"
fi
git -C "$REPO_DIR" reset -q --hard HEAD~1

cat > "$TMP/repterm" <<'EOF'
#!/usr/bin/env bash
printf 'repterm 0.8.0\n'
EOF
chmod +x "$TMP/repterm"
printf '{}\n' > "$REPO_DIR/sbom.json"
mkdir -p "$REPO_DIR/dist"
printf '{}\n' > "$REPO_DIR/dist/artifact.sbom.json"

mkdir -p "$TMP/sums"
printf 'artifact\n' > "$TMP/sums/artifact.txt"
(cd "$TMP/sums" && sha256sum artifact.txt > SHA256SUMS)

DEB=""
if command -v dpkg-deb >/dev/null 2>&1; then
  mkdir -p "$TMP/debroot/DEBIAN" "$TMP/debroot/usr/bin"
  cat > "$TMP/debroot/DEBIAN/control" <<'EOF'
Package: repterm
Version: 0.8.0
Architecture: amd64
Maintainer: repterm maintainers <noreply@github.com>
Description: release smoke fixture
EOF
  cp "$TMP/repterm" "$TMP/debroot/usr/bin/repterm"
  chmod 755 "$TMP/debroot/usr/bin/repterm"
  dpkg-deb --build --root-owner-group "$TMP/debroot" \
    "$TMP/repterm_0.8.0_amd64.deb" >/dev/null
  DEB="$TMP/repterm_0.8.0_amd64.deb"
fi

set +e
SMOKE="$(bash "$HELPER" smoke --repo-root "$REPO_DIR" --version 0.8.0 \
  --binary "$TMP/repterm" ${DEB:+--deb "$DEB"} \
  --sums "$TMP/sums/SHA256SUMS" --sbom "$REPO_DIR/sbom.json" 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$SMOKE" '**Result:** `ready`' \
  && contains "$SMOKE" 'repterm --version reports 0.8.0' \
  && contains "$SMOKE" 'SHA256SUMS verifies' \
  && contains "$SMOKE" 'SBOM present'; then
  pass "artifact smoke passes"
else
  fail "artifact smoke passes (rc=$RC): $SMOKE"
fi
if [ -z "$DEB" ]; then
  echo "dpkg-deb not installed; skipping .deb metadata assertion"
elif contains "$SMOKE" '.deb control Version is 0.8.0'; then
  pass ".deb control metadata is checked"
else
  fail ".deb control metadata is checked (rc=$RC): $SMOKE"
fi

set +e
SMOKE_DISCOVERY="$(bash "$HELPER" smoke --repo-root "$REPO_DIR" --version 0.8.0 \
  --binary "$TMP/repterm" ${DEB:+--deb "$DEB"} \
  --sums "$TMP/sums/SHA256SUMS" 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$SMOKE_DISCOVERY" 'artifact.sbom.json'; then
  pass "artifact smoke discovers a *.sbom.json release artifact"
else
  fail "artifact smoke discovers a *.sbom.json release artifact (rc=$RC): $SMOKE_DISCOVERY"
fi

mkdir -p "$TMP/empty-root"
set +e
SMOKE="$(bash "$HELPER" smoke --repo-root "$TMP/empty-root" --version 0.8.0 \
  --binary "$TMP/repterm" 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 1 ] && contains "$SMOKE" 'SBOM missing'; then
  pass "missing SBOM is blocked"
else
  fail "missing SBOM is blocked (rc=$RC): $SMOKE"
fi

set +e
SMOKE="$(bash "$HELPER" smoke --repo-root "$TMP/empty-root" --version 0.8.0 \
  --binary "$TMP/repterm" --allow-missing-sbom 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$SMOKE" 'SBOM missing'; then
  pass "--allow-missing-sbom downgrades the SBOM check"
else
  fail "--allow-missing-sbom downgrades the SBOM check (rc=$RC): $SMOKE"
fi

set +e
SMOKE="$(bash "$HELPER" smoke --repo-root "$REPO_DIR" --version 0.8.1 \
  --binary "$TMP/repterm" --allow-missing-sbom 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 1 ] && contains "$SMOKE" 'does not report 0.8.1'; then
  pass "binary version mismatch is blocked"
else
  fail "binary version mismatch is blocked (rc=$RC): $SMOKE"
fi

set +e
PUBLISH="$(bash "$HELPER" publish --repo-root "$REPO_DIR" --pr 42 \
  --title "chore(release): release 0.8.0" --base-ref v0.7.0 \
  --commit-base-ref v0.7.0 --dry-run 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 0 ] && contains "$PUBLISH" 'User-facing notes draft' \
  && contains "$PUBLISH" 'would remove label release:blocked'; then
  pass "publish dry-run includes notes and removes the label"
else
  fail "publish dry-run includes notes and removes the label (rc=$RC): $PUBLISH"
fi

set +e
PUBLISH="$(bash "$HELPER" publish --repo-root "$REPO_DIR" --pr 42 \
  --title "chore(release): release 0.9.0" --base-ref v0.7.0 \
  --commit-base-ref v0.7.0 --dry-run 2>&1)"
RC=$?
set -e
if [ "$RC" -eq 1 ] && contains "$PUBLISH" 'would add label release:blocked'; then
  pass "publish dry-run blocks a failed check"
else
  fail "publish dry-run blocks a failed check (rc=$RC): $PUBLISH"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All release helper tests passed."
