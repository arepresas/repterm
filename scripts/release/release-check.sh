#!/usr/bin/env bash
# Verify release readiness before a release-please Release PR is merged.
#
# The maintainer-owned agent-release-check workflow calls `check`/`publish` on
# Release PRs and `smoke` after the release workflow has built the artifacts.
# This helper never edits .github/workflows/*; maintainers wire it in.
#
# Checks:
#   - Release PR title is `chore(release): release X.Y.Z` (release-please) and
#     the version is stable semver.
#   - Cargo.toml, .release-please-manifest.json and the title agree.
#   - The bump matches the commits since the previous release: feat/breaking
#     bump minor and fix bumps patch while the major version is 0; breaking
#     bumps major after 1.0.
#   - CHANGELOG.md has the version heading and no TODO/fixup!/squash! markers.
#   - Commit subjects are Conventional Commits with a commitlint scope.
#
# Smoke checks the built artifacts: `repterm --version`, the .deb control
# metadata and contents, an optional ubuntu:24.04 container install,
# SHA256SUMS, and an SBOM.
#
# Usage:
#   scripts/release/release-check.sh check --title "chore(release): release 0.8.0" [options]
#   scripts/release/release-check.sh notes --base-ref v0.7.0 [options]
#   scripts/release/release-check.sh smoke [--binary PATH] [--deb PATH] [options]
#   scripts/release/release-check.sh publish --pr N [--title TITLE] [options]
#
# Environment:
#   GITHUB_REPOSITORY   Owner/repo used by publish.
#   GH_TOKEN            Token for the PR comment and release:blocked label.
set -euo pipefail
# Header length and comparisons are byte-oriented and locale-independent.
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
REPO="${GITHUB_REPOSITORY:-}"

TMP_FILES=()
cleanup_tmp() {
  local file
  for file in "${TMP_FILES[@]:-}"; do
    if [ -n "$file" ]; then
      rm -f -- "$file"
    fi
  done
  return 0
}
trap cleanup_tmp EXIT

ALLOWED_TYPES="feat fix docs style refactor perf test build ci chore revert"
TITLE_RE='^chore\(release\): (release )?v?([0-9]+\.[0-9]+\.[0-9]+)$'
SEMVER_RE='^[0-9]+\.[0-9]+\.[0-9]+$'
CONVENTIONAL_RE='^([a-z]+)(\(([a-z0-9-]+)\))?(!)?:[[:space:]]+.+$'
LABEL_BLOCKED='release:blocked'

usage() {
  cat <<'EOF'
Usage:
  scripts/release/release-check.sh check --title TITLE [options]
  scripts/release/release-check.sh notes [--base-ref REF] [options]
  scripts/release/release-check.sh smoke [options]
  scripts/release/release-check.sh publish --pr N [--title TITLE] [options]

Commands:
  check    Verify the Release PR title, versions, changelog and commits.
           Exits 1 when a check fails; prints a Markdown report.
  notes    Draft user-facing notes (`Highlights`, `Breaking`, `Platform
           support`, `Upgrade steps`) from the commits since --base-ref.
           Read-only.
  smoke    Verify a built binary, .deb, SHA256SUMS and SBOM. With --deb and
           --container, install the .deb in ubuntu:24.04 and run --help.
  publish  Run `check` plus `notes`, post them as a PR comment, and apply or
           remove the release:blocked label. --dry-run prints the body.

Common options:
  --repo-root DIR        Repository root (default: this checkout).
  --base-ref REF         Base branch/release ref (default: origin/main when it
                         exists, otherwise the previous changelog version).
  --head-ref REF         Head ref (default: HEAD).
  --previous-version X   Previous version when it cannot be read from base-ref.
  --commit-base-ref REF  Commit range start (default: tag for the previous
                         version, else --base-ref).
  --title TITLE          Release PR title.
  --version X.Y.Z        Expected version (default: Cargo.toml).
  --output FILE          Write the report/notes to FILE.
  --dry-run              In publish, print the body and label action without
                         calling gh.

Smoke options:
  --binary PATH          Built repterm binary to run with --version.
  --deb PATH             Debian package to inspect/install.
  --sums FILE            SHA256SUMS file to verify.
  --sbom FILE            SBOM file; when omitted, common SBOM names are found.
  --allow-missing-sbom   Warn instead of failing when no SBOM is present.
  --container            Install --deb in the ubuntu:24.04 container.
  --image IMAGE          Container image (default: ubuntu:24.04).

Publish options:
  --pr N                 Pull request number to comment on and label.
  --repo OWNER/REPO      Repository override (default: $GITHUB_REPOSITORY).

The workflow YAML is maintainer-owned because agents cannot edit
.github/workflows/*. See docs/RELEASING.md for the wiring snippet.
EOF
}

die() {
  echo "release-check: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

is_semver() {
  [[ "${1:-}" =~ $SEMVER_RE ]]
}

cargo_version_from_text() {
  awk '
    /^[[:space:]]*\[package\]/ { in_package = 1; next }
    /^[[:space:]]*\[/ { in_package = 0 }
    in_package && /^[[:space:]]*version[[:space:]]*=/ {
      line = $0
      sub(/^[^=]*=[[:space:]]*"/, "", line)
      sub(/".*/, "", line)
      print line
      exit
    }
  '
}

