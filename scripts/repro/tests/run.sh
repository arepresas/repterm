#!/usr/bin/env bash
# Exercise the repro helper without network access.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping repro helper tests"; exit 0; }
command -v timeout >/dev/null 2>&1 || { echo "timeout not installed; skipping repro helper tests"; exit 0; }
command -v git >/dev/null 2>&1 || { echo "git not installed; skipping repro helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
REPRO="$ROOT/scripts/repro/repro.sh"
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

logged() {
  contains "$(cat "$GH_LOG")" "$1"
}

mkdir -p "$TMP/bin"
cat > "$TMP/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${GH_LOG:?GH_LOG must be set}"
args="$*"
case "$args" in
  label\ create*)
    ;;
  *"-X POST"*"git/commits"*)
    printf 'lock-sha\n'
    ;;
  *"git/commits/"*)
    printf 'tree-sha\n'
    ;;
  *"-X POST"*"git/refs"*)
    if [ "${GH_LOCK_HELD:-0}" = "1" ]; then
      echo "gh: reference already exists" >&2
      exit 1
    fi
    ;;
  *"-X DELETE"*"git/refs/"*)
    ;;
  *"-X PATCH"*"issues/"*)
    if [ "${GH_PATCH_MODE:-ok}" = "fail" ]; then
      echo "gh: status update failed" >&2
      exit 1
    fi
    case "$args" in
      *"status=Todo"*) printf 'Todo\n' ;;
      *) printf 'needs-info\n' ;;
    esac
    ;;
  *"issues/"*"comments"*)
    ;;
  *"issues/"*"labels"*)
    case "$args" in
      *"--paginate"*) printf '%s\n' "${GH_LABELS:-}" ;;
      *) ;;
    esac
    ;;
  *"repos/"*"issues/"*)
    printf '%s\n' "${GH_STATUS:-needs-info}"
    ;;
  *)
    echo "unexpected gh call: $args" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$TMP/bin/gh"

# Avoid embedding a realistic credential shape in the repository: the todo
# workflow rejects staged diffs that look like a GitHub token.
GH_PREFIX="gh"; GH_PREFIX+="p_"
GH_TOKEN_VALUE="${GH_PREFIX}$(printf 'x%.0s' {1..30})"
PAT_PREFIX="github_"; PAT_PREFIX+="pat_"
PAT_TOKEN_VALUE="${PAT_PREFIX}$(printf 'y%.0s' {1..30})"

SECRET_LOG="$(printf 'GH_TOKEN=%s\npassword=hunter2\npassword="correct horse"\nOPENCODE_API_KEY=%s\ngithub=%s\n{"token":"json-secret"}\nAuthorization: Bearer abc.def.ghi\nhttps://user:pass@example.com/path\nRUST_LOG=debug\n' \
  "$GH_TOKEN_VALUE" "$PAT_TOKEN_VALUE" "$PAT_TOKEN_VALUE")"
REDACTED="$(printf '%s\n' "$SECRET_LOG" | "$REPRO" redact)"
if ! contains "$REDACTED" "$GH_TOKEN_VALUE" \
  && ! contains "$REDACTED" "$PAT_TOKEN_VALUE" \
  && ! contains "$REDACTED" "hunter2" \
  && ! contains "$REDACTED" "correct horse" \
  && ! contains "$REDACTED" "json-secret" \
  && ! contains "$REDACTED" "user:pass" \
  && contains "$REDACTED" "[REDACTED]" \
  && contains "$REDACTED" "RUST_LOG=debug"; then
  pass "redacts credentials and keeps non-secret log lines"
else
  fail "redacts credentials and keeps non-secret log lines: $REDACTED"
fi

printf 'CONFIRMED\n' > "$TMP/confirmed.txt"
printf 'Verdict: NEEDS-INFO\n' > "$TMP/needs-info.txt"
printf 'Verdict: DUPLICATE 42\n' > "$TMP/duplicate.txt"
if [ "$("$REPRO" classify --input "$TMP/confirmed.txt")" = "CONFIRMED" ] \
  && [ "$("$REPRO" classify --input "$TMP/needs-info.txt")" = "NEEDS-INFO" ] \
  && [ "$("$REPRO" classify --input "$TMP/duplicate.txt")" = "DUPLICATE" ] \
  && [ "$(printf 'unexpected\n' | "$REPRO" classify)" = "NEEDS-INFO" ] \
  && [ "$(printf 'not CONFIRMED; NEEDS-INFO\n' | "$REPRO" classify)" = "NEEDS-INFO" ] \
  && [ "$(printf 'Verdict: not CONFIRMED; NEEDS-INFO\n' | "$REPRO" classify)" = "NEEDS-INFO" ] \
  && [ "$(printf 'Verdict: CONFIRMED\nVerdict: NEEDS-INFO\n' | "$REPRO" classify)" = "NEEDS-INFO" ] \
  && [ "$(printf 'CONFIRMED\nNEEDS-INFO\n' | "$REPRO" classify)" = "NEEDS-INFO" ]; then
  pass "classifies verdicts and fails closed"
