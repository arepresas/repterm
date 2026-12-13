#!/usr/bin/env bash
# Exercise scripts/agent/secfix.sh with stub cargo and gh binaries.
#
# Each case uses a throwaway git repository so the guardrail, dry-run publish,
# and close-fixed paths stay deterministic and never touch the real checkout.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping secfix tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
HELPER="$ROOT/scripts/agent/secfix.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

BIN="$TMP/bin"
mkdir -p "$BIN"
PROJ=""
CASE=""
OUTPUT=""
RC=0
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

cat > "$BIN/cargo" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${CARGO_LOG:?CARGO_LOG must be set}"
check_no_tokens() {
  local var
  for var in GH_TOKEN GITHUB_TOKEN AGENT_PAT OPENCODE_API_KEY TINYFISH_API_KEY ACTIONS_RUNTIME_TOKEN ACTIONS_ID_TOKEN_REQUEST_TOKEN; do
    [ -z "${!var:-}" ] || { echo "token $var leaked to cargo $1" >&2; exit 98; }
  done
}
case "$1" in
  update)
    check_no_tokens update
    sed -i "s/version = \"1.0.0\"/version = \"${CARGO_UPDATE_VERSION:-1.0.1}\"/" Cargo.lock
    if [ "${CARGO_CREDENTIAL_LEAK:-0}" = "1" ]; then
      printf 'token = "test-leak-value"\n' >> Cargo.lock
    fi
    if [ "${CARGO_CREDENTIAL_LEAK_STAGED:-0}" = "1" ]; then
      git add -- Cargo.lock
    fi
    if [ -n "${CARGO_CREDENTIAL_PREFIX:-}" ]; then
      printf 'source = "https://%s@example.invalid/x"\n' "$CARGO_CREDENTIAL_PREFIX" >> Cargo.lock
    fi
    if [ "${CARGO_SAFE_NAME:-0}" = "1" ]; then
      printf '\n[[package]]\nname = "task-runner"\nversion = "0.1.0"\n' >> Cargo.lock
      printf '\n[[package]]\nname = "api-key"\nversion = "0.2.0"\n' >> Cargo.lock
      printf '\n[[package]]\nname = "foo_key"\nversion = "0.3.0"\n' >> Cargo.lock
    fi
    if [ "${CARGO_UPDATE_FAIL:-0}" = "1" ]; then
      echo "error: failed to update registry demo" >&2
      exit 3
    fi
    if [ "${CARGO_TOUCH_SOURCE:-0}" = "1" ]; then
      mkdir -p src
      echo 'pub fn changed() {}' > src/lib.rs
    fi
    ;;
  audit)
    check_no_tokens audit
    count=0
    [ -f "${CARGO_STATE:?CARGO_STATE must be set}" ] && count="$(cat "$CARGO_STATE")"
    count=$((count + 1))
    printf '%s\n' "$count" > "$CARGO_STATE"
    if [ "${CARGO_AUDIT_IGNORED:-0}" = "1" ]; then
      echo "No vulnerabilities found"
      exit 0
    fi
    if [ "${CARGO_ADVISORY_REMAINS:-0}" = "1" ] || [ "$count" -le 1 ]; then
      echo "error: RUSTSEC-2026-0370: demo is unmaintained"
      exit 1
    fi
    if [ "${CARGO_OTHER_ADVISORY:-0}" = "1" ] && [ "$count" -gt 1 ]; then
      echo "error: RUSTSEC-2026-9999: other is unmaintained"
      exit 1
    fi
    if [ "${CARGO_AUDIT_CRASH:-0}" = "1" ] && [ "$count" -gt 1 ]; then
      echo "thread panicked: audit database unavailable" >&2
      exit 101
    fi
    echo "No vulnerabilities found"
    ;;
  fmt)
    check_no_tokens fmt
    [ "${CARGO_FMT_RC:-0}" = "0" ] || exit "${CARGO_FMT_RC}"
    ;;
  clippy)
    check_no_tokens clippy
    [ "${CARGO_CLIPPY_RC:-0}" = "0" ] || exit "${CARGO_CLIPPY_RC}"
    ;;
  test)
    check_no_tokens test
    if [ "${CARGO_REWRITE_LOCK_ON_TEST:-0}" = "1" ]; then
      printf '\n[[package]]\nname = "tampered"\nversion = "0.0.1"\n' >> Cargo.lock
    fi
    if [ "${CARGO_TEST_RC:-0}" != "0" ]; then
      echo "test failure output"
      exit "${CARGO_TEST_RC}"
    fi
    ;;
  build)
    check_no_tokens build
    [ "${CARGO_BUILD_RC:-0}" = "0" ] || exit "${CARGO_BUILD_RC}"
    ;;
  tree)
    check_no_tokens tree
    echo "demo v1.0.1"
    echo "demo"
    ;;
  *)
    echo "unexpected cargo call: $*" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$BIN/cargo"