read_cargo_version() {
  cargo_version_from_text < "$1"
}

manifest_version_from_text() {
  if command -v jq >/dev/null 2>&1; then
    jq -r '."." // empty' 2>/dev/null || true
  else
    sed -n 's/^[[:space:]]*"\."[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p'
  fi
}

read_manifest_version() {
  manifest_version_from_text < "$1"
}

changelog_versions() {
  grep -oE '^##[[:space:]]+\[?[0-9]+\.[0-9]+\.[0-9]+' "$1" \
    | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' || true
}

# Fallback for shallow checkouts without tags: infer the bump from the
# release-please section when the commit range is unavailable.
changelog_bump_for_version() {
  local file="$1" version="$2" section
  [ -n "$version" ] || return 1
  section="$(
    awk -v version="$version" '
      BEGIN { gsub(/\./, "\\.", version) }
      $0 ~ "^##[[:space:]]+\\[?" version "\\]?([[:space:](]|$)" { inside = 1; next }
      inside && /^##[[:space:]]/ { exit }
      inside { print }
    ' "$file"
  )"
  if printf '%s\n' "$section" \
    | grep -iE '^###[[:space:]]+.*BREAKING[[:space:]]+CHANGES' >/dev/null; then
    printf 'breaking\n'
  elif printf '%s\n' "$section" | grep -E '^###[[:space:]]+Features' >/dev/null; then
    printf 'feat\n'
  elif printf '%s\n' "$section" | grep -E '^###[[:space:]]+Bug Fixes' >/dev/null; then
    printf 'fix\n'
  else
    return 1
  fi
}

allowed_scopes() {
  local config="$1"
  local scopes
  scopes="$(
    awk '/scope-enum/ { inside = 1; next }
         inside && /^[[:space:]]*\[/ { collect = 1; next }
         collect && /^[[:space:]]*\]/ { exit }
         collect { print }' "$config" \
      | tr '\n' ' ' \
      | grep -oE "'[a-z0-9-]+'" \
      | tr -d "'" \
      | sort -u
  )"
  if [ -z "$scopes" ]; then
    # Keep checking even if commitlint.config.js changes shape; this mirrors
    # the scopes documented in CONTRIBUTING.md.
    scopes="$(printf '%s\n' app chat tools llm shell tabs git ci deps docs test release)"
  fi
  printf '%s\n' "$scopes"
}

has_scope() {
  local scope="$1" config="$2" scopes
  scopes="$(allowed_scopes "$config")"
  # Read all input; `grep -q` can close the pipe early, and `pipefail` would
  # then report a spurious miss when the producer receives SIGPIPE.
  printf '%s\n' "$scopes" | grep -Fx -- "$scope" >/dev/null
}

prev_version_from_ref() {
  local root="$1" ref="$2" value=""
  [ -n "$ref" ] || return 0
  git -C "$root" rev-parse --verify --quiet "$ref" >/dev/null || return 0
  if git -C "$root" cat-file -e "${ref}:.release-please-manifest.json" 2>/dev/null; then
    value="$(git -C "$root" show "${ref}:.release-please-manifest.json" \
      | manifest_version_from_text)"
  fi
  if [ -z "$value" ] && git -C "$root" cat-file -e "${ref}:Cargo.toml" 2>/dev/null; then
    value="$(git -C "$root" show "${ref}:Cargo.toml" | cargo_version_from_text)"
  fi
  printf '%s\n' "$value"
}

commit_base_for() {
  local root="$1" previous="$2" requested="$3" fallback="$4"
  if [ -n "$requested" ]; then
    printf '%s\n' "$requested"
  elif [ -n "$previous" ] \
    && git -C "$root" rev-parse --verify --quiet "v${previous}" >/dev/null; then
    printf '%s\n' "v${previous}"
  elif [ -n "$previous" ] \
    && git -C "$root" rev-parse --verify --quiet "${previous}" >/dev/null; then
    printf '%s\n' "${previous}"
  else
    printf '%s\n' "$fallback"
  fi
}

add_error() {
  ERRORS+=("$1")
}

add_warning() {
  WARNINGS+=("$1")
}

add_ok() {
  OKS+=("$1")
}

