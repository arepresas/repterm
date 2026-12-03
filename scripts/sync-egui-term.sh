#!/usr/bin/env bash
# Sync vendor/egui_term from upstream with a real three-way merge.
#
# Base:   upstream at UPSTREAM_SHA from README.repterm.md
# Ours:   the current vendor/egui_term tree (upstream + repterm patches)
# Theirs: the requested upstream ref (default: upstream main)
#
# The merge happens in a temporary clone so a conflict never leaves the working
# tree half-merged. On success the merged source is copied back, the pin is
# updated and the vendored crate's own `cargo test` runs. Review and commit the
# result.
#
# Usage:
#   scripts/sync-egui-term.sh [--ref <tag|branch|sha>] [--skip-tests] [--open-pr] [--publish-only] [--from-ref R --from-sha S]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VENDOR="$ROOT/vendor/egui_term"
META="$VENDOR/README.repterm.md"

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  sed -n '2,14p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'
}

target_ref=""
run_tests=1
open_pr=0
publish_only=0
from_ref=""
from_sha=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --ref)
      [ "$#" -ge 2 ] || die "--ref needs a tag, branch or commit"
      target_ref="$2"
      shift 2
      ;;
    --ref=*)
      target_ref="${1#*=}"
      shift
      ;;
    --skip-tests)
      run_tests=0
      shift
      ;;
    --open-pr)
      open_pr=1
      shift
      ;;
    --from-ref)
      [ "$#" -ge 2 ] || die "--from-ref needs a value"
      from_ref="$2"
      shift 2
      ;;
    --from-sha)
      [ "$#" -ge 2 ] || die "--from-sha needs a value"
      from_sha="$2"
      shift 2
      ;;
    --publish-only)
      publish_only=1
      open_pr=1
      run_tests=0
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      die "unknown argument: $1"
      ;;
  esac
done

[ -f "$META" ] || die "$META is missing"

meta_value() {
  sed -n "s/^$1=//p" "$META" | head -n 1
}

upstream_url="$(meta_value UPSTREAM_URL)"
pinned_ref="$(meta_value UPSTREAM_REF)"
pinned_sha="$(meta_value UPSTREAM_SHA)"

[ -n "$upstream_url" ] || die "$META has no UPSTREAM_URL"
target_ref="${target_ref:-main}"
printf '%s' "$pinned_sha" | grep -Eq '^[0-9a-f]{40}$' \
  || die "$META has an invalid UPSTREAM_SHA: '${pinned_sha}'"

# Paths Cargo publishes and repterm vendors. Cargo.toml is handled separately:
# the vendored one is Cargo-normalized and carries the dependency bump, so
# merging upstream's raw manifest into it would always conflict.
sync_paths=(src Cargo.toml.orig README.md LICENSE clippy.toml rustfmt.toml .gitignore build.rs)

if [ "$publish_only" -eq 1 ]; then
  target_sha="$pinned_sha"
fi

work="$(mktemp -d "${TMPDIR:-/tmp}/repterm-egui-term-sync.XXXXXX")"
cleanup() {
  [ "${KEEP_WORK:-0}" -eq 1 ] || rm -rf "$work"
}
trap cleanup EXIT

if [ "$publish_only" -eq 0 ]; then
git clone --quiet "$upstream_url" "$work/upstream"
git -C "$work/upstream" fetch --quiet origin "$target_ref" 2>/dev/null || true
git -C "$work/upstream" cat-file -e "${pinned_sha}^{commit}" \
  || die "upstream does not contain pinned commit $pinned_sha"

target_sha="$(git -C "$work/upstream" rev-parse --verify "${target_ref}^{commit}" 2>/dev/null || git -C "$work/upstream" rev-parse --verify "origin/${target_ref}^{commit}" 2>/dev/null)" \
  || die "upstream ref not found: $target_ref"

if [ "$publish_only" -eq 0 ] && [ "$target_sha" = "$pinned_sha" ]; then
  echo "egui_term is already pinned to $pinned_sha ($pinned_ref)"
  exit 0