cat > "$BIN/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${GH_LOG:?GH_LOG must be set}"
case "$*" in
  api*"issues/48"*)
    printf '%s\n' "${GH_ISSUE_JSON:?GH_ISSUE_JSON must be set}"
    ;;
  "label create "*|"issue close "*|"issue comment "*|"issue edit "*|"pr create "*|"pr edit "*|"pr ready "*)
    ;;
  "pr list "*)
    if [ "${GH_PR_EXISTS:-0}" = "1" ]; then
      printf '99\n'
    fi
    ;;
  "pr view "*"--json number"*)
    printf '99\n'
    ;;
  "pr view "*"--json isDraft"*)
    printf '%s\n' "${GH_PR_IS_DRAFT:-false}"
    ;;
  *)
    echo "unexpected gh call: $*" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$BIN/gh"

new_case() {
  CASE="$TMP/$1"
  PROJ="$CASE/repo"
  mkdir -p "$PROJ"
  git -C "$PROJ" init -q
  git -C "$PROJ" config user.email test@example.com
  git -C "$PROJ" config user.name test
  cat > "$PROJ/Cargo.lock" <<'LOCK'
version = 3

[[package]]
name = "demo"
version = "1.0.0"
LOCK
  git -C "$PROJ" add Cargo.lock
  git -C "$PROJ" commit -q -m init
  git -C "$PROJ" branch -M main
  git init -q --bare "$CASE/origin.git"
  git -C "$PROJ" remote add origin "$CASE/origin.git"
  git -C "$PROJ" push -q origin main
  git -C "$PROJ" fetch -q origin
  export CARGO_LOG="$CASE/cargo.log"
  export CARGO_STATE="$CASE/audit-count"
  export GH_LOG="$CASE/gh.log"
  : > "$CARGO_LOG"
  : > "$GH_LOG"
  : > "$CARGO_STATE"
}

run_secfix() {
  set +e
  OUTPUT="$(cd "$PROJ" && PATH="$BIN:$PATH" bash "$HELPER" "$@" 2>&1)"
  RC=$?
  set -e
}

status_of() {
  sed -n 's/^STATUS=//p' "$1"
}

new_case help
run_secfix --help
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "Usage: scripts/agent/secfix.sh prepare"; then
  pass "secfix help"
else
  fail "secfix help (rc=$RC): $OUTPUT"
fi

new_case safe
SECFIX_ADVISORY_ROWS=1 run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" "Status: ok" \
  && contains "$(cat "$CASE/report.md")" "Fixes #48" \
  && contains "$(cat "$CASE/report.md")" 'version = "1.0.1"' \
  && contains "$(cat "$CASE/report.md")" "No vulnerabilities found"; then
  pass "safe update is tested and marked ok"
else
  fail "safe update is tested and marked ok (rc=$RC): $OUTPUT"
fi

new_case multi-advisory
export CARGO_OTHER_ADVISORY=1 SECFIX_ADVISORY_ROWS=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_OTHER_ADVISORY SECFIX_ADVISORY_ROWS
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" "Fixes #48"; then
  pass "clearing the target leaves an unrelated advisory non-blocking"
else
  fail "clearing the target leaves an unrelated advisory non-blocking (rc=$RC): $OUTPUT"
fi

new_case safe-name
export CARGO_SAFE_NAME=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_SAFE_NAME
if [ "$RC" -eq 0 ] && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" 'name = "api-key"' \
  && contains "$(cat "$CASE/report.md")" 'name = "foo_key"'; then
  pass "package names containing sk-, api-key, or foo_key are not treated as secrets"
else
  fail "package names containing sk-, api-key, or foo_key are not treated as secrets (rc=$RC): $OUTPUT"