collect_commits() {
  local root="$1" range="$2" config="$3"
  local sha subject body type scope bang breaking
  SAW_RELEASABLE=0
  SAW_BREAKING=0
  SAW_FEAT=0

  if [ -z "$range" ]; then
    add_warning "no base ref available; commit checks and the semver bump check were skipped"
    return 0
  fi
  if ! git -C "$root" rev-parse --verify --quiet "${range%%..*}" >/dev/null; then
    add_warning "commit base ${range%%..*} not found; commit checks and the semver bump check were skipped"
    return 0
  fi

  while IFS= read -r sha; do
    [ -n "$sha" ] || continue
    subject="$(git -C "$root" show -s --format=%s "$sha")"
    body="$(git -C "$root" show -s --format=%b "$sha")"

    # Merge commits are not authored Conventional Commits and are ignored.
    [[ "$subject" == Merge\ * ]] && continue

    if [[ "$subject" == fixup!* || "$subject" == squash!* ]]; then
      add_error "commit ${sha:0:8} is a fixup/squash commit: ${subject}"
      continue
    fi
    if [ "${#subject}" -gt 100 ]; then
      add_error "commit ${sha:0:8} subject is longer than 100 characters: ${subject}"
    fi

    if [[ "$subject" =~ $CONVENTIONAL_RE ]]; then
      type="${BASH_REMATCH[1]}"
      scope="${BASH_REMATCH[3]}"
      bang="${BASH_REMATCH[4]}"
      if ! printf '%s\n' " $ALLOWED_TYPES " | grep -F -- " ${type} " >/dev/null; then
        add_error "commit ${sha:0:8} uses an unknown type '${type}': ${subject}"
      fi
      if [ -n "$scope" ] && ! has_scope "$scope" "$config"; then
        add_error "commit ${sha:0:8} uses scope '${scope}' not allowed by commitlint.config.js: ${subject}"
      fi

      breaking=0
      [ -n "$bang" ] && breaking=1
      if printf '%s\n' "$body" | grep -iE '^BREAKING[ -]CHANGE:' >/dev/null; then
        breaking=1
      fi
      if [ "$breaking" -eq 1 ]; then
        SAW_RELEASABLE=1
        SAW_BREAKING=1
      elif [ "$type" = "feat" ]; then
        SAW_RELEASABLE=1
        SAW_FEAT=1
      elif [ "$type" = "fix" ]; then
        SAW_RELEASABLE=1
      fi
    else
      add_error "commit ${sha:0:8} is not a Conventional Commit: ${subject}"
    fi
  done < <(git -C "$root" log --format=%H "$range")
}

expected_version_for() {
  local previous="$1" kind="$2"
  local major minor patch
  major="${previous%%.*}"
  minor="${previous#*.}"
  minor="${minor%%.*}"
  patch="${previous##*.}"

  case "$kind" in
    breaking)
      if [ "$major" -eq 0 ]; then
        printf '%s.%s.0\n' "$major" "$((minor + 1))"
      else
        printf '%s.0.0\n' "$((major + 1))"
      fi
      ;;
    feat)
      printf '%s.%s.0\n' "$major" "$((minor + 1))"
      ;;
    fix)
      printf '%s.%s.%s\n' "$major" "$minor" "$((patch + 1))"
      ;;
    *) return 1 ;;
  esac
}

