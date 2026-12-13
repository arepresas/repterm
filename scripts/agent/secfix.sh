#!/usr/bin/env bash
# Turn a RUSTSEC advisory into a tested Cargo.lock change or a human plan.
#
# Usage:
#   scripts/agent/secfix.sh prepare --issue 48 --crate zvariant \
#     --advisory RUSTSEC-2026-0370 --output /tmp/secfix-report.md \
#     --status-file /tmp/secfix-status.env
#   scripts/agent/secfix.sh publish --report /tmp/secfix-report.md --issue 48
#   scripts/agent/secfix.sh run --issue 48 --crate zvariant \
#     --advisory RUSTSEC-2026-0370 --dry-run
#   scripts/agent/secfix.sh close-fixed --issue 48 \
#     --advisory RUSTSEC-2026-0370 --audit-log audit.log --audit-rc 0
#
# Only Cargo.lock may change. Source, workflow, environment, and helper files
# fail closed, and the cargo gates run without a GitHub token in the
# environment. `publish` commits and pushes only Cargo.lock.
set -euo pipefail

REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
BASE_BRANCH="${SECFIX_BASE_BRANCH:-main}"
DRY_RUN=0
WORK_TMP="$(mktemp -d)"

cleanup() {
  rm -rf -- "$WORK_TMP"
}
trap cleanup EXIT

usage() {
  cat <<'EOF'
Usage: scripts/agent/secfix.sh prepare --issue N [--crate NAME]
                                      [--advisory RUSTSEC-YYYY-NNNN]
                                      --output PATH --status-file PATH
                                      [--repo OWNER/REPO]
       scripts/agent/secfix.sh publish --report PATH --issue N [--dry-run]
                                      [--repo OWNER/REPO]
       scripts/agent/secfix.sh run --issue N [--crate NAME]
                                  [--advisory RUSTSEC-YYYY-NNNN] [--dry-run]
                                  [--repo OWNER/REPO]
       scripts/agent/secfix.sh close-fixed --issue N --advisory RUSTSEC-YYYY-NNNN
                                          --audit-log PATH --audit-rc N [--dry-run]
                                          [--repo OWNER/REPO]

prepare   Update one crate, run the cargo gates, and write the report plus a
          KEY=VALUE status file. Exits 1 when Status is failed.
publish   Commit and push only Cargo.lock, then open or update a draft/ready
          PR. With no lock change it comments the plan on the issue instead.
run       prepare followed by publish; a failed gate still publishes first.
close-fixed
          Close the issue only when `--audit-rc` is zero, the audit log does not
          contain the advisory, and `.cargo/audit.toml` does not ignore it.

Environment:
  GITHUB_REPOSITORY   Owner/repo when --repo is not supplied.
  SECFIX_BASE_BRANCH  PR base branch (default: main).
  GH_TOKEN            Token used by `gh` in publish and close-fixed.

The only writable path is Cargo.lock. The helper never edits source files,
workflow files, .env files, or the ignore list.
EOF
}