fi

new_case audit-crash
export CARGO_AUDIT_CRASH=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_AUDIT_CRASH
if [ "$RC" -eq 1 ] \
  && [ "$(status_of "$CASE/status.env")" = "failed" ] \
  && contains "$(cat "$CASE/report.md")" "Status: failed" \
  && ! contains "$(cat "$CASE/report.md")" "Fixes #48"; then
  pass "a crashed after-audit with no advisory fails closed instead of reporting ok"
else
  fail "a crashed after-audit with no advisory fails closed instead of reporting ok (rc=$RC): $OUTPUT"
fi

new_case update-fail
export CARGO_UPDATE_FAIL=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_UPDATE_FAIL
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "needs-human" ] \
  && contains "$(cat "$CASE/report.md")" "## Update log" \
  && contains "$(cat "$CASE/report.md")" "failed to update registry demo"; then
  pass "a failed cargo update lands in the needs-human report with its log"
else
  fail "a failed cargo update lands in the needs-human report with its log (rc=$RC): $OUTPUT"
fi

new_case needs-human
export CARGO_ADVISORY_REMAINS=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_ADVISORY_REMAINS
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "needs-human" ] \
  && contains "$(cat "$CASE/report.md")" "Migration plan" \
  && contains "$(cat "$CASE/report.md")" "Refs #48"; then
  pass "remaining advisory becomes a needs-human plan"
else
  fail "remaining advisory becomes a needs-human plan (rc=$RC): $OUTPUT"
fi

new_case ignored
mkdir -p "$PROJ/.cargo"
cat > "$PROJ/.cargo/audit.toml" <<'TOML'
[advisories]
ignore = ["RUSTSEC-2026-0370"]
TOML
git -C "$PROJ" add .cargo/audit.toml
git -C "$PROJ" commit -q -m "ignore advisory"
git -C "$PROJ" push -q origin main
export CARGO_AUDIT_IGNORED=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_AUDIT_IGNORED
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "needs-human" ] \
  && contains "$(cat "$CASE/report.md")" "Refs #48" \
  && ! contains "$(cat "$CASE/report.md")" "Fixes #48" \
  && contains "$(cat "$CASE/report.md")" "Migration plan"; then
  pass "an ignored advisory is never reported as fixed"
else
  fail "an ignored advisory is never reported as fixed (rc=$RC): $OUTPUT"
fi

new_case ignored-single-quoted
mkdir -p "$PROJ/.cargo"
cat > "$PROJ/.cargo/audit.toml" <<'TOML'
[advisories]
ignore = ['RUSTSEC-2026-0370']
TOML
git -C "$PROJ" add .cargo/audit.toml
git -C "$PROJ" commit -q -m "ignore advisory with single quotes"
git -C "$PROJ" push -q origin main
export CARGO_AUDIT_IGNORED=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_AUDIT_IGNORED
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "needs-human" ] \
  && contains "$(cat "$CASE/report.md")" "Refs #48" \
  && ! contains "$(cat "$CASE/report.md")" "Fixes #48"; then
  pass "a single-quoted TOML ignore is never reported as fixed"
else
  fail "a single-quoted TOML ignore is never reported as fixed (rc=$RC): $OUTPUT"
fi

new_case gate-fail
export CARGO_TEST_RC=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_TEST_RC
if [ "$RC" -eq 1 ] \
  && [ "$(status_of "$CASE/status.env")" = "failed" ] \
  && contains "$(cat "$CASE/report.md")" "Failed gate logs" \
  && contains "$(cat "$CASE/report.md")" "test failure output"; then
  pass "failed cargo gate exits nonzero with its log in the report"
else
  fail "failed cargo gate exits nonzero with its log in the report (rc=$RC): $OUTPUT"
fi

new_case lock-rewrite
export CARGO_REWRITE_LOCK_ON_TEST=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_REWRITE_LOCK_ON_TEST
if [ "$RC" -eq 1 ] \
  && [ "$(status_of "$CASE/status.env")" = "failed" ] \
  && contains "$(cat "$CASE/report.md")" "Lock integrity"; then
  pass "a lock rewritten during the gates fails closed"
else
  fail "a lock rewritten during the gates fails closed (rc=$RC): $OUTPUT"
fi