run_check() {
  local root="$1" title="$2" base_ref="$3" head_ref="$4" previous_override="$5"
  local commit_base_ref="$6" cargo_toml="$7" changelog="$8" manifest="$9"
  local config="${10}"

  ERRORS=()
  WARNINGS=()
  OKS=()
  CHECK_OK=0
  CHECK_VERSION=""
  CHECK_PREVIOUS=""
  CHECK_COMMIT_BASE=""

  if ! is_semver "$(read_cargo_version "$cargo_toml")"; then
    add_error "could not read a stable semver version from ${cargo_toml}"
  fi

  if [[ "$title" =~ $TITLE_RE ]]; then
    CHECK_VERSION="${BASH_REMATCH[2]}"
    add_ok "Release PR title matches the release-please pattern (${CHECK_VERSION})"
  else
    add_error "Release PR title must match 'chore(release): release X.Y.Z', got: ${title}"
  fi

  local cargo_version manifest_version=""
  cargo_version="$(read_cargo_version "$cargo_toml")"
  if [ -n "$CHECK_VERSION" ] && [ "$cargo_version" != "$CHECK_VERSION" ]; then
    add_error "Cargo.toml version ${cargo_version:-<missing>} does not match the Release PR version ${CHECK_VERSION}"
  elif [ -n "$CHECK_VERSION" ]; then
    add_ok "Cargo.toml version matches ${CHECK_VERSION}"
  fi

  if [ -f "$manifest" ]; then
    manifest_version="$(read_manifest_version "$manifest")"
    if [ -n "$manifest_version" ] && [ -n "$CHECK_VERSION" ] \
      && [ "$manifest_version" != "$CHECK_VERSION" ]; then
      add_error ".release-please-manifest.json version ${manifest_version} does not match ${CHECK_VERSION}"
    elif [ -n "$manifest_version" ]; then
      add_ok ".release-please-manifest.json version matches ${CHECK_VERSION}"
    else
      add_error "could not read a root version from ${manifest}"
    fi
  else
    add_error ".release-please-manifest.json not found: ${manifest}"
  fi

  if [ -z "$CHECK_VERSION" ]; then
    add_error "cannot check CHANGELOG.md because the title has no version"
  elif ! grep -qE "^##[[:space:]]+\[?${CHECK_VERSION//./\\.}\]?([[:space:](]|$)" "$changelog"; then
    add_error "CHANGELOG.md has no heading for ${CHECK_VERSION}"
  else
    add_ok "CHANGELOG.md has a ${CHECK_VERSION} section"
  fi

  # Only scan the section for this release; an old released entry may legitimately
  # mention TODO or fixup! without blocking every future release.
  local markers=""
  if [ -n "$CHECK_VERSION" ]; then
    markers="$(
      awk -v version="$CHECK_VERSION" '
        BEGIN { gsub(/\./, "\\.", version) }
        $0 ~ "^##[[:space:]]+\\[?" version "\\]?([[:space:](]|$)" { inside = 1; next }
        inside && /^##[[:space:]]/ { exit }
        inside && /TODO|fixup!|squash!/ { printf "%d:%s\n", NR, $0 }
      ' "$changelog"
    )"
  fi
  if [ -n "$markers" ]; then
    add_error "CHANGELOG.md contains TODO/fixup!/squash! markers:"
    while IFS= read -r line; do
      [ -n "$line" ] && add_error "  CHANGELOG.md:${line}"
    done <<< "$markers"
  else
    add_ok "CHANGELOG.md has no TODO/fixup!/squash! markers"
  fi

  CHECK_PREVIOUS="$previous_override"
  if [ -z "$CHECK_PREVIOUS" ]; then
    CHECK_PREVIOUS="$(prev_version_from_ref "$root" "$base_ref")"
  fi
  if [ -z "$CHECK_PREVIOUS" ]; then
    CHECK_PREVIOUS="$(changelog_versions "$changelog" | sed -n '2p')"
  fi

  CHECK_COMMIT_BASE="$(commit_base_for "$root" "$CHECK_PREVIOUS" "$commit_base_ref" "$base_ref")"

  if [ -n "$CHECK_PREVIOUS" ] && is_semver "$CHECK_PREVIOUS"; then
    add_ok "previous version is ${CHECK_PREVIOUS}"
    if [ -n "$CHECK_COMMIT_BASE" ]; then
      collect_commits "$root" "${CHECK_COMMIT_BASE}..${head_ref}" "$config"
    else
      add_warning "no commit base ref; commit checks and the semver bump check were skipped"
    fi

    local kind="" expected
    if [ -n "$CHECK_VERSION" ] && [ "$CHECK_VERSION" = "$CHECK_PREVIOUS" ]; then
      add_warning "version ${CHECK_VERSION} equals the previous release; skipped the semver bump check"
    else
      if [ "${SAW_RELEASABLE:-0}" -eq 1 ]; then
        if [ "$SAW_BREAKING" -eq 1 ]; then
          kind="breaking"
        elif [ "$SAW_FEAT" -eq 1 ]; then
          kind="feat"
        else
          kind="fix"
        fi
      elif kind="$(changelog_bump_for_version "$changelog" "$CHECK_VERSION")"; then
        add_warning "commit range unavailable; inferred the ${kind} bump from CHANGELOG.md"
      else
        add_warning "no feat/fix/breaking commits found in ${CHECK_COMMIT_BASE:-<base>}..${head_ref}; skipped the semver bump check"
      fi
      if [ -n "$kind" ]; then
        expected="$(expected_version_for "$CHECK_PREVIOUS" "$kind")"
        if [ -n "$CHECK_VERSION" ] && [ "$CHECK_VERSION" != "$expected" ]; then
          add_error "version ${CHECK_VERSION} does not match the expected ${kind} bump ${expected} from ${CHECK_PREVIOUS} (pre-1.0: feat/breaking bump minor, fix bumps patch)"
        elif [ -n "$CHECK_VERSION" ]; then
          add_ok "version ${CHECK_VERSION} matches the expected ${kind} bump from ${CHECK_PREVIOUS}"
        fi
      fi
    fi
  else
    add_warning "no previous release version found; skipped the semver bump check"
  fi

  if [ "${#ERRORS[@]}" -gt 0 ]; then
    CHECK_OK=0
  else
    CHECK_OK=1
  fi
}

render_check_report() {
  local title="$1" base_ref="$2"
  local result="ready"
  [ "$CHECK_OK" -eq 1 ] || result="blocked"

  echo "## Release readiness"
  echo
  echo "**Result:** \`${result}\`"
  echo
  if [ -n "$title" ]; then
    echo "- Release PR title: \`${title}\`"
  fi
  if [ -n "$base_ref" ]; then
    echo "- Base ref: \`${base_ref}\`"
  fi
  if [ -n "$CHECK_VERSION" ]; then
    echo "- Version: \`${CHECK_VERSION}\`"
  fi
  echo
  echo "### Passed"
  echo
  if [ "${#OKS[@]}" -eq 0 ]; then
    echo "- No checks passed."
  else
    local item
    for item in "${OKS[@]}"; do
      echo "- [x] ${item}"
    done
  fi
  echo
  if [ "${#WARNINGS[@]}" -gt 0 ]; then
    echo "### Warnings"
    echo
    local warning
    for warning in "${WARNINGS[@]}"; do
      echo "- ${warning}"
    done
    echo
  fi
  echo "### Blocking issues"
  echo
  if [ "${#ERRORS[@]}" -eq 0 ]; then
    echo "- None."
  else
    local error
    for error in "${ERRORS[@]}"; do
      echo "- ${error}"
    done
    echo
    echo "### Fix"
    echo
    echo "- Run \`cargo fmt --all -- --check\` and the local gates in CONTRIBUTING.md."
    echo "- Re-run release-please after fixing the commits or changelog; do not hand-edit the version in the Release PR."
    echo "- Re-run \`scripts/release/release-check.sh check\` after the update."
  fi
}