die() {
  echo "secfix: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

require_repo() {
  [ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --repo OWNER/REPO"
}

valid_crate() {
  [[ "$1" =~ ^[A-Za-z0-9][A-Za-z0-9._-]*$ ]]
}

valid_advisory() {
  [[ "$1" =~ ^RUSTSEC-[0-9]{4}-[0-9]{4}$ ]]
}

valid_issue() {
  [[ "$1" =~ ^[0-9]+$ ]]
}

capture() {
  local outfile="$1"
  shift
  set +e
  "$@" >"$outfile" 2>&1
  local rc=$?
  set -e
  return "$rc"
}

lock_versions() {
  local lock="$1"
  local crate="$2"
  awk -v want="$crate" '
    /^\[\[package\]\]/ { name = "" }
    /^name = "/ {
      name = $0
      sub(/^name = "/, "", name)
      sub(/"$/, "", name)
    }
    /^version = "/ {
      version = $0
      sub(/^version = "/, "", version)
      sub(/"$/, "", version)
      if (name == want) {
        print version
      }
    }
  ' "$lock"
}

version_majors() {
  printf '%s\n' "$1" | sed '/^$/d' | cut -d. -f1 | sort -u
}

lock_sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- Cargo.lock | awk '{print $1}'
  else
    shasum -a 256 -- Cargo.lock | awk '{print $1}'
  fi
}

commit_title() {
  local title="fix(deps): bump ${1} past ${2}"
  if [ "${#title}" -gt 100 ]; then
    title="fix(deps): bump ${1}"
  fi
  printf '%s' "${title:0:100}"
}

unexpected_changes() {
  local line path
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    path="${line:3}"
    path="${path#\"}"
    path="${path%\"}"
    case "$path" in
      Cargo.lock) ;;
      *) printf '%s\n' "$line" ;;
    esac
  done < <(git status --porcelain --untracked-files=all)
}

credential_diff() {
  # Only added lines matter: a credential removed from the base lock cannot be
  # published by this branch. Exclude `name = ...` manifest
  # lines so package names such as `api-key` or `foo_key` in Cargo.lock are not
  # false positives; a real credential needs an assignment or token shape.
  # The token patterns match the ones used by agent-todo, and `sk-` requires a
  # long key so package names such as `task-runner` are not false positives.
  git diff -U0 --no-color HEAD -- Cargo.lock \
    | grep -E '^\+' \
    | grep -Ev '^\+.*name[[:space:]]*=' \
    | grep -Eiq '(gh[pousr]_[A-Za-z0-9]{20,}|github[_]pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{20,}|_token[[:space:]]*[:=]|token[[:space:]]*[:=]|_secret[[:space:]]*[:=]|secret[[:space:]]*[:=]|_key[[:space:]]*[:=]|api[_-]?key[[:space:]]*[:=]|access[_-]?token[[:space:]]*[:=]|auth[_-]?token[[:space:]]*[:=]|_password|password[[:space:]]*[:=]|_passwd|passwd[[:space:]]*[:=]|private[ _-]?key[[:space:]]*[:=]|bearer[[:space:]])'
}

ADVISORY_ROWS=0

resolve_issue() {
  local issue="$1"
  local json title body
  json="$(gh api -H "X-GitHub-Api-Version: ${API_VERSION}" \
    "repos/${REPO}/issues/${issue}")" || die "could not read issue #${issue}"
  title="$(printf '%s' "$json" | jq -r '.title // ""')"
  body="$(printf '%s' "$json" | jq -r '.body // ""')"

  if [ -z "$advisory" ]; then
    advisory="$(printf '%s\n%s\n' "$title" "$body" \
      | grep -oE 'RUSTSEC-[0-9]{4}-[0-9]{4}' | head -n1 || true)"
  fi

  ADVISORY_ROWS="$(printf '%s\n' "$body" | awk -F'|' '
      /^\|/ {
        n = $3; v = $4
        gsub(/`/, "", n); gsub(/`/, "", v)
        gsub(/^[ \t]+|[ \t]+$/, "", n); gsub(/^[ \t]+|[ \t]+$/, "", v)
        if (n !~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/ || v !~ /^[0-9]/) {
          n = $2; v = $3
          gsub(/`/, "", n); gsub(/`/, "", v)
          gsub(/^[ \t]+|[ \t]+$/, "", n); gsub(/^[ \t]+|[ \t]+$/, "", v)
        }
        if (n ~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/ && v ~ /^[0-9]/) rows++
      }
      END { print rows + 0 }')"
  if [ -z "$crate" ]; then
    # Prefer the row that mentions this advisory. A multi-advisory issue with
    # no matching row is ambiguous: fail instead of pairing advisory A with
    # package B.
    crate="$(printf '%s\n' "$body" | awk -F'|' -v adv="$advisory" '
      /^\|/ {
        name = $3
        version = $4
        gsub(/^[ \t`]+|[ \t`]+$/, "", name)
        gsub(/^[ \t`]+|[ \t`]+$/, "", version)
        # Legacy "| Package | Version |" rows (no advisory column) keep working.
        if (name !~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/ || version !~ /^[0-9]/) {
          name = $2
          version = $3
          gsub(/^[ \t`]+|[ \t`]+$/, "", name)
          gsub(/^[ \t`]+|[ \t`]+$/, "", version)
        }
        if (name ~ /^[A-Za-z0-9][A-Za-z0-9._-]*$/ && version ~ /^[0-9]/) {
          rows++
          if (index($0, adv) > 0) {
            matched = name
          } else if (first == "") {
            first = name
          }
        }
      }
      END {
        if (matched != "") {
          print matched
        } else if (rows == 1) {
          print first
        } else if (rows > 1) {
          print "__AMBIGUOUS__"
        }
      }
    ')"
  fi

  if [ "$crate" = "__AMBIGUOUS__" ]; then
    die "issue #${issue} has multiple advisory rows; pass --crate explicitly"
  fi

  if [ -z "$crate" ]; then
    crate="$(printf '%s\n' "$title" \
      | sed -nE 's/^RUSTSEC-[0-9]{4}-[0-9]{4}: ([A-Za-z0-9._-]+) is unmaintained.*/\1/p' \
      | head -n1)"
  fi

  [ -n "$advisory" ] || die "could not resolve an advisory for #${issue}"
  [ -n "$crate" ] || die "could not resolve a crate for #${issue}"
}

gate_result() {
  if [ "$1" -eq 0 ]; then
    printf 'pass'
  else
    printf 'fail'
  fi
}

write_status_file() {
  local path="$1"
  local status="$2"
  local crate="$3"
  local advisory="$4"
  local issue="$5"
  local pr_title="$6"
  local lock_sha="$7"
  local credential_failed="${8:-0}"
  mkdir -p -- "$(dirname -- "$path")"
  {
    printf 'STATUS=%s\n' "$status"
    printf 'CRATE=%s\n' "$crate"
    printf 'ADVISORY=%s\n' "$advisory"
    printf 'ISSUE=%s\n' "$issue"
    printf 'PR_TITLE=%q\n' "$pr_title"
    printf 'LOCK_SHA256=%s\n' "$lock_sha"
    printf 'CREDENTIAL_FAILED=%s\n' "$credential_failed"
  } >"$path"
}

prepare() {
  local issue=""
  local crate=""
  local advisory=""
  local output=""
  local status_file=""

  while (($#)); do
    case "$1" in
      --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
      --crate) need_value "$1" "${2:-}"; crate="$2"; shift 2 ;;
      --advisory) need_value "$1" "${2:-}"; advisory="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --status-file) need_value "$1" "${2:-}"; status_file="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown prepare argument: $1" ;;
    esac
  done

  [ -n "$issue" ] || die "--issue is required"
  valid_issue "$issue" || die "--issue must be numeric"
  [ -n "$output" ] || die "--output is required"
  [ -n "$status_file" ] || die "--status-file is required"
  [ -f Cargo.lock ] || die "Cargo.lock not found in $(pwd)"

  if [ -z "$crate" ] || [ -z "$advisory" ]; then
    require_repo
    resolve_issue "$issue"
  fi
  # Callers that already read the issue (the agent-secfix resolver) pass the
  # advisory row count in via SECFIX_ADVISORY_ROWS. Unknown (0) never emits
  # Fixes: explicit local runs without an issue read stay Refs.
  ADVISORY_ROWS="${SECFIX_ADVISORY_ROWS:-$ADVISORY_ROWS}"
  valid_crate "$crate" || die "--crate must be a Cargo package name"
  valid_advisory "$advisory" || die "--advisory must look like RUSTSEC-YYYY-NNNN"

  local old_lock="$WORK_TMP/Cargo.lock.before"
  local audit_before="$WORK_TMP/audit-before.log"
  local update_log="$WORK_TMP/update.log"
  local audit_after="$WORK_TMP/audit-after.log"
  local fmt_log="$WORK_TMP/fmt.log"
  local clippy_log="$WORK_TMP/clippy.log"
  local test_log="$WORK_TMP/test.log"
  local build_log="$WORK_TMP/build.log"
  local tree_log="$WORK_TMP/tree.log"

  # The lock must be prepared against the current base tip, not whatever
  # stale local HEAD happens to be checked out. A dirty lock would also fold
  # unrelated local changes into the published update.
  git diff --quiet HEAD -- Cargo.lock \
    || die "Cargo.lock is already modified; reset it before prepare"
  git fetch origin "+refs/heads/${BASE_BRANCH}:refs/remotes/origin/${BASE_BRANCH}"
  local base_sha
  base_sha="$(git rev-parse "origin/${BASE_BRANCH}")"
  [ "$(git rev-parse HEAD)" = "$base_sha" ] \
    || die "prepare must run from origin/${BASE_BRANCH}"
  cp -- Cargo.lock "$old_lock"
  local old_versions
  old_versions="$(lock_versions "$old_lock" "$crate")"

  local update_rc=0
  local audit_after_rc=0
  local fmt_rc=0
  local clippy_rc=0
  local test_rc=0
  local build_rc=0

  # Dependency build scripts and tests run here. They must never see a
  # GitHub token, or a compromised crate could exfiltrate it.
  local no_token=(env -u GH_TOKEN -u GITHUB_TOKEN -u AGENT_PAT -u OPENCODE_API_KEY \
    -u TINYFISH_API_KEY -u GITHUB_ENV -u GITHUB_OUTPUT -u GITHUB_PATH \
    -u GITHUB_STEP_SUMMARY -u ACTIONS_RUNTIME_TOKEN \
    -u ACTIONS_ID_TOKEN_REQUEST_TOKEN -u ACTIONS_ID_TOKEN_REQUEST_URL \
    -u CARGO_REGISTRY_TOKEN \
    -u CARGO_REGISTRIES_CRATES_IO_TOKEN)

  capture "$audit_before" "${no_token[@]}" cargo audit || true
  capture "$update_log" "${no_token[@]}" cargo update -p "$crate" || update_rc=$?

  local new_versions lock_sha_after_update
  new_versions="$(lock_versions Cargo.lock "$crate")"
  # `cargo update` does not run build scripts. Snapshot the lock here so a
  # dependency build script cannot rewrite it during the gates below and have
  # that rewrite published.
  lock_sha_after_update="$(lock_sha256)"

  capture "$audit_after" "${no_token[@]}" cargo audit || audit_after_rc=$?
  capture "$fmt_log" "${no_token[@]}" cargo fmt --all -- --check || fmt_rc=$?
  capture "$clippy_log" "${no_token[@]}" \
    cargo clippy --all-targets -- -D warnings || clippy_rc=$?
  capture "$test_log" "${no_token[@]}" \
    cargo test || test_rc=$?
  capture "$build_log" "${no_token[@]}" \
    cargo build || build_rc=$?
  capture "$tree_log" "${no_token[@]}" cargo tree -i "$crate" || true

  local advisory_remains=0
  if grep -Fq -- "$advisory" "$audit_after"; then
    advisory_remains=1
  fi

  # cargo audit suppresses IDs listed in .cargo/audit.toml. Never treat that
  # suppression as evidence that the advisory was fixed.
  local advisory_ignored=0
  if [ -f .cargo/audit.toml ] \
    && grep -Eq -- "[\"']${advisory}[\"']" .cargo/audit.toml; then
    advisory_ignored=1
  fi

  # `Fixes #N` is only safe when the advisory was actually reported before the
  # update. A clean after-audit on its own can mean the advisory was ignored.
  local advisory_seen_before=0
  if grep -Fq -- "$advisory" "$audit_before"; then
    advisory_seen_before=1
  fi

  # cargo audit exits non-zero whenever *any* advisory remains. Only treat this
  # target as unfixed when its own id is still reported, or when audit itself
  # failed before it could produce a report. Any nonzero after-audit with no
  # RUSTSEC id at all is an infrastructure failure (panic, network, config),
  # not evidence the target is fixed; an unrelated advisory still carries its
  # own RUSTSEC id and stays non-blocking.
  local audit_tool_error=0
  if [ "$audit_after_rc" -ne 0 ] && [ "$advisory_remains" -eq 0 ] \
    && ! grep -Eq 'RUSTSEC-[0-9]{4}-[0-9]{4}' "$audit_after"; then
    audit_tool_error=1
  fi

  local target_fixed=0
  if [ "$audit_tool_error" -eq 0 ] && [ "$advisory_remains" -eq 0 ] \
    && [ "$advisory_ignored" -eq 0 ] && [ "$advisory_seen_before" -eq 1 ] \
    && [ "$update_rc" -eq 0 ]; then
    target_fixed=1
  fi

  local gate_failed=0
  [ "$fmt_rc" -eq 0 ] || gate_failed=1
  [ "$clippy_rc" -eq 0 ] || gate_failed=1
  [ "$test_rc" -eq 0 ] || gate_failed=1
  [ "$build_rc" -eq 0 ] || gate_failed=1
  [ "$audit_tool_error" -eq 0 ] || gate_failed=1

  local guardrail_failed=0
  local credential_failed=0
  local unexpected
  unexpected="$(unexpected_changes)"
  if [ -n "$unexpected" ]; then
    guardrail_failed=1
  fi
  if credential_diff; then
    guardrail_failed=1
    credential_failed=1
    # Restore the pre-update lock so the report, the working tree, and any
    # uploaded artifact never carry the credential-like diff. `publish`
    # re-checks the diff, but the report body itself would leak it.
    cp -- "$old_lock" Cargo.lock
    git checkout HEAD -- Cargo.lock
  fi
  local lock_tampered=0
  # The credential guardrail has already restored the base lock, so its hash
  # intentionally differs; do not report that restore as a gate rewrite.
  if [ "$credential_failed" -eq 0 ] \
    && [ "$(lock_sha256)" != "$lock_sha_after_update" ]; then
    lock_tampered=1
    guardrail_failed=1
  fi

  local major_change=0
  if [ -n "$old_versions" ] && [ -n "$new_versions" ] \
    && [ "$(version_majors "$old_versions")" != "$(version_majors "$new_versions")" ]; then
    major_change=1
  fi

  local status="ok"
  if [ "$guardrail_failed" -eq 1 ] || [ "$gate_failed" -eq 1 ]; then
    status="failed"
  elif [ "$advisory_ignored" -eq 1 ] || [ "$advisory_seen_before" -eq 0 ] \
    || [ "$advisory_remains" -eq 1 ] || [ "$update_rc" -ne 0 ] \
    || [ "$major_change" -eq 1 ]; then
    status="needs-human"
  fi

  local pr_title
  pr_title="$(commit_title "$crate" "$advisory")"
  local ref="Refs #${issue}"
  # A multi-advisory tracking issue stays open until every row is fixed.
  if [ "$target_fixed" -eq 1 ] && [ "$status" = "ok" ] \
    && [ "${ADVISORY_ROWS:-0}" -ge 1 ] && [ "${ADVISORY_ROWS:-0}" -le 1 ]; then
    ref="Fixes #${issue}"
  fi

  mkdir -p -- "$(dirname -- "$output")"
  {
    echo "# Secfix report for #${issue}"
    echo
    echo "Status: ${status}"
    echo "Crate: ${crate}"
    echo "Advisory: ${advisory}"
    echo "Lock SHA256: ${lock_sha_after_update}"
    echo "Base SHA: ${base_sha}"
    echo "Credential failed: ${credential_failed}"
    echo "PR title: ${pr_title}"
    echo
    echo "${ref}"
    echo
    echo "## Gates"
    echo
    echo "| Gate | Result |"
    echo "| --- | --- |"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo update -p %s` | %s |\n' "$crate" "$(gate_result "$update_rc")"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo audit` after update | %s |\n' "$(gate_result "$audit_after_rc")"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo fmt --all -- --check` | %s |\n' "$(gate_result "$fmt_rc")"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo clippy --all-targets -- -D warnings` | %s |\n' "$(gate_result "$clippy_rc")"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo test` | %s |\n' "$(gate_result "$test_rc")"
    # shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
    printf '| `cargo build` | %s |\n' "$(gate_result "$build_rc")"
    echo
    echo "## Audit before"
    echo
    echo '```text'
    cat "$audit_before" 2>/dev/null || true
    echo '```'
    echo
    echo "## Audit after"
    echo
    echo '```text'
    cat "$audit_after" 2>/dev/null || true
    echo '```'
    echo
    if [ "$credential_failed" -eq 0 ]; then
      echo "## Cargo.lock diff"
      echo
      echo '```diff'
      git diff --no-color HEAD -- Cargo.lock
      echo '```'
      echo
    else
      echo "## Cargo.lock diff"
      echo
      echo "Omitted: the update introduced a credential-like string; the lock"
      echo "was restored to the base version and nothing is published."
      echo
    fi
    echo "## Reverse dependencies"
    echo
    echo '```text'
    cat "$tree_log" 2>/dev/null || true
    echo '```'
    if [ "$status" = "failed" ]; then
      echo
      echo "## Failed gate logs"
      for log in "$update_log" "$fmt_log" "$clippy_log" "$test_log" "$build_log"; do
        echo
        echo "### $(basename "$log")"
        echo
        echo '```text'
        tail -n 80 "$log" 2>/dev/null || true
        echo '```'
      done
      if [ -n "$unexpected" ]; then
        echo
        echo "## Unexpected paths"
        echo
        echo '```text'
        printf '%s\n' "$unexpected"
        echo '```'
      fi
      if [ "$lock_tampered" -eq 1 ]; then
        echo
        echo "## Lock integrity"
        echo
        echo "Cargo.lock changed after cargo update during the gates; refusing to publish it."
      fi
    fi
    if [ "$status" = "needs-human" ]; then
      echo
      echo "## Migration plan"
      echo
      echo "The advisory is still reported or still listed in \`.cargo/audit.toml\`,"
      echo "was not observed before the update, the update failed, or the crate needs"
      echo "a major version change. The reverse dependency path above identifies the"
      echo "parent crate to upgrade or replace. This helper does not rewrite source"
      echo "or remove the advisory from \`.cargo/audit.toml\`; a human owns the migration."
      if [ "$update_rc" -ne 0 ]; then
        echo
        echo "## Update log"
        echo
        echo '```text'
        tail -n 80 "$update_log" 2>/dev/null || true
        echo '```'
      fi
    fi
  } >"$output"

  write_status_file "$status_file" "$status" "$crate" "$advisory" "$issue" "$pr_title" \
    "$lock_sha_after_update" "$credential_failed"

  echo "secfix: ${status} (${crate} ${advisory})"
  echo "secfix: report ${output}"
  if [ "$status" = "failed" ]; then
    return 1
  fi
  return 0
}

report_field() {
  local report="$1"
  local name="$2"
  sed -n "s/^${name}: //p" "$report" | head -n1
}

clear_issue_sticky_labels() {
  local issue="$1"
  # A previous failed or needs-human run labels the issue, and the scheduled
  # resolver skips those labels. Clear them when a rerun succeeds.
  gh issue edit "$issue" --repo "$REPO" --remove-label needs-human \
    >/dev/null 2>&1 || true
  gh issue edit "$issue" --repo "$REPO" --remove-label agent:failed \
    >/dev/null 2>&1 || true
}

publish() {
  local report=""
  local issue=""

  while (($#)); do
    case "$1" in
      --report) need_value "$1" "${2:-}"; report="$2"; shift 2 ;;
      --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
      --dry-run) DRY_RUN=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown publish argument: $1" ;;
    esac
  done

  [ -n "$report" ] || die "--report is required"
  [ -f "$report" ] || die "report not found: $report"
  [ -n "$issue" ] || die "--issue is required"
  valid_issue "$issue" || die "--issue must be numeric"
  if [ "$DRY_RUN" -eq 0 ]; then
    require_repo
  fi
  [ -n "$REPO" ] || REPO="OWNER/REPO"

  local status crate advisory pr_title lock_sha branch
  status="$(report_field "$report" Status)"
  crate="$(report_field "$report" Crate)"
  advisory="$(report_field "$report" Advisory)"
  lock_sha="$(report_field "$report" 'Lock SHA256')"
  pr_title="$(report_field "$report" 'PR title')"
  [ -n "$status" ] && [ -n "$crate" ] && [ -n "$advisory" ] && [ -n "$pr_title" ] \
    || die "report is missing secfix metadata"
  valid_crate "$crate" || die "report has an invalid crate: $crate"
  valid_advisory "$advisory" || die "report has an invalid advisory: $advisory"
  branch="agent/secfix-${crate}"

  if [ "$(report_field "$report" 'Credential failed')" = "1" ]; then
    die "refusing to publish a credential-like Cargo.lock diff (credential guardrail failed in prepare)"
  fi

  local unexpected
  unexpected="$(unexpected_changes)"
  # A failed run keeps its non-lock evidence in the report and working tree;
  # only Cargo.lock is committed below. A ready/needs-human run must be clean.
  if [ -n "$unexpected" ] && [ "$status" != "failed" ]; then
    die "refusing to publish with unexpected paths: ${unexpected}"
  fi
  if credential_diff; then
    die "refusing to publish a credential-like Cargo.lock diff"
  fi

  local lock_changed=0
  if ! git diff --quiet HEAD -- Cargo.lock; then
    lock_changed=1
  fi
  if [ "$lock_changed" -eq 1 ]; then
    [ -n "$lock_sha" ] || die "report is missing the Cargo.lock integrity hash"
    if [ "$(lock_sha256)" != "$lock_sha" ]; then
      die "Cargo.lock changed after prepare; refusing to publish"
    fi
    # The lock was prepared against a specific base. Publishing it on top of
    # a newer base would silently revert other updates, including security
    # fixes. HEAD here is the fresh checkout the docs workflow prepares.
    local base
    base="$(report_field "$report" 'Base SHA')"
    [ -n "$base" ] || die "report is missing the prepare base SHA"
    # Re-fetch the base tip: a local HEAD that merely matches the report can
    # still be stale if `origin/$BASE_BRANCH` moved after prepare. Check the
    # remote tip first, then the checked-out HEAD.
    if [ "$DRY_RUN" -eq 0 ]; then
      git fetch origin "+refs/heads/${BASE_BRANCH}:refs/remotes/origin/${BASE_BRANCH}"
      [ "$(git rev-parse "origin/${BASE_BRANCH}")" = "$base" ] \
        || die "base moved after prepare; re-run prepare"
    fi
    [ "$(git rev-parse HEAD)" = "$base" ] \
      || die "base moved after prepare; re-run prepare"
  fi

  local label=""
  case "$status" in
    needs-human) label="needs-human" ;;
    failed) label="agent:failed" ;;
  esac

  if [ "$lock_changed" -eq 0 ]; then
    local comment_args=(issue comment "$issue" --body-file "$report" --repo "$REPO")
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '+ gh %s\n' "${comment_args[*]}"
      if [ -n "$label" ]; then
        printf '+ gh issue edit %s --repo %s --add-label %s\n' "$issue" "$REPO" "$label"
      fi
      return 0
    fi
    gh "${comment_args[@]}"
    if [ -n "$label" ]; then
      gh label create "$label" --repo "$REPO" --force >/dev/null 2>&1 || true
      gh issue edit "$issue" --repo "$REPO" --add-label "$label"
    fi
    if [ "$status" = "ok" ]; then
      clear_issue_sticky_labels "$issue"
    fi
    echo "secfix: no Cargo.lock change; commented the plan on #${issue}"
    return 0
  fi

  local current
  current="$(git rev-parse --abbrev-ref HEAD)"
  if [ "$current" != "$branch" ]; then
    if [ "$DRY_RUN" -eq 1 ]; then
      printf '+ git fetch origin +refs/heads/%s:refs/remotes/origin/%s\n' \
        "$BASE_BRANCH" "$BASE_BRANCH"
      printf '+ git checkout -B %s origin/%s\n' "$branch" "$BASE_BRANCH"
    else
      git fetch origin "+refs/heads/${BASE_BRANCH}:refs/remotes/origin/${BASE_BRANCH}"
      git checkout -B "$branch" "origin/${BASE_BRANCH}"
    fi
  fi

  if [ "$DRY_RUN" -eq 1 ]; then
    printf '+ git add -- Cargo.lock\n'
    printf '+ git commit --no-verify --only -m %q -- Cargo.lock\n' "$pr_title"
    printf '+ git fetch origin +refs/heads/%s:refs/remotes/origin/%s || true\n' \
      "$branch" "$branch"
    printf '+ git push --no-verify --force-with-lease origin %s\n' "$branch"
    if [ "$status" = "ok" ]; then
      printf '+ gh pr create --repo %s --base %s --head %s --title %q --body-file %s\n' \
        "$REPO" "$BASE_BRANCH" "$branch" "$pr_title" "$report"
    else
      printf '+ gh pr create --repo %s --base %s --head %s --title %q --body-file %s --draft\n' \
        "$REPO" "$BASE_BRANCH" "$branch" "$pr_title" "$report"
    fi
    if [ -n "$label" ]; then
      printf '+ gh issue edit %s --repo %s --add-label %s\n' "$issue" "$REPO" "$label"
      printf '+ gh pr edit <number> --repo %s --add-label %s\n' "$REPO" "$label"
    fi
    return 0
  fi

  local outside
  outside="$(git diff --name-only "origin/${BASE_BRANCH}...HEAD" -- . ':(exclude)Cargo.lock')"
  [ -z "$outside" ] || die "refusing to publish commits outside Cargo.lock: ${outside}"

  git add -- Cargo.lock
  git commit --no-verify --only -m "$pr_title" -- Cargo.lock
  # Refresh the lease target: on a re-run the remote branch already exists
  # and pushing without fetching it is rejected as stale.
  git fetch origin "+refs/heads/${branch}:refs/remotes/origin/${branch}" || true
  git push --no-verify --force-with-lease origin "$branch"

  local existing
  existing="$(gh pr list --repo "$REPO" --head "$branch" --json number --jq '.[0].number // empty')"
  local create_args=(pr create --repo "$REPO" --base "$BASE_BRANCH" --head "$branch"
    --title "$pr_title" --body-file "$report")
  if [ "$status" != "ok" ]; then
    create_args+=(--draft)
  fi

  if [ -n "$existing" ]; then
    gh pr edit "$existing" --repo "$REPO" --title "$pr_title" --body-file "$report"
    local draft
    draft="$(gh pr view "$existing" --repo "$REPO" --json isDraft --jq '.isDraft')"
    if [ "$status" = "ok" ] && [ "$draft" = "true" ]; then
      gh pr ready "$existing" --repo "$REPO"
    elif [ "$status" != "ok" ] && [ "$draft" = "false" ]; then
      gh pr ready "$existing" --repo "$REPO" --undo
    fi
    gh pr edit "$existing" --repo "$REPO" \
      --remove-label needs-human >/dev/null 2>&1 || true
    gh pr edit "$existing" --repo "$REPO" \
      --remove-label agent:failed >/dev/null 2>&1 || true
  else
    gh "${create_args[@]}"
    existing="$(gh pr view "$branch" --repo "$REPO" --json number --jq '.number')"
  fi

  if [ -n "$label" ]; then
    gh label create "$label" --repo "$REPO" --force >/dev/null 2>&1 || true
    gh issue edit "$issue" --repo "$REPO" --add-label "$label"
    gh pr edit "$existing" --repo "$REPO" --add-label "$label"
  fi
  if [ "$status" = "ok" ]; then
    clear_issue_sticky_labels "$issue"
  fi

  echo "secfix: published ${branch} with status ${status}"
  return 0
}