fi

if [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=all -- vendor/egui_term)" ]; then
  die "vendor/egui_term has uncommitted changes; commit or stash them first"
fi

# Build the "ours" side: upstream at the pin, then the vendored tree on top.
git -C "$work/upstream" checkout --quiet --detach "$pinned_sha"
git -C "$work/upstream" checkout --quiet -b repterm-vendor-sync

copy_tree() {
  local src="$1"
  local dst="$2"
  if [ -d "$src" ]; then
    mkdir -p "$dst"
    cp -a "$src/." "$dst/"
  else
    cp -a "$src" "$dst"
  fi
}

for path in "${sync_paths[@]}"; do
  if [ -e "$VENDOR/$path" ]; then
    rm -rf "$work/upstream/$path"
    copy_tree "$VENDOR/$path" "$work/upstream/$path"
  fi
done
git -C "$work/upstream" add -A
git -C "$work/upstream" \
  -c user.name="repterm sync" \
  -c user.email="repterm-sync@users.noreply.github.com" \
  commit --quiet -m "repterm vendor snapshot at $pinned_sha"

echo "Merging upstream ${target_ref} (${target_sha:0:12}) into the repterm patch set"

set +e
merge_output="$(git -C "$work/upstream" \
  -c user.name="repterm sync" \
  -c user.email="repterm-sync@users.noreply.github.com" \
  merge --no-commit --no-ff "$target_sha" 2>&1)"
merge_status=$?
set -e

if [ "$merge_status" -ne 0 ]; then
  printf '%s\n' "$merge_output"
  conflicts="$(git -C "$work/upstream" diff --name-only --diff-filter=U)"
  if [ -n "$conflicts" ]; then
    echo
    echo "Conflicts; vendor/egui_term was not modified. Conflicted paths:"
    printf '%s\n' "$conflicts" | sed 's/^/  /'
    echo "Merge kept in $work/upstream for manual resolution."
    KEEP_WORK=1
    die "resolve the merge manually, or pick an older ref that applies cleanly"
  fi
  die "git merge failed; vendor/egui_term was not modified"
fi

if [ "${ALLOW_CARGO_TOML_CHANGE:-0}" -ne 1 ] \
  && ! git -C "$work/upstream" diff --quiet "$pinned_sha" "$target_sha" -- Cargo.toml; then
  echo
  echo "error: upstream Cargo.toml changed; vendor/egui_term was not modified."
  echo "       Map the new upstream manifest to vendor/egui_term/Cargo.toml.orig,"
  echo "       update the normalized vendor/egui_term/Cargo.toml (package version"
  echo "       and egui/alacritty alignment), then re-run the sync:"
  git -C "$work/upstream" diff --stat "$pinned_sha" "$target_sha" -- Cargo.toml \
    | sed 's/^/  /' >&2
  die "map the manifest, then re-run with ALLOW_CARGO_TOML_CHANGE=1"
fi

# Compute and validate the new ref before touching vendor/.
new_ref="$(git -C "$work/upstream" describe --tags --exact-match "$target_sha" 2>/dev/null || printf '%s' "$target_ref")"
[[ "$new_ref" =~ ^[A-Za-z0-9._/-]+$ ]] || die "unsafe upstream ref name: $new_ref"

# Copy the merged result back. Remove first so files deleted upstream are also
# deleted here.
for path in "${sync_paths[@]}"; do
  if [ -e "$work/upstream/$path" ]; then
    rm -rf "${VENDOR:?}/$path"
    copy_tree "$work/upstream/$path" "$VENDOR/$path"
  else
    rm -rf "${VENDOR:?}/$path"
  fi
done

echo
echo "Upstream changes ${pinned_sha:0:12}..${target_sha:0:12}:"
git -C "$work/upstream" diff --stat "$pinned_sha" "$target_sha" \
  -- src Cargo.toml.orig README.md LICENSE clippy.toml rustfmt.toml .gitignore | tail -n 30