run_notes() {
  local root="$1" base_ref="$2" head_ref="$3" version="$4" previous_override="$5" commit_base_ref="$6"
  local previous commit_base sha subject body breaking details
  previous="$previous_override"
  if [ -z "$previous" ]; then
    previous="$(prev_version_from_ref "$root" "$base_ref")"
  fi
  if [ -z "$previous" ]; then
    previous="$(changelog_versions "$root/CHANGELOG.md" | sed -n '2p')"
  fi
  commit_base="$(commit_base_for "$root" "$previous" "$commit_base_ref" "$base_ref")"
  if [ -z "$commit_base" ]; then
    die "notes needs --base-ref or --commit-base-ref"
  fi
  git -C "$root" rev-parse --verify --quiet "$commit_base" >/dev/null \
    || die "commit base not found: $commit_base"

  local -a highlights=()
  local -a breaking_changes=()

  while IFS= read -r sha; do
    [ -n "$sha" ] || continue
    subject="$(git -C "$root" show -s --format=%s "$sha")"
    body="$(git -C "$root" show -s --format=%b "$sha")"
    [[ "$subject" == Merge\ * ]] && continue
    [[ "$subject" == chore\(release\):* ]] && continue
    [[ "$subject" == fixup!* || "$subject" == squash!* ]] && continue

    breaking=0
    [[ "$subject" =~ ^[a-z]+(\([a-z0-9-]+\))?!: ]] && breaking=1
    if printf '%s\n' "$body" | grep -iE '^BREAKING[ -]CHANGE:' >/dev/null; then
      breaking=1
    fi

    if [[ "$subject" =~ ^([a-z]+)(\([a-z0-9-]+\))?!?:[[:space:]]+(.+)$ ]]; then
      details="${BASH_REMATCH[3]}"
      case "${BASH_REMATCH[1]}" in
        feat|fix) highlights+=("- ${details}") ;;
      esac
      if [ "$breaking" -eq 1 ]; then
        breaking_changes+=("- ${details}")
      fi
    fi
  done < <(git -C "$root" log --format=%H "${commit_base}..${head_ref}")

  echo "## User-facing notes draft"
  echo
  if [ -n "$version" ]; then
    echo "Draft for \`${version}\`. Copy it into the GitHub Release body after review."
  else
    echo "Copy this draft into the GitHub Release body after review."
  fi
  echo
  echo "### Highlights"
  echo
  if [ "${#highlights[@]}" -eq 0 ]; then
    echo "- No user-facing features or fixes in this release."
  else
    printf '%s\n' "${highlights[@]}"
  fi
  echo
  echo "### Breaking"
  echo
  if [ "${#breaking_changes[@]}" -eq 0 ]; then
    echo "- None."
  else
    printf '%s\n' "${breaking_changes[@]}"
  fi
  echo
  echo "### Platform support"
  echo
  echo "- Linux is the fully supported platform; macOS and Windows are build-only release targets."
  echo "- Desktop notifications, session CPU/RAM sampling, and the Linux process/services/journal, listening-ports, and container/Kubernetes panels are Linux-only; unsupported footer values and panels show explicit n/a or unavailable states."
  echo "- Tab badges and cross-platform terminal, workspace, Git and AI features remain available on macOS and Windows."
  echo
  echo "### Upgrade steps"
  echo
  if [ "${#breaking_changes[@]}" -eq 0 ]; then
    echo "- No manual migration steps; install the new package as usual."
  else
    echo "- Review the breaking changes above and update any affected automation or config before installing."
  fi
  if [ -n "$version" ]; then
    echo "- Install the Debian package: \`sudo apt install ./repterm_${version}_amd64.deb\`"
  fi
}

cmd_check() {
  local root="$DEFAULT_ROOT" title="" base_ref="" head_ref="HEAD" previous=""
  local commit_base_ref="" output="" version=""
  local cargo_toml="" changelog="" manifest="" config=""
  while (($#)); do
    case "$1" in
      --repo-root) need_value "$1" "${2:-}"; root="$2"; shift 2 ;;
      --title) need_value "$1" "${2:-}"; title="$2"; shift 2 ;;
      --base-ref) need_value "$1" "${2:-}"; base_ref="$2"; shift 2 ;;
      --head-ref) need_value "$1" "${2:-}"; head_ref="$2"; shift 2 ;;
      --previous-version) need_value "$1" "${2:-}"; previous="$2"; shift 2 ;;
      --commit-base-ref) need_value "$1" "${2:-}"; commit_base_ref="$2"; shift 2 ;;
      --version) need_value "$1" "${2:-}"; version="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --cargo-toml) need_value "$1" "${2:-}"; cargo_toml="$2"; shift 2 ;;
      --changelog) need_value "$1" "${2:-}"; changelog="$2"; shift 2 ;;
      --manifest) need_value "$1" "${2:-}"; manifest="$2"; shift 2 ;;
      --config) need_value "$1" "${2:-}"; config="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown check argument: $1" ;;
    esac
  done
  [ -n "$title" ] || die "--title is required"
  cargo_toml="${cargo_toml:-$root/Cargo.toml}"
  changelog="${changelog:-$root/CHANGELOG.md}"
  manifest="${manifest:-$root/.release-please-manifest.json}"
  config="${config:-$root/commitlint.config.js}"
  [ -f "$cargo_toml" ] || die "Cargo.toml not found: $cargo_toml"
  [ -f "$changelog" ] || die "CHANGELOG.md not found: $changelog"
  [ -f "$config" ] || die "commitlint.config.js not found: $config"
  if [ -z "$base_ref" ]; then
    if git -C "$root" rev-parse --verify --quiet origin/main >/dev/null; then
      base_ref="origin/main"
    elif git -C "$root" rev-parse --verify --quiet main >/dev/null; then
      base_ref="main"
    fi
  fi
  run_check "$root" "$title" "$base_ref" "$head_ref" "$previous" \
    "$commit_base_ref" "$cargo_toml" "$changelog" "$manifest" "$config"
  if [ -n "$version" ] && [ -n "$CHECK_VERSION" ] && [ "$version" != "$CHECK_VERSION" ]; then
    add_error "--version ${version} does not match the Release PR version ${CHECK_VERSION}"
    CHECK_OK=0
  fi
  local report
  report="$(render_check_report "$title" "$base_ref")"
  if [ -n "$output" ]; then
    printf '%s\n' "$report" > "$output"
  else
    printf '%s\n' "$report"
  fi
  [ "$CHECK_OK" -eq 1 ]
}