new_case token-isolation
export GH_TOKEN=ghs_test GITHUB_TOKEN=ghs_test AGENT_PAT=ghs_test OPENCODE_API_KEY=test TINYFISH_API_KEY=test ACTIONS_RUNTIME_TOKEN=test ACTIONS_ID_TOKEN_REQUEST_TOKEN=test
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset GH_TOKEN GITHUB_TOKEN AGENT_PAT OPENCODE_API_KEY TINYFISH_API_KEY ACTIONS_RUNTIME_TOKEN ACTIONS_ID_TOKEN_REQUEST_TOKEN
if [ "$RC" -eq 0 ] && [ "$(status_of "$CASE/status.env")" = "ok" ]; then
  pass "cargo gates run without GitHub tokens"
else
  fail "cargo gates run without GitHub tokens (rc=$RC): $OUTPUT"
fi

new_case guardrail
export CARGO_TOUCH_SOURCE=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_TOUCH_SOURCE
if [ "$RC" -eq 1 ] && [ "$(status_of "$CASE/status.env")" = "failed" ]; then
  pass "a non-lock path fails closed"
else
  fail "a non-lock path fails closed (rc=$RC): $OUTPUT"
fi

new_case publish-failed
export CARGO_TOUCH_SOURCE=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_TOUCH_SOURCE
prepare_rc=$RC
git -C "$PROJ" checkout -q -B agent/secfix-demo main
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo
if [ "$prepare_rc" -eq 1 ] && [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "with status failed" \
  && contains "$(cat "$GH_LOG")" "--draft" \
  && contains "$(cat "$GH_LOG")" "issue edit 48 --repo owner/repo --add-label agent:failed" \
  && contains "$(cat "$GH_LOG")" "pr edit 99 --repo owner/repo --add-label agent:failed" \
  && ! git -C "$PROJ" show --stat --oneline HEAD | grep -q 'src/lib.rs' \
  && [ -n "$(git -C "$PROJ" status --porcelain -- src/lib.rs)" ]; then
  pass "a failed guardrail publishes draft evidence without the source path"
else
  fail "a failed guardrail publishes draft evidence without the source path (rc=$RC): $OUTPUT"
fi

new_case publish
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
before="$(git -C "$PROJ" rev-list --count HEAD)"
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo --dry-run
after="$(git -C "$PROJ" rev-list --count HEAD)"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "git push --no-verify --force-with-lease origin agent/secfix-demo" \
  && contains "$OUTPUT" "gh pr create" \
  && [ "$before" = "$after" ] \
  && [ -n "$(git -C "$PROJ" status --porcelain -- Cargo.lock)" ]; then
  pass "publish dry-run plans a PR without committing"
else
  fail "publish dry-run plans a PR without committing (rc=$RC): $OUTPUT"
fi

new_case publish-real
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
git -C "$PROJ" checkout -q -B agent/secfix-demo main
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "secfix: published agent/secfix-demo with status ok" \
  && [ "$(git -C "$PROJ" log -1 --format=%s)" = "fix(deps): bump demo past RUSTSEC-2026-0370" ] \
  && git -C "$CASE/origin.git" rev-parse --verify -q refs/heads/agent/secfix-demo >/dev/null \
  && contains "$(cat "$GH_LOG")" "pr create --repo owner/repo" \
  && contains "$(cat "$GH_LOG")" "issue edit 48 --repo owner/repo --remove-label needs-human" \
  && contains "$(cat "$GH_LOG")" "issue edit 48 --repo owner/repo --remove-label agent:failed"; then
  pass "publish commits, pushes, opens a PR, and clears sticky issue labels"
else
  fail "publish commits, pushes, and opens a PR (rc=$RC): $OUTPUT"
fi

new_case publish-update
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
git -C "$PROJ" checkout -q -B agent/secfix-demo main
export GH_PR_EXISTS=1 GH_PR_IS_DRAFT=true
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo
unset GH_PR_EXISTS GH_PR_IS_DRAFT
if [ "$RC" -eq 0 ] \
  && contains "$(cat "$GH_LOG")" "pr edit 99 --repo owner/repo" \
  && contains "$(cat "$GH_LOG")" "pr ready 99 --repo owner/repo"; then
  pass "publish updates an existing draft PR and marks it ready"
else
  fail "publish updates an existing draft PR and marks it ready (rc=$RC): $OUTPUT"
fi

new_case publish-needs-human
export CARGO_ADVISORY_REMAINS=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_ADVISORY_REMAINS
git -C "$PROJ" checkout -q -B agent/secfix-demo main
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "with status needs-human" \
  && contains "$(cat "$GH_LOG")" "pr create --repo owner/repo" \
  && contains "$(cat "$GH_LOG")" "--draft" \
  && contains "$(cat "$GH_LOG")" "label create needs-human --repo owner/repo" \
  && contains "$(cat "$GH_LOG")" "issue edit 48 --repo owner/repo --add-label needs-human" \
  && contains "$(cat "$GH_LOG")" "pr edit 99 --repo owner/repo --add-label needs-human"; then
  pass "publish creates a draft PR and labels the issue and PR needs-human"
else
  fail "publish creates a draft PR and applies needs-human (rc=$RC): $OUTPUT"
fi

new_case no-change
cat > "$CASE/report.md" <<'REPORT'
# Secfix report for #48

Status: ok
Crate: demo
Advisory: RUSTSEC-2026-0370
PR title: fix(deps): bump demo past RUSTSEC-2026-0370
REPORT
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo --dry-run
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "gh issue comment 48"; then
  pass "publish comments a plan when the lock is unchanged"
else
  fail "publish comments a plan when the lock is unchanged (rc=$RC): $OUTPUT"
fi

new_case major
export CARGO_UPDATE_VERSION=2.0.0
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_UPDATE_VERSION
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "needs-human" ] \
  && contains "$(cat "$CASE/report.md")" "Migration plan"; then
  pass "a major bump becomes a needs-human plan"