else
  fail "classifies verdicts and fails closed"
fi

printf 'the tab keeps stale output\n' > "$TMP/body.md"
if "$REPRO" prompt --issue 84 --body-file "$TMP/body.md" > "$TMP/prompt.md" \
  && contains "$(cat "$TMP/prompt.md")" "Issue #84" \
  && contains "$(cat "$TMP/prompt.md")" "the tab keeps stale output" \
  && contains "$(cat "$TMP/prompt.md")" "CONFIRMED" \
  && contains "$(cat "$TMP/prompt.md")" "Do not run shell commands"; then
  pass "renders the issue body and safety rules into the prompt"
else
  fail "renders the issue body and safety rules into the prompt"
fi

ART="$TMP/repro/84"
mkdir -p "$ART"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$ART/repro.sh"
printf 'no stale output\n' > "$ART/expected.txt"
printf 'stale output\npassword="correct horse"\n' > "$ART/actual.txt"
printf 'NEEDS-INFO\n' > "$ART/verdict.txt"
printf 'RUST_LOG=debug\n' > "$ART/log-tail.txt"

"$REPRO" comment --issue 84 --dir "$ART" --artifacts-url "https://example.test/artifact" > "$TMP/comment.md"
if contains "$(cat "$TMP/comment.md")" "## Repro attempt" \
  && contains "$(cat "$TMP/comment.md")" "Verdict: **NEEDS-INFO**" \
  && contains "$(cat "$TMP/comment.md")" "### Questions" \
  && contains "$(cat "$TMP/comment.md")" "Which repterm version" \
  && contains "$(cat "$TMP/comment.md")" "https://example.test/artifact" \
  && contains "$(cat "$TMP/comment.md")" '```bash' \
  && ! contains "$(cat "$TMP/comment.md")" "correct horse"; then
  pass "renders a redacted repro comment with questions and artifacts"
else
  fail "renders a repro comment with questions and artifacts"
fi

if "$REPRO" publish --issue 84 --dir "$ART" --dry-run > "$TMP/publish-needs-info.txt" \
  && contains "$(cat "$TMP/publish-needs-info.txt")" "Status: needs-info" \
  && ! contains "$(cat "$TMP/publish-needs-info.txt")" "Status: Todo"; then
  pass "NEEDS-INFO stays out of Todo"
else
  fail "NEEDS-INFO stays out of Todo"
fi

printf 'CONFIRMED\n' > "$ART/verdict.txt"
if "$REPRO" publish --issue 84 --dir "$ART" --dry-run > "$TMP/publish-confirmed.txt" \
  && contains "$(cat "$TMP/publish-confirmed.txt")" "Status: Todo"; then
  pass "CONFIRMED unlocks Todo"
else
  fail "CONFIRMED unlocks Todo"
fi

COLLECT="$TMP/collect"
mkdir -p "$COLLECT"
cat > "$COLLECT/repro.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
echo "RUST_LOG=\${RUST_LOG:-unset}"
echo "password=hunter2"
exit 3
EOF
env -u RUST_LOG DISPLAY=:0 "$REPRO" collect --dir "$COLLECT" --timeout 5 > "$TMP/collect.out"
if [ "$(cat "$COLLECT/exit_code")" = "3" ] \
  && contains "$(cat "$COLLECT/log.txt")" "RUST_LOG=debug" \
  && ! contains "$(cat "$COLLECT/log.txt")" "hunter2" \
  && [ "$(wc -l < "$COLLECT/log-tail.txt" | tr -d ' ')" -le 200 ]; then
  pass "captures a bounded, redacted log with the exit code"
else
  fail "captures a bounded, redacted log with the exit code"
fi

"$REPRO" comment --issue 84 --dir "$COLLECT" > "$TMP/collect-comment.md"
if contains "$(cat "$TMP/collect-comment.md")" "exit 3"; then
  pass "shows the repro exit code in the comment"
else
  fail "shows the repro exit code in the comment"
fi

if command -v bwrap >/dev/null 2>&1; then
  SANDBOX_DIR="$TMP/sandbox-leak"
  mkdir -p "$SANDBOX_DIR"
  cat > "$SANDBOX_DIR/repro.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