cmd_notes() {
  local root="$DEFAULT_ROOT" base_ref="" head_ref="HEAD" version="" previous=""
  local commit_base_ref="" output=""
  while (($#)); do
    case "$1" in
      --repo-root) need_value "$1" "${2:-}"; root="$2"; shift 2 ;;
      --base-ref) need_value "$1" "${2:-}"; base_ref="$2"; shift 2 ;;
      --head-ref) need_value "$1" "${2:-}"; head_ref="$2"; shift 2 ;;
      --version) need_value "$1" "${2:-}"; version="$2"; shift 2 ;;
      --previous-version) need_value "$1" "${2:-}"; previous="$2"; shift 2 ;;
      --commit-base-ref) need_value "$1" "${2:-}"; commit_base_ref="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown notes argument: $1" ;;
    esac
  done
  if [ -z "$version" ] && [ -f "$root/Cargo.toml" ]; then
    version="$(read_cargo_version "$root/Cargo.toml")"
  fi
  local notes
  notes="$(run_notes "$root" "$base_ref" "$head_ref" "$version" "$previous" "$commit_base_ref")"
  if [ -n "$output" ]; then
    printf '%s\n' "$notes" > "$output"
  else
    printf '%s\n' "$notes"
  fi
}

find_sbom() {
  local root="$1"
  find "$root" -maxdepth 2 -type f \
    \( -iname 'sbom*.json' -o -iname 'sbom*.xml' -o -iname '*spdx*.json' \
       -o -iname '*.sbom.json' -o -iname '*cdx*.json' -o -iname 'bom.json' \) 2>/dev/null \
    | grep -vE '/(target|vendor|node_modules)/' \
    | sort | head -n 1 || true
}