else
  fail "a major bump becomes a needs-human plan (rc=$RC): $OUTPUT"
fi

new_case credential
export CARGO_CREDENTIAL_LEAK=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
prepare_rc=$RC
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo --dry-run
unset CARGO_CREDENTIAL_LEAK
if [ "$prepare_rc" -ne 0 ] && [ "$RC" -ne 0 ] \
  && ! contains "$OUTPUT" "gh pr create" \
  && ! contains "$(cat "$CASE/report.md")" "test-leak-value" \
  && contains "$(cat "$CASE/report.md")" "Omitted: the update introduced a credential-like string" \
  && contains "$(cat "$CASE/status.env")" "CREDENTIAL_FAILED=1" \
  && git -C "$PROJ" diff --quiet HEAD -- Cargo.lock; then
  pass "a credential-like lock diff is restored, redacted from the report, and never reaches publish"
else
  fail "a credential-like lock diff is restored, redacted from the report, and never reaches publish (rc=$RC): $OUTPUT"
fi

new_case credential-staged
export CARGO_CREDENTIAL_LEAK=1 CARGO_CREDENTIAL_LEAK_STAGED=1
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
prepare_rc=$RC
run_secfix publish --report "$CASE/report.md" --issue 48 --repo owner/repo --dry-run
unset CARGO_CREDENTIAL_LEAK CARGO_CREDENTIAL_LEAK_STAGED
if [ "$prepare_rc" -ne 0 ] && [ "$RC" -ne 0 ] \
  && ! contains "$OUTPUT" "gh pr create" \
  && contains "$OUTPUT" "credential-like"; then
  pass "a staged credential-like lock diff never reaches publish"
else
  fail "a staged credential-like lock diff never reaches publish (rc=$RC): $OUTPUT"
fi

new_case credential-prefix
GH_PREFIX="gh"; GH_PREFIX+="o_"
export CARGO_CREDENTIAL_PREFIX="${GH_PREFIX}abcdefghijklmnopqrstuvwxyz012345"
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
unset CARGO_CREDENTIAL_PREFIX
if [ "$RC" -ne 0 ] && [ "$(status_of "$CASE/status.env")" = "failed" ]; then
  pass "an OAuth-style GitHub token prefix in the lock fails closed"
else
  fail "an OAuth-style GitHub token prefix in the lock fails closed (rc=$RC): $OUTPUT"
fi

new_case dirty-lock
printf '\n# local edit\n' >> "$PROJ/Cargo.lock"
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
if [ "$RC" -eq 2 ] && contains "$OUTPUT" "Cargo.lock is already modified"; then
  pass "prepare refuses a dirty Cargo.lock"