leak=0
for f in /proc/[0-9]*/environ; do
  if [ -r "$f" ] && timeout 1 grep -aq 'SANDBOX_TEST_TOKEN' "$f" 2>/dev/null; then
    echo "LEAK $f"
    leak=1
  fi
done
[ "$leak" -eq 0 ] && echo sandbox-isolated
exit 1
EOF
  chmod +x "$SANDBOX_DIR/repro.sh"
  GH_TOKEN="SANDBOX_TEST_TOKEN" DISPLAY=:0 \
    "$REPRO" collect --dir "$SANDBOX_DIR" --timeout 10 > "$TMP/sandbox.out"
  if contains "$(cat "$SANDBOX_DIR/log.txt")" "sandbox-isolated" \
    && ! contains "$(cat "$SANDBOX_DIR/log.txt")" "LEAK"; then
    pass "the repro sandbox hides the helper environment"
  else
    fail "the repro sandbox hides the helper environment"
  fi
fi

RUN_DIR="$TMP/run-needs-info"
mkdir -p "$RUN_DIR"
printf 'NEEDS-INFO\n' > "$RUN_DIR/verdict.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$RUN_DIR/repro.sh"
chmod +x "$RUN_DIR/repro.sh"
printf 'password="correct horse"\n' > "$RUN_DIR/notes.txt"
export GH_LOG="$TMP/run-needs-info.gh.log"
: > "$GH_LOG"
set +e
RUN_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="Todo" \
  DISPLAY=:0 \
  bash "$REPRO" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent 2>&1)"
RUN_RC=$?
set -e
if [ "$RUN_RC" -eq 0 ] \
  && logged "-X PATCH" \
  && logged "status=needs-info" \
  && logged "comments" \
  && ! logged "status=Todo" \
  && ! contains "$(cat "$RUN_DIR/notes.txt")" "correct horse"; then
  pass "run parks the issue before the agent and NEEDS-INFO stays out of Todo"
else
  fail "run parks the issue before the agent and NEEDS-INFO stays out of Todo (rc=$RUN_RC): $RUN_OUT"
fi

CLAIMED_DIR="$TMP/run-claimed"
mkdir -p "$CLAIMED_DIR"
printf 'NEEDS-INFO\n' > "$CLAIMED_DIR/verdict.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$CLAIMED_DIR/repro.sh"
export GH_LOG="$TMP/run-claimed.gh.log"
: > "$GH_LOG"
set +e
CLAIMED_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="In progress" \
  DISPLAY=:0 \
  bash "$REPRO" run --issue 84 --body-file "$TMP/body.md" --dir "$CLAIMED_DIR" --skip-agent 2>&1)"
CLAIMED_RC=$?
set -e
if [ "$CLAIMED_RC" -eq 0 ] \
  && ! logged "-X PATCH" \
  && ! logged "comments"; then
  pass "run skips an issue that is already claimed"
else
  fail "run skips an issue that is already claimed (rc=$CLAIMED_RC): $CLAIMED_OUT"
fi

CONFIRMED_REPO="$TMP/confirmed-repo"
mkdir -p "$CONFIRMED_REPO/scripts"
cp -R "$ROOT/scripts/repro" "$CONFIRMED_REPO/scripts/repro"
git -C "$CONFIRMED_REPO" init -q
git -C "$CONFIRMED_REPO" config user.email "repro-test@example.com"
git -C "$CONFIRMED_REPO" config user.name "Repro Test"
git -C "$CONFIRMED_REPO" add scripts/repro
git -C "$CONFIRMED_REPO" commit -qm init
RUN_DIR="$CONFIRMED_REPO/repro/84"
mkdir -p "$RUN_DIR"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\nexit 1\n' > "$RUN_DIR/repro.sh"
chmod +x "$RUN_DIR/repro.sh"
printf 'command succeeds\n' > "$RUN_DIR/expected.txt"
printf 'command fails\n' > "$RUN_DIR/actual.txt"
export GH_LOG="$TMP/run-confirmed.gh.log"
: > "$GH_LOG"
set +e
RUN_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="Todo" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent 2>&1)"
RUN_RC=$?
set -e
if [ "$RUN_RC" -eq 0 ] \
  && logged "status=needs-info" \
  && logged "status=Todo" \
  && logged "comments"; then
  pass "run parks the issue and publishes CONFIRMED as Todo"
else
  fail "run parks the issue and publishes CONFIRMED as Todo (rc=$RUN_RC): $RUN_OUT"
fi

printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\nexit 0\n' > "$RUN_DIR/repro.sh"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
export GH_LOG="$TMP/run-zero.gh.log"
: > "$GH_LOG"
set +e
ZERO_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent 2>&1)"
ZERO_RC=$?
set -e
if [ "$ZERO_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && ! logged "status=Todo"; then
  pass "an exiting-0 repro keeps CONFIRMED out of Todo"
else
  fail "an exiting-0 repro keeps CONFIRMED out of Todo (rc=$ZERO_RC): $ZERO_OUT"
fi

printf '#!/usr/bin/env bash\nset -euo pipefail\nexit 124\n' > "$RUN_DIR/repro.sh"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
export GH_LOG="$TMP/run-timeout.gh.log"
: > "$GH_LOG"
set +e
TIMEOUT_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent 2>&1)"
TIMEOUT_RC=$?
set -e
if [ "$TIMEOUT_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && ! logged "status=Todo"; then
  pass "a timed-out repro keeps CONFIRMED out of Todo"
else
  fail "a timed-out repro keeps CONFIRMED out of Todo (rc=$TIMEOUT_RC): $TIMEOUT_OUT"
fi

LOCKED_DIR="$TMP/run-locked"
mkdir -p "$LOCKED_DIR"
printf 'NEEDS-INFO\n' > "$LOCKED_DIR/verdict.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$LOCKED_DIR/repro.sh"
export GH_LOG="$TMP/run-locked.gh.log"
: > "$GH_LOG"
set +e
LOCKED_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="Todo" \
  GH_LOCK_HELD=1 \
  DISPLAY=:0 \
  bash "$REPRO" run --issue 84 --body-file "$TMP/body.md" --dir "$LOCKED_DIR" --skip-agent 2>&1)"
LOCKED_RC=$?
set -e
if [ "$LOCKED_RC" -eq 0 ] \
  && ! logged "-X PATCH" \
  && ! logged "comments"; then
  pass "run skips an issue whose agent lock is held"
else
  fail "run skips an issue whose agent lock is held (rc=$LOCKED_RC): $LOCKED_OUT"
fi

FAIL_DIR="$TMP/publish-fail"
mkdir -p "$FAIL_DIR"
printf 'NEEDS-INFO\n' > "$FAIL_DIR/verdict.txt"
export GH_LOG="$TMP/publish-fail.gh.log"
: > "$GH_LOG"
set +e
FAIL_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  GH_PATCH_MODE="fail" \
  bash "$REPRO" publish --issue 84 --dir "$FAIL_DIR" 2>&1)"
FAIL_RC=$?
set -e
if [ "$FAIL_RC" -ne 0 ] && ! logged "comments"; then
  pass "a failed status update stops before the comment"
else
  fail "a failed status update stops before the comment (rc=$FAIL_RC): $FAIL_OUT"
fi

TRACKED_REPO="$TMP/tracked-repo"
mkdir -p "$TRACKED_REPO/scripts"
cp -R "$ROOT/scripts/repro" "$TRACKED_REPO/scripts/repro"
printf 'original\n' > "$TRACKED_REPO/tracked.txt"
git -C "$TRACKED_REPO" init -q
git -C "$TRACKED_REPO" config user.email "repro-test@example.com"
git -C "$TRACKED_REPO" config user.name "Repro Test"
git -C "$TRACKED_REPO" add tracked.txt scripts/repro
git -C "$TRACKED_REPO" commit -qm init

cat > "$TMP/bin/opencode" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '%s\n' "$*" >> "${OPENCODE_LOG:?OPENCODE_LOG must be set}"
printf 'CONFIRMED\n' > "${STUB_ISSUE_DIR}/verdict.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "${STUB_ISSUE_DIR}/repro.sh"
chmod +x "${STUB_ISSUE_DIR}/repro.sh"
printf 'modified\n' > "${STUB_REPO}/tracked.txt"
printf 'agent summary\n'
EOF
chmod +x "$TMP/bin/opencode"

TRACKED_DIR="$TRACKED_REPO/repro/84"
export GH_LOG="$TMP/tracked.gh.log"
: > "$GH_LOG"
set +e
TRACKED_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  STUB_ISSUE_DIR="$TRACKED_DIR" \
  STUB_REPO="$TRACKED_REPO" \
  OPENCODE_LOG="$TMP/opencode.log" \
  bash "$TRACKED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$TRACKED_DIR" 2>&1)"
TRACKED_RC=$?
set -e
if [ "$TRACKED_RC" -eq 0 ] \
  && [ "$(cat "$TRACKED_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && ! logged "status=Todo"; then
  pass "a tracked-file change downgrades an agent CONFIRMED to NEEDS-INFO"
else
  fail "a tracked-file change downgrades an agent CONFIRMED to NEEDS-INFO (rc=$TRACKED_RC): $TRACKED_OUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All repro helper tests passed."