cmd_smoke() {
  local root="$DEFAULT_ROOT" version="" binary="" deb="" sums="" sbom=""
  local allow_missing_sbom=0 container=0 image="ubuntu:24.04"
  local output=""
  while (($#)); do
    case "$1" in
      --repo-root) need_value "$1" "${2:-}"; root="$2"; shift 2 ;;
      --version) need_value "$1" "${2:-}"; version="$2"; shift 2 ;;
      --binary) need_value "$1" "${2:-}"; binary="$2"; shift 2 ;;
      --deb) need_value "$1" "${2:-}"; deb="$2"; shift 2 ;;
      --sums) need_value "$1" "${2:-}"; sums="$2"; shift 2 ;;
      --sbom) need_value "$1" "${2:-}"; sbom="$2"; shift 2 ;;
      --allow-missing-sbom) allow_missing_sbom=1; shift ;;
      --container) container=1; shift ;;
      --image) need_value "$1" "${2:-}"; image="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown smoke argument: $1" ;;
    esac
  done

  if [ -z "$version" ]; then
    [ -f "$root/Cargo.toml" ] || die "Cargo.toml not found: $root/Cargo.toml"
    version="$(read_cargo_version "$root/Cargo.toml")"
  fi
  is_semver "$version" || die "--version must be stable semver, got: $version"

  ERRORS=()
  OKS=()
  WARNINGS=()
  if [ -n "$binary" ]; then
    [ -f "$binary" ] || add_error "binary not found: ${binary}"
    if [ -f "$binary" ]; then
      local out
      if out="$("$binary" --version 2>&1)"; then
        add_ok "repterm --version exits zero"
      else
        add_error "repterm --version failed: ${out}"
      fi
      if [ "$out" = "repterm ${version}" ]; then
        add_ok "repterm --version reports ${version}"
      else
        add_error "repterm --version does not report ${version}: ${out}"
      fi
      if printf '%s\n' "$out" | grep -Eqx 'repterm[[:space:]]+[0-9]+\.[0-9]+\.[0-9]+'; then
        add_ok "repterm --version output is well formed"
      else
        add_error "repterm --version output is not 'repterm X.Y.Z': ${out}"
      fi
    fi
  else
    add_warning "no --binary passed; skipped the repterm --version smoke"
  fi

  if [ -n "$deb" ]; then
    if [ ! -f "$deb" ]; then
      add_error "Debian package not found: ${deb}"
    else
      if command -v dpkg-deb >/dev/null 2>&1; then
        local deb_version
        deb_version="$(dpkg-deb --field "$deb" Version 2>/dev/null | tr -d '[:space:]' || true)"
        if [ "$deb_version" = "$version" ]; then
          add_ok ".deb control Version is ${version}"
        else
          add_error ".deb control Version '${deb_version}' does not match ${version}"
        fi
        if dpkg-deb --contents "$deb" 2>/dev/null \
          | grep -E '(^|[[:space:]])\.?/?usr/bin/repterm$' >/dev/null; then
          add_ok ".deb contains /usr/bin/repterm"
        else
          add_error ".deb does not contain /usr/bin/repterm"
        fi
      else
        add_warning "dpkg-deb not installed; skipped .deb metadata checks"
      fi
      if [[ "$(basename "$deb")" != *"$version"* ]]; then
        add_error ".deb file name does not contain the version ${version}: $(basename "$deb")"
      fi
      if [ "$container" -eq 1 ]; then
        if ! command -v docker >/dev/null 2>&1; then
          add_error "--container requested but docker is not installed"
        else
          local deb_abs
          deb_abs="$(cd -- "$(dirname -- "$deb")" && pwd)/$(basename -- "$deb")"
          if docker run --rm -v "${deb_abs}:/tmp/repterm.deb:ro" "$image" bash -c '
            set -euo pipefail
            export DEBIAN_FRONTEND=noninteractive
            apt-get update >/dev/null
            apt-get install -y --no-install-recommends /tmp/repterm.deb >/dev/null
            repterm --help >/dev/null
          '; then
            add_ok ".deb installs in ${image} and repterm --help succeeds"
          else
            add_error ".deb install smoke failed in ${image}"
          fi
        fi
      fi
    fi
  else
    add_warning "no --deb passed; skipped the Debian package smoke"
  fi

  if [ -n "$sums" ]; then
    if [ ! -f "$sums" ]; then
      add_error "SHA256SUMS not found: ${sums}"
    elif command -v sha256sum >/dev/null 2>&1; then
      local sums_dir sums_base sums_abs
      sums_dir="$(cd -- "$(dirname -- "$sums")" && pwd)"
      sums_base="$(basename -- "$sums")"
      sums_abs="${sums_dir}/${sums_base}"
      # Accept both layouts: the file sits beside the artifacts (release.yml's
      # dist/) or lists paths relative to the repository root.
      if (cd "$sums_dir" && sha256sum -c "$sums_base" >/dev/null 2>&1) \
        || (cd "$root" && sha256sum -c "$sums_abs" >/dev/null 2>&1); then
        add_ok "SHA256SUMS verifies"
      else
        add_error "SHA256SUMS verification failed for ${sums}"
      fi
    else
      add_warning "sha256sum not installed; skipped the checksum check"
    fi
  else
    add_warning "no --sums passed; skipped the SHA256SUMS check"
  fi

  if [ -z "$sbom" ]; then
    sbom="$(find_sbom "$root")"
  fi
  if [ -n "$sbom" ] && [ -s "$sbom" ]; then
    add_ok "SBOM present: ${sbom}"
  elif [ "$allow_missing_sbom" -eq 1 ]; then
    add_warning "SBOM missing; release artifacts should include one (see #64)"
  else
    add_error "SBOM missing; release artifacts must include an SBOM (see #64)"
  fi

  local failed=0
  [ "${#ERRORS[@]}" -eq 0 ] || failed=1
  local report
  report="$(render_smoke_report "$version")"
  if [ -n "$output" ]; then
    printf '%s\n' "$report" > "$output"
  else
    printf '%s\n' "$report"
  fi
  [ "$failed" -eq 0 ]
}

render_smoke_report() {
  local version="$1"
  echo "## Release smoke"
  echo
  if [ "${#ERRORS[@]}" -eq 0 ]; then
    echo "**Result:** \`ready\` (version \`${version}\`)"
  else
    echo "**Result:** \`blocked\` (version \`${version}\`)"
  fi
  echo
  echo "### Passed"
  echo
  if [ "${#OKS[@]}" -eq 0 ]; then
    echo "- No checks passed."
  else
    local item
    for item in "${OKS[@]}"; do
      echo "- [x] ${item}"
    done
  fi
  echo
  if [ "${#WARNINGS[@]}" -gt 0 ]; then
    echo "### Warnings"
    echo
    local warning
    for warning in "${WARNINGS[@]}"; do
      echo "- ${warning}"
    done
    echo
  fi
  echo "### Blocking issues"
  echo
  if [ "${#ERRORS[@]}" -eq 0 ]; then
    echo "- None."
  else
    local error
    for error in "${ERRORS[@]}"; do
      echo "- ${error}"
    done
  fi
}