else
  fail "prepare refuses a dirty Cargo.lock (rc=$RC): $OUTPUT"
fi

new_case stale-base
git -C "$PROJ" checkout -q -b stale-topic
git -C "$PROJ" checkout -q main
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
# Advance origin/main past the checked-out HEAD, then re-run from the stale tip.
printf '\n[[package]]\nname = "upstream"\nversion = "0.1.0"\n' >> "$PROJ/Cargo.lock"
git -C "$PROJ" add Cargo.lock
git -C "$PROJ" commit -q -m "advance base"
git -C "$PROJ" push -q origin main
git -C "$PROJ" checkout -q stale-topic
run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env"
if [ "$RC" -eq 2 ] && contains "$OUTPUT" "prepare must run from origin/main"; then
  pass "prepare refuses a checkout behind origin/main"
else
  fail "prepare refuses a checkout behind origin/main (rc=$RC): $OUTPUT"
fi

new_case close-clean
echo "No vulnerabilities found" > "$CASE/audit.log"
run_secfix close-fixed --issue 48 --advisory RUSTSEC-2026-0370 \
  --audit-log "$CASE/audit.log" --audit-rc 0 --repo owner/repo
if [ "$RC" -eq 0 ] && contains "$(cat "$GH_LOG")" "issue close 48"; then
  pass "close-fixed closes after a clean audit"
else
  fail "close-fixed closes after a clean audit (rc=$RC): $OUTPUT"
fi

new_case close-open
echo "error: RUSTSEC-2026-0370: demo is unmaintained" > "$CASE/audit.log"
run_secfix close-fixed --issue 48 --advisory RUSTSEC-2026-0370 \
  --audit-log "$CASE/audit.log" --audit-rc 1 --repo owner/repo
if [ "$RC" -eq 0 ] && ! contains "$(cat "$GH_LOG")" "issue close"; then
  pass "close-fixed keeps an open advisory issue open"
else
  fail "close-fixed keeps an open advisory issue open (rc=$RC): $OUTPUT"
fi

new_case close-ignored
mkdir -p "$PROJ/.cargo"
cat > "$PROJ/.cargo/audit.toml" <<'TOML'
[advisories]
ignore = ["RUSTSEC-2026-0370"]
TOML
echo "No vulnerabilities found" > "$CASE/audit.log"
run_secfix close-fixed --issue 48 --advisory RUSTSEC-2026-0370 \
  --audit-log "$CASE/audit.log" --audit-rc 0 --repo owner/repo
if [ "$RC" -eq 0 ] \
  && ! contains "$(cat "$GH_LOG")" "issue close" \
  && contains "$OUTPUT" "still ignored"; then
  pass "close-fixed keeps an ignored advisory open"
else
  fail "close-fixed keeps an ignored advisory open (rc=$RC): $OUTPUT"
fi

new_case close-ignored-single
mkdir -p "$PROJ/.cargo"
cat > "$PROJ/.cargo/audit.toml" <<'TOML'
[advisories]
ignore = ['RUSTSEC-2026-0370']
TOML
echo "No vulnerabilities found" > "$CASE/audit.log"
run_secfix close-fixed --issue 48 --advisory RUSTSEC-2026-0370 \
  --audit-log "$CASE/audit.log" --audit-rc 0 --repo owner/repo
if [ "$RC" -eq 0 ] \
  && ! contains "$(cat "$GH_LOG")" "issue close" \
  && contains "$OUTPUT" "still ignored"; then
  pass "close-fixed keeps a single-quoted ignored advisory open"
else
  fail "close-fixed keeps a single-quoted ignored advisory open (rc=$RC): $OUTPUT"
fi

new_case close-audit-fail
echo "error: failed to fetch advisory database" > "$CASE/audit.log"
run_secfix close-fixed --issue 48 --advisory RUSTSEC-2026-0370 \
  --audit-log "$CASE/audit.log" --audit-rc 2 --repo owner/repo
if [ "$RC" -eq 0 ] \
  && ! contains "$(cat "$GH_LOG")" "issue close" \
  && contains "$OUTPUT" "leaving #48 open"; then
  pass "close-fixed does not close after a failed audit"
else
  fail "close-fixed does not close after a failed audit (rc=$RC): $OUTPUT"
