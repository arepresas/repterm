#!/usr/bin/env bash
# Verify the vendored egui_term tree is documented and dependency-unique.
#
# This is the check the issue calls the CI "verifier" job. It may fetch crates
# if the local cargo cache or lockfile is incomplete. Run it before opening a
# PR that touches vendor/:
#
#   scripts/check-vendor-sync.sh
#
# Set BASE_REF to the branch the PR targets when origin/main is not fetched,
# for example:
#
#   BASE_REF=origin/main scripts/check-vendor-sync.sh
#
# In CI, check out with `fetch-depth: 0` and set BASE_REF so the changed-file
# check covers the whole branch instead of only the latest commit.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

status=0

fail() {
  echo "error: $*" >&2
  status=1
}

# 1. Every vendored crate must carry its own provenance and patch list.
for dir in vendor/*/; do
  [ -d "$dir" ] || continue
  name="$(basename "$dir")"
  if [ ! -f "${dir}README.repterm.md" ]; then
    fail "vendor/$name is vendored but ${dir}README.repterm.md is missing"
  fi
done

readme="vendor/egui_term/README.repterm.md"
if [ ! -f "$readme" ]; then
  fail "$readme is missing"
else
  meta_value() {
    sed -n "s/^$1=//p" "$readme" | head -n 1
  }

  upstream_url="$(meta_value UPSTREAM_URL)"
  upstream_ref="$(meta_value UPSTREAM_REF)"
  upstream_sha="$(meta_value UPSTREAM_SHA)"

  [ -n "$upstream_url" ] || fail "$readme has no UPSTREAM_URL"
  [ -n "$upstream_ref" ] || fail "$readme has no UPSTREAM_REF"
  if ! printf '%s' "$upstream_sha" | grep -Eq '^[0-9a-f]{40}$'; then
    fail "$readme has an invalid UPSTREAM_SHA: '${upstream_sha}'"
  fi

  # .cargo_vcs_info.json is Cargo's record of the upstream commit. Keep it in
  # step with the human-readable pin so a sync cannot silently point at a
  # different tree.
  vcs_info="vendor/egui_term/.cargo_vcs_info.json"
  if [ ! -f "$vcs_info" ]; then
    fail "$vcs_info is missing"
  else
    vcs_sha="$(sed -n 's/.*"sha1": *"\([0-9a-f]*\)".*/\1/p' "$vcs_info" | head -n 1)"
    if [ -z "$vcs_sha" ]; then
      fail "$vcs_info has no sha1"
    elif [ "$vcs_sha" != "$upstream_sha" ]; then
      fail "$vcs_info says $vcs_sha but $readme pins $upstream_sha"
    fi
  fi
fi

# 2. A vendor change must come with a README.repterm.md update. Documentation
#    files alone do not count as a source change.
#    Prefer an explicit BASE_REF. Fall back to origin/main when it is available;
#    otherwise require BASE_REF so the check cannot silently look at only the
#    latest commit.
base_ref="${BASE_REF:-}"
if [ -z "$base_ref" ]; then
  if git rev-parse --verify --quiet origin/main >/dev/null; then
    base_ref=origin/main
  else
    fail "cannot determine base ref; set BASE_REF (for example origin/main)"
  fi
fi

if [ -n "$base_ref" ] && ! git rev-parse --verify --quiet "${base_ref}^{commit}" >/dev/null; then
  fail "base ref not found: $base_ref"
fi

changed=""
if [ -n "$base_ref" ]; then
  merge_base="$(git merge-base "$base_ref" HEAD 2>/dev/null)" || fail "cannot find merge-base with $base_ref"
  changed="$(git diff --name-only "$merge_base"...HEAD -- vendor 2>/dev/null)" || fail "git diff against $merge_base failed"
fi
changed="${changed}"$'\n'"$(git status --porcelain --untracked-files=all -- vendor | sed 's/^...//')"
changed="$(printf '%s\n' "$changed" | sed '/^$/d' | sort -u)"

if [ -n "$changed" ]; then
  significant="$(printf '%s\n' "$changed" | grep -Ev '^vendor/[^/]+/(README\.repterm\.md|UPSTREAM-TODO\.md)$' || true)"
  if [ -n "$significant" ]; then
    for crate in $(printf '%s\n' "$significant" | sed -n 's|^vendor/\([^/]*\)/.*|\1|p' | sort -u); do
      if ! printf '%s\n' "$changed" | grep -qx "vendor/$crate/README.repterm.md"; then
        fail "vendor/ changed without updating vendor/$crate/README.repterm.md"
        printf '%s\n' "$significant" | sed 's/^/  changed: /' >&2
      fi
    done
  fi
fi

# 3. egui_term must be present exactly once and use one alacritty_terminal.
if ! tree="$(CARGO_TERM_COLOR=never cargo tree --locked -p egui_term --prefix none 2>&1)"; then
  fail "cargo tree --locked -p egui_term failed"
  printf '%s\n' "$tree" >&2
else
  alacritty_versions="$(printf '%s\n' "$tree" | grep -oE 'alacritty_terminal v[0-9]+\.[0-9]+\.[0-9]+' | sort -u || true)"
  egui_term_versions="$(printf '%s\n' "$tree" | grep -oE 'egui_term v[0-9]+\.[0-9]+\.[0-9]+' | sort -u || true)"

  alacritty_count="$(printf '%s\n' "$alacritty_versions" | sed '/^$/d' | wc -l | tr -d ' ')"
  egui_term_count="$(printf '%s\n' "$egui_term_versions" | sed '/^$/d' | wc -l | tr -d ' ')"

  if [ "$alacritty_count" -ne 1 ]; then
    fail "expected one alacritty_terminal version under egui_term, found ${alacritty_count}: ${alacritty_versions:-none}"
  fi
  if [ "$egui_term_count" -ne 1 ]; then
    fail "expected one egui_term version, found ${egui_term_count}: ${egui_term_versions:-none}"
  fi
fi

if ! duplicates="$(CARGO_TERM_COLOR=never cargo tree --locked -d 2>&1)"; then
  fail "cargo tree --locked -d failed"
  printf '%s\n' "$duplicates" >&2
elif printf '%s\n' "$duplicates" | grep -Eq '^(egui_term|alacritty_terminal) v'; then
  fail "duplicate egui_term or alacritty_terminal versions in the dependency graph"
  printf '%s\n' "$duplicates" | grep -E '^(egui_term|alacritty_terminal) v' >&2
fi

if [ "$status" -ne 0 ]; then
  exit 1
fi

echo "vendor sync checks passed"