cmd_publish() {
  local root="$DEFAULT_ROOT" pr="" title="" base_ref="" head_ref="HEAD" previous=""
  local commit_base_ref="" repo="$REPO" dry_run=0 skip_notes=0
  while (($#)); do
    case "$1" in
      --repo-root) need_value "$1" "${2:-}"; root="$2"; shift 2 ;;
      --pr) need_value "$1" "${2:-}"; pr="$2"; shift 2 ;;
      --title) need_value "$1" "${2:-}"; title="$2"; shift 2 ;;
      --base-ref) need_value "$1" "${2:-}"; base_ref="$2"; shift 2 ;;
      --head-ref) need_value "$1" "${2:-}"; head_ref="$2"; shift 2 ;;
      --previous-version) need_value "$1" "${2:-}"; previous="$2"; shift 2 ;;
      --commit-base-ref) need_value "$1" "${2:-}"; commit_base_ref="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; repo="$2"; shift 2 ;;
      --dry-run) dry_run=1; shift ;;
      --skip-notes) skip_notes=1; shift ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown publish argument: $1" ;;
    esac
  done
  [ -n "$pr" ] || die "--pr is required"
  [[ "$pr" =~ ^[0-9]+$ ]] || die "--pr must be numeric"

  local -a gh_repo=()
  if [ -n "$repo" ]; then
    gh_repo=(--repo "$repo")
  fi

  if [ -z "$title" ]; then
    title="$(gh pr view "$pr" "${gh_repo[@]}" --json title --jq .title)"
  fi
  [ -n "$title" ] || die "could not determine the Release PR title; pass --title"

  if [ -z "$base_ref" ]; then
    if git -C "$root" rev-parse --verify --quiet origin/main >/dev/null; then
      base_ref="origin/main"
    elif git -C "$root" rev-parse --verify --quiet main >/dev/null; then
      base_ref="main"
    fi
  fi

  local cargo_toml="$root/Cargo.toml"
  local changelog="$root/CHANGELOG.md"
  local manifest="$root/.release-please-manifest.json"
  local config="$root/commitlint.config.js"

  run_check "$root" "$title" "$base_ref" "$head_ref" "$previous" \
    "$commit_base_ref" "$cargo_toml" "$changelog" "$manifest" "$config"

  local body
  body="$(render_check_report "$title" "$base_ref")"
  if [ "$skip_notes" -eq 0 ]; then
    body="${body}"$'\n\n'"$(run_notes "$root" "$base_ref" "$head_ref" \
      "$CHECK_VERSION" "$CHECK_PREVIOUS" "$commit_base_ref")"
  fi
  body="<!-- agent-release-check -->"$'\n'"${body}"

  if [ "$dry_run" -eq 1 ]; then
    printf '%s\n' "$body"
    echo
    if [ "$CHECK_OK" -eq 1 ]; then
      echo "dry-run: would remove label ${LABEL_BLOCKED} from PR #${pr}"
      return 0
    fi
    echo "dry-run: would add label ${LABEL_BLOCKED} to PR #${pr}"
    return 1
  fi

  local body_file
  body_file="$(mktemp "${TMPDIR:-/tmp}/release-check.XXXXXX")"
  TMP_FILES+=("$body_file")
  printf '%s\n' "$body" > "$body_file"

  local repo_slug="$repo"
  if [ -z "$repo_slug" ]; then
    repo_slug="${GITHUB_REPOSITORY:-}"
  fi
  if [ -z "$repo_slug" ]; then
    repo_slug="$(gh repo view --json nameWithOwner --jq .nameWithOwner 2>/dev/null || true)"
  fi
  local existing_comment=""
  if [ -n "$repo_slug" ]; then
    existing_comment="$(
      gh api "repos/${repo_slug}/issues/${pr}/comments" --paginate \
        --jq '.[] | select(.body | startswith("<!-- agent-release-check -->")) | .id' \
        2>/dev/null | tail -n 1 || true
    )"
  fi
  if [ -n "$existing_comment" ]; then
    gh api --method PATCH "repos/${repo_slug}/issues/comments/${existing_comment}" \
      -F "body=@${body_file}" >/dev/null
    echo "Updated release readiness comment on PR #${pr}." >&2
  else
    gh pr comment "$pr" "${gh_repo[@]}" --body-file "$body_file" >/dev/null
    echo "Posted release readiness comment on PR #${pr}." >&2
  fi

  gh label create "$LABEL_BLOCKED" --force --color 'B60205' \
    --description 'Release readiness checks failed' "${gh_repo[@]}" >/dev/null 2>&1 || true
  if [ "$CHECK_OK" -eq 1 ]; then
    gh pr edit "$pr" "${gh_repo[@]}" --remove-label "$LABEL_BLOCKED" >/dev/null 2>&1 || true
    echo "Release checks passed; ${LABEL_BLOCKED} is not applied." >&2
    return 0
  else
    gh pr edit "$pr" "${gh_repo[@]}" --add-label "$LABEL_BLOCKED" >/dev/null
    echo "Release checks failed; applied ${LABEL_BLOCKED}." >&2
    return 1
  fi
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift
case "$COMMAND" in
  check) cmd_check "$@" ;;
  notes) cmd_notes "$@" ;;
  smoke) cmd_smoke "$@" ;;
  publish) cmd_publish "$@" ;;
  -h | --help) usage ;;
  *) die "unknown command: $COMMAND" ;;
esac