close_fixed() {
  local issue=""
  local advisory=""
  local audit_log=""
  local audit_rc=""

  while (($#)); do
    case "$1" in
      --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
      --advisory) need_value "$1" "${2:-}"; advisory="$2"; shift 2 ;;
      --audit-log) need_value "$1" "${2:-}"; audit_log="$2"; shift 2 ;;
      --audit-rc) need_value "$1" "${2:-}"; audit_rc="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
      --dry-run) DRY_RUN=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown close-fixed argument: $1" ;;
    esac
  done

  [ -n "$issue" ] || die "--issue is required"
  valid_issue "$issue" || die "--issue must be numeric"
  [ -n "$advisory" ] || die "--advisory is required"
  valid_advisory "$advisory" || die "--advisory must look like RUSTSEC-YYYY-NNNN"
  [ -n "$audit_log" ] || die "--audit-log is required"
  [ -f "$audit_log" ] || die "audit log not found: $audit_log"
  [ -n "$audit_rc" ] || die "--audit-rc is required"
  [[ "$audit_rc" =~ ^[0-9]+$ ]] || die "--audit-rc must be numeric"
  # A clean cargo audit may print its summary to stderr; an empty captured
  # stdout is fine when the exit status is zero.
  if [ ! -s "$audit_log" ] && [ "$audit_rc" -ne 0 ]; then
    die "audit log is empty: $audit_log"
  fi
  require_repo

  if [ "$audit_rc" -ne 0 ]; then
    echo "secfix: cargo audit exited ${audit_rc}; leaving #${issue} open"
    return 0
  fi

  if grep -Fq -- "$advisory" "$audit_log"; then
    echo "secfix: ${advisory} is still reported; leaving #${issue} open"
    return 0
  fi

  if [ -f .cargo/audit.toml ] \
    && grep -Eq -- "[\"']${advisory}[\"']" .cargo/audit.toml; then
    echo "secfix: ${advisory} is still ignored in .cargo/audit.toml; leaving #${issue} open"
    return 0
  fi

  local comment="cargo audit is clean for ${advisory}; closing as fixed."
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '+ gh issue close %s --repo %s --reason completed --comment %q\n' \
      "$issue" "$REPO" "$comment"
    return 0
  fi
  gh issue close "$issue" --repo "$REPO" --reason completed --comment "$comment"
  echo "secfix: closed #${issue} for ${advisory}"
  return 0
}