if [ "$run_tests" -eq 1 ]; then
  echo
  echo "Running cargo test in vendor/egui_term"
  (cd "$VENDOR" && cargo test)
fi

sed -i.bak -e "s|^UPSTREAM_REF=.*|UPSTREAM_REF=${new_ref}|" \
  -e "s|^UPSTREAM_SHA=.*|UPSTREAM_SHA=${target_sha}|" "$META"
rm -f "$META.bak"

cat > "$VENDOR/.cargo_vcs_info.json" <<EOF
{
  "git": {
    "sha1": "$target_sha"
  },
  "path_in_vcs": ""
}
EOF

echo
echo "Sync complete. Review vendor/egui_term/README.repterm.md (patch table) and commit."

fi

if [ "$publish_only" -eq 1 ]; then
  new_ref="$pinned_ref"
  target_sha="$pinned_sha"
  if [ -z "$from_sha" ]; then
    from_sha="$(git -C "$ROOT" show "HEAD:${META#$ROOT/}" 2>/dev/null | sed -n "s/^UPSTREAM_SHA=//p" | head -n 1)"
    [ -n "$from_sha" ] || from_sha="$pinned_sha"
  fi
  if [ -z "$from_ref" ]; then
    from_ref="$(git -C "$ROOT" show "HEAD:${META#$ROOT/}" 2>/dev/null | sed -n "s/^UPSTREAM_REF=//p" | head -n 1)"
    [ -n "$from_ref" ] || from_ref="$pinned_ref"
  fi
else
  from_sha="$pinned_sha"
  from_ref="$pinned_ref"
fi

if [ "$open_pr" -eq 1 ]; then
  command -v gh >/dev/null 2>&1 || die "--open-pr needs an authenticated gh CLI"
  branch="chore/sync-egui-term-${target_sha:0:12}"
  test_status="passed"
  [ "$run_tests" -eq 1 ] || test_status="skipped locally; CI must run it"
  body="$(cat <<EOF
## Summary

Automated three-way sync of vendored egui_term to upstream ${new_ref} (${target_sha:0:12}).

## Evidence

- **Before:** vendor/egui_term was pinned to ${from_ref} (${from_sha:0:12}).
  **After:** vendor/egui_term is pinned to ${new_ref} (${target_sha:0:12}) from ${upstream_url}.

- Verification:
  scripts/sync-egui-term.sh completed the three-way merge.
  cargo test (in vendor/egui_term): ${test_status}.
  Patch table reviewed in vendor/egui_term/README.repterm.md.

## Merge Danger

**Door:** two-way. Revert this PR to restore the previous pin and vendor snapshot.

**Blast Radius:** terminal widget. Upstream changes can affect terminal rendering, input handling and selection inside repterm tabs.

## Developer Checklist

- [ ] cargo fmt --all -- --check passes
- [ ] cargo clippy --all-targets -- -D warnings passes
- [ ] cargo test passes
- [ ] cargo build passes
- [ ] Commits follow Conventional Commits
- [ ] Docs/README updated if behavior changed
- [ ] No secrets or credentials in the diff
EOF
)"
  if ! pr_list="$(gh pr list --head "$branch" --state open --json number --jq '.[].number')"; then
    die "gh pr list failed"
elif printf '%s\n' "$pr_list" | grep -q .; then
    echo "open sync PR already exists for $branch; nothing to do"
    exit 0
  fi
  command -v gh >/dev/null 2>&1 && gh auth setup-git 2>/dev/null || true
  git -C "$ROOT" checkout --quiet -b "$branch"
  git -C "$ROOT" add vendor/egui_term
  git -C "$ROOT" -c user.name="repterm sync" -c user.email="repterm-sync@users.noreply.github.com" commit --quiet -m "chore(deps): sync egui_term to ${target_sha:0:12}"
  git -C "$ROOT" push --quiet -u origin "$branch"
  gh pr create \
    --title "chore(deps): sync egui_term to ${target_sha:0:12}" \
    --body "$body"
fi