fi

new_case resolve
export GH_ISSUE_JSON='{"title":"RUSTSEC-2026-0370: demo is unmaintained","body":""}'
run_secfix prepare --issue 48 --output "$CASE/report.md" --status-file "$CASE/status.env" \
  --repo owner/repo
unset GH_ISSUE_JSON
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" "Crate: demo"; then
  pass "prepare resolves the crate and advisory from the issue"
else
  fail "prepare resolves the crate and advisory from the issue (rc=$RC): $OUTPUT"
fi

new_case resolve-legacy
export GH_ISSUE_JSON='{"title":"RUSTSEC-2026-0370: demo is unmaintained","body":"| demo | 1.0.0 |"}'
run_secfix prepare --issue 48 --output "$CASE/report.md" --status-file "$CASE/status.env" \
  --repo owner/repo
unset GH_ISSUE_JSON
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" "Crate: demo"; then
  pass "prepare resolves crate from a legacy Package/Version row"
else
  fail "prepare resolves crate from a legacy Package/Version row (rc=$RC): $OUTPUT"
fi

new_case resolve-enriched
# shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
export GH_ISSUE_JSON='{"title":"Dependency audit failed","body":"| Advisory | Crate | Installed | CVSS | Patched | Fix |\n| --- | --- | --- | --- | --- | --- |\n| [RUSTSEC-2026-0370](https://example.invalid) demo advisory | `demo` | `1.0.0` | unknown | none | `cargo update -p demo` |"}'
run_secfix prepare --issue 48 --output "$CASE/report.md" --status-file "$CASE/status.env" \
  --repo owner/repo
unset GH_ISSUE_JSON
if [ "$RC" -eq 0 ] \
  && [ "$(status_of "$CASE/status.env")" = "ok" ] \
  && contains "$(cat "$CASE/report.md")" "Crate: demo"; then
  pass "prepare resolves crate from the enriched audit-report table"
else
  fail "prepare resolves crate from the enriched audit-report table (rc=$RC): $OUTPUT"
fi

new_case resolve-multi
# shellcheck disable=SC2016 # Markdown backticks are literal, not shell code.
export GH_ISSUE_JSON='{"title":"Dependency audit failed","body":"| Advisory | Crate | Installed | CVSS | Patched | Fix |\n| --- | --- | --- | --- | --- | --- |\n| [RUSTSEC-2026-0370](https://example.invalid) demo advisory | `demo` | `1.0.0` | unknown | none | x |\n| [RUSTSEC-2026-9999](https://example.invalid) other advisory | `demo` | `1.0.0` | unknown | none | x |"}'
SECFIX_ADVISORY_ROWS=2 run_secfix prepare --issue 48 --crate demo --advisory RUSTSEC-2026-0370 \
  --output "$CASE/report.md" --status-file "$CASE/status.env" --repo owner/repo
unset GH_ISSUE_JSON SECFIX_ADVISORY_ROWS
if [ "$RC" -eq 0 ] \
  && contains "$(cat "$CASE/report.md")" "Refs #48" \
  && ! contains "$(cat "$CASE/report.md")" "Fixes #48"; then
  pass "a multi-advisory issue stays Refs even when the target is fixed"
else
  fail "a multi-advisory issue stays Refs even when the target is fixed (rc=$RC): $OUTPUT"
fi

new_case run
run_secfix run --issue 48 --crate demo --advisory RUSTSEC-2026-0370 --dry-run
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "secfix: ok" \
  && contains "$OUTPUT" "gh pr create"; then
  pass "run prepares and publishes in one command"
else
  fail "run prepares and publishes in one command (rc=$RC): $OUTPUT"
fi

new_case run-fail
export CARGO_TEST_RC=1
run_secfix run --issue 48 --crate demo --advisory RUSTSEC-2026-0370 --dry-run
unset CARGO_TEST_RC
if [ "$RC" -eq 1 ] \
  && contains "$OUTPUT" "secfix: failed" \
  && contains "$OUTPUT" "gh pr create" \
  && contains "$OUTPUT" "--draft"; then
  pass "run publishes failed evidence before exiting nonzero"
else
  fail "run publishes failed evidence before exiting nonzero (rc=$RC): $OUTPUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All secfix helper tests passed."