run_all() {
  local issue=""
  local crate=""
  local advisory=""

  while (($#)); do
    case "$1" in
      --issue) need_value "$1" "${2:-}"; issue="$2"; shift 2 ;;
      --crate) need_value "$1" "${2:-}"; crate="$2"; shift 2 ;;
      --advisory) need_value "$1" "${2:-}"; advisory="$2"; shift 2 ;;
      --repo) need_value "$1" "${2:-}"; REPO="$2"; shift 2 ;;
      --dry-run) DRY_RUN=1; shift ;;
      -h|--help) usage; exit 0 ;;
      *) die "unknown run argument: $1" ;;
    esac
  done

  [ -n "$issue" ] || die "--issue is required"
  valid_issue "$issue" || die "--issue must be numeric"

  local output="$WORK_TMP/secfix-report.md"
  local status_file="$WORK_TMP/secfix-status.env"
  local args=(--issue "$issue" --output "$output" --status-file "$status_file")
  [ -n "$crate" ] && args+=(--crate "$crate")
  [ -n "$advisory" ] && args+=(--advisory "$advisory")
  [ -n "$REPO" ] && args+=(--repo "$REPO")

  local prepare_rc=0
  prepare "${args[@]}" || prepare_rc=$?

  local publish_rc=0
  if [ -f "$output" ]; then
    local pub_args=(--report "$output" --issue "$issue")
    [ -n "$REPO" ] && pub_args+=(--repo "$REPO")
    [ "$DRY_RUN" -eq 1 ] && pub_args+=(--dry-run)
    publish "${pub_args[@]}" || publish_rc=$?
  else
    echo "secfix: no report was produced; skipping publish" >&2
    publish_rc=1
  fi

  if [ "$prepare_rc" -ne 0 ]; then
    return "$prepare_rc"
  fi
  return "$publish_rc"
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift

case "$COMMAND" in
  prepare) prepare "$@" ;;
  publish) publish "$@" ;;
  run) run_all "$@" ;;
  close-fixed) close_fixed "$@" ;;
  -h|--help) usage ;;
  *) die "unknown command: $COMMAND" ;;
esac
