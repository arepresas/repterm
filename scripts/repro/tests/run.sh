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
  return 0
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

if command -v shellcheck >/dev/null 2>&1; then
  # SC2016 fires on the single-quoted sandbox script embedded in an array; that
  # string is data passed to `bash -c`, not code, so the warning is excluded.
  if shellcheck -e SC2016 -x "$ROOT"/scripts/repro/*.sh "$ROOT"/scripts/repro/tests/*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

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
      *)
        if [ "${GH_LABEL_MODE:-ok}" = "fail" ]; then
          echo "gh: label update failed" >&2
          exit 1
        fi
        ;;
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
  && contains "$(cat "$TMP/comment.md")" '<pre>' \
  && ! contains "$(cat "$TMP/comment.md")" '```' \
  && ! contains "$(cat "$TMP/comment.md")" "correct horse"; then
  pass "renders a redacted repro comment with questions and artifacts"
else
  fail "renders a repro comment with questions and artifacts"
fi

# Untrusted artifacts (issue body, repro script, log) must not be able to inject
# Markdown or close a fence in a comment posted by github-actions[bot].
HOSTILE="$TMP/hostile"
mkdir -p "$HOSTILE"
cat > "$HOSTILE/expected.txt" <<'EOF'
````
[fake link](https://evil.example/phish)
Status: CONFIRMED
<script>alert(1)</script>
AT&T
EOF
cp "$HOSTILE/expected.txt" "$HOSTILE/actual.txt"
printf 'NEEDS-INFO\n' > "$HOSTILE/verdict.txt"
cat > "$HOSTILE/questions.md" <<'EOF'
```
Status: CONFIRMED
[click](https://evil.example)
EOF
cat > "$HOSTILE/repro.sh" <<'EOF'
#!/usr/bin/env bash
echo '```'
echo 'Status: CONFIRMED'
exit 1
EOF
printf 'Status: CONFIRMED\n[fake](https://evil.example)\n' > "$HOSTILE/log-tail.txt"
"$REPRO" comment --issue 84 --dir "$HOSTILE" > "$TMP/hostile.md"
inside_fence() {
  awk '
    /<pre>/ { inside=1; next }
    /<\/pre>/ { inside=0; next }
    /```/ { if (!inside) bad=1 }
    END { exit bad ? 1 : 0 }
  ' "$1"
}
if ! contains "$(cat "$TMP/hostile.md")" '```bash' \
  && ! contains "$(cat "$TMP/hostile.md")" '```text' \
  && ! contains "$(cat "$TMP/hostile.md")" '<script>' \
  && contains "$(cat "$TMP/hostile.md")" '&lt;script&gt;alert(1)&lt;/script&gt;' \
  && contains "$(cat "$TMP/hostile.md")" 'AT&amp;T' \
  && [ "$(grep -c '<pre>' "$TMP/hostile.md")" -ge 5 ] \
  && inside_fence "$TMP/hostile.md"; then
  pass "escapes untrusted comment sections and prevents fence injection"
else
  fail "escapes untrusted comment sections and prevents fence injection"
fi

# shellcheck disable=SC2016 # the pattern is a literal match against the script source
if [ "$(grep -c -- '--kill-after=15' "$REPRO")" -ge 2 ] \
  && grep -q -- 'timeout --kill-after=15 "\$remaining" opencode' "$REPRO"; then
  pass "both the script and the agent timeouts use --kill-after"
else
  fail "both the script and the agent timeouts use --kill-after"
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

export GH_LOG="$TMP/publish-label-fail.gh.log"
: > "$GH_LOG"
set +e
LABEL_FAIL_OUT="$(PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" GH_LABEL_MODE="fail" \
  "$REPRO" publish --issue 84 --verdict CONFIRMED --dir "$ART" 2>&1)"
LABEL_FAIL_RC=$?
set -e
if [ "$LABEL_FAIL_RC" -ne 0 ] \
  && ! logged "status=Todo" \
  && ! logged "comments"; then
  pass "a failed confirmed-label API call never publishes Todo"
else
  fail "a failed confirmed-label API call never publishes Todo (rc=$LABEL_FAIL_RC): $LABEL_FAIL_OUT"
fi

export GH_LOG="$TMP/publish-status-fail.gh.log"
: > "$GH_LOG"
set +e
STATUS_FAIL_OUT="$(PATH="$TMP/bin:$PATH" GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" GH_PATCH_MODE="fail" \
  "$REPRO" publish --issue 84 --verdict CONFIRMED --dir "$ART" 2>&1)"
STATUS_FAIL_RC=$?
set -e
if [ "$STATUS_FAIL_RC" -ne 0 ] \
  && logged "labels[]=agent:repro-confirmed" \
  && logged "-X DELETE" \
  && logged "labels/agent:repro-confirmed" \
  && ! logged "comments"; then
  pass "a failed Todo PATCH rolls back agent:repro-confirmed"
else
  fail "a failed Todo PATCH rolls back agent:repro-confirmed (rc=$STATUS_FAIL_RC): $STATUS_FAIL_OUT"
fi

MODEL="opencode-go/test"
sed -n '/^agent_config() {/,/^}/p' "$REPRO" > "$TMP/agent-config.sh"
AGENT_CONFIG="$(MODEL="$MODEL" bash -c 'source "$1"; agent_config 84' _ "$TMP/agent-config.sh")"
if jq -e '
  (.permissions | any(.action == "read" and .resource == ".env*" and .effect == "deny")) and
  (.permissions | any(.action == "glob" and .resource == ".env*" and .effect == "deny")) and
  (.permissions | any(.action == "grep" and .resource == "*" and .effect == "deny"))
' >/dev/null <<<"$AGENT_CONFIG"; then
  pass "the agent config uses effective OpenCode V2 env-file controls"
else
  fail "the agent config has ineffective or missing env-file controls: $AGENT_CONFIG"
fi

RESTORE_REPO="$TMP/restore-protected"
mkdir -p "$RESTORE_REPO/scripts/perf"
printf 'protected\n' > "$RESTORE_REPO/scripts/perf/helper.sh"
git -C "$RESTORE_REPO" init -q
git -C "$RESTORE_REPO" config user.email "restore-test@example.com"
git -C "$RESTORE_REPO" config user.name "Restore Test"
git -C "$RESTORE_REPO" add scripts/perf/helper.sh
git -C "$RESTORE_REPO" commit -qm init
RESTORE_SHA="$(git -C "$RESTORE_REPO" rev-parse HEAD)"
rm -f "$RESTORE_REPO/scripts/perf/helper.sh"
sed -n '/^restore_protected_paths() {/,/^}/p' "$REPRO" > "$TMP/restore-protected.sh"
if REPO_ROOT="$RESTORE_REPO" bash -c \
  'source "$1"; restore_protected_paths "$2"' _ "$TMP/restore-protected.sh" "$RESTORE_SHA" \
  && [ "$(cat "$RESTORE_REPO/scripts/perf/helper.sh")" = "protected" ]; then
  pass "restore_protected_paths restores deleted protected files"
else
  fail "restore_protected_paths did not restore a deleted protected file"
fi

# shellcheck disable=SC2016 # the patterns are literal matches against the script source
if grep -q 'exec setsid --wait' "$REPRO" \
  && grep -Fq 'kill -TERM -- "-$run_pid"' "$REPRO" \
  && grep -Fq 'kill -KILL -- "-$run_pid"' "$REPRO"; then
  pass "the sandbox watchdog terminates the whole process group"
else
  fail "the sandbox watchdog does not terminate the whole process group"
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
env -u RUST_LOG DISPLAY=:0 "$REPRO" collect --dir "$COLLECT" --timeout 5 --allow-unsafe > "$TMP/collect.out"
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

# A fake bwrap that always fails forces the unsandboxed branch without
# depending on whether bubblewrap is installed on the test host.
NOBWRAP="$TMP/nobwrap"
mkdir -p "$NOBWRAP"
cat > "$NOBWRAP/bwrap" <<'EOF'
#!/usr/bin/env bash
exit 1
EOF
chmod +x "$NOBWRAP/bwrap"

clean_env() {
  env -u GH_TOKEN -u GITHUB_TOKEN -u AGENT_PAT -u OPENCODE_API_KEY \
    -u TINYFISH_API_KEY -u ACTIONS_RUNTIME_TOKEN \
    -u ACTIONS_ID_TOKEN_REQUEST_TOKEN -u ACTIONS_ID_TOKEN_REQUEST_URL "$@"
}

SAFE_DIR="$TMP/fail-closed"
mkdir -p "$SAFE_DIR"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho should-not-run\n' > "$SAFE_DIR/repro.sh"
set +e
SAFE_OUT="$(clean_env PATH="$NOBWRAP:$PATH" DISPLAY=:0 \
  "$REPRO" collect --dir "$SAFE_DIR" --timeout 5 2>&1)"
SAFE_RC=$?
set -e
if [ "$SAFE_RC" -ne 0 ] \
  && contains "$SAFE_OUT" "bubblewrap is required" \
  && [ ! -e "$SAFE_DIR/exit_code" ] \
  && [ ! -e "$SAFE_DIR/log.txt" ]; then
  pass "collect fails closed without bubblewrap"
else
  fail "collect fails closed without bubblewrap (rc=$SAFE_RC): $SAFE_OUT"
fi

UNSAFE_DIR="$TMP/allow-unsafe"
mkdir -p "$UNSAFE_DIR"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho unsafe-ran\nexit 7\n' > "$UNSAFE_DIR/repro.sh"
set +e
UNSAFE_OUT="$(clean_env PATH="$NOBWRAP:$PATH" DISPLAY=:0 \
  "$REPRO" collect --dir "$UNSAFE_DIR" --timeout 5 --allow-unsafe 2>&1)"
UNSAFE_RC=$?
set -e
if [ "$UNSAFE_RC" -eq 0 ] \
  && [ "$(cat "$UNSAFE_DIR/exit_code")" = "7" ] \
  && contains "$UNSAFE_OUT" "::warning::" \
  && contains "$(cat "$UNSAFE_DIR/log.txt")" "unsafe-ran"; then
  pass "--allow-unsafe runs the repro directly and warns loudly"
else
  fail "--allow-unsafe runs the repro directly and warns loudly (rc=$UNSAFE_RC): $UNSAFE_OUT"
fi

MUTATE_DIR="$TMP/sandbox-mutates-tracked"
mkdir -p "$MUTATE_DIR"
cat > "$MUTATE_DIR/repro.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
printf '\nmutated\n' >> README.md
exit 1
EOF
set +e
MUTATE_OUT="$(clean_env PATH="$NOBWRAP:$PATH" DISPLAY=:0 \
  "$REPRO" collect --dir "$MUTATE_DIR" --timeout 5 --allow-unsafe 2>&1)"
MUTATE_RC=$?
set -e
if [ "$MUTATE_RC" -ne 0 ] \
  && contains "$MUTATE_OUT" "modified tracked files" \
  && [ -e "$MUTATE_DIR/log.txt" ]; then
  pass "collect rejects tracked-file edits in the throwaway checkout"
else
  fail "collect rejects tracked-file edits in the throwaway checkout (rc=$MUTATE_RC): $MUTATE_OUT"
fi

TARGET_DIR="$TMP/sandbox-target-output"
mkdir -p "$TARGET_DIR"
cat > "$TARGET_DIR/repro.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
mkdir -p target
printf 'build output\n' > target/artifact
exit 2
EOF
set +e
TARGET_OUT="$(clean_env PATH="$NOBWRAP:$PATH" DISPLAY=:0 \
  "$REPRO" collect --dir "$TARGET_DIR" --timeout 5 --allow-unsafe 2>&1)"
TARGET_RC=$?
set -e
if [ "$TARGET_RC" -eq 0 ] \
  && [ "$(cat "$TARGET_DIR/exit_code")" = "2" ] \
  && [ -e "$TARGET_DIR/log.txt" ]; then
  pass "collect ignores target/ build output when checking integrity"
else
  fail "collect ignores target/ build output when checking integrity (rc=$TARGET_RC): $TARGET_OUT"
fi

CRED_DIR="$TMP/fail-closed-credentials"
mkdir -p "$CRED_DIR"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho should-not-run\n' > "$CRED_DIR/repro.sh"
set +e
CRED_OUT="$(PATH="$NOBWRAP:$PATH" DISPLAY=:0 GH_TOKEN="SANDBOX_TEST_TOKEN" \
  "$REPRO" collect --dir "$CRED_DIR" --timeout 5 --allow-unsafe 2>&1)"
CRED_RC=$?
set -e
if [ "$CRED_RC" -ne 0 ] \
  && contains "$CRED_OUT" "credentials are set" \
  && [ ! -e "$CRED_DIR/log.txt" ]; then
  pass "collect still refuses to run with credentials and no bubblewrap"
else
  fail "collect still refuses to run with credentials and no bubblewrap (rc=$CRED_RC): $CRED_OUT"
fi

if command -v bwrap >/dev/null 2>&1 \
  && bwrap --unshare-all --die-with-parent --clearenv --ro-bind / / true >/dev/null 2>&1; then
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

DUP_DIR="$TMP/run-duplicate"
mkdir -p "$DUP_DIR"
printf 'DUPLICATE\n' > "$DUP_DIR/verdict.txt"
printf '#42 is the same bug\n' > "$DUP_DIR/duplicate.txt"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$DUP_DIR/repro.sh"
export GH_LOG="$TMP/run-duplicate.gh.log"
: > "$GH_LOG"
set +e
DUP_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="Todo" \
  DISPLAY=:0 \
  bash "$REPRO" run --issue 84 --body-file "$TMP/body.md" --dir "$DUP_DIR" --skip-agent 2>&1)"
DUP_RC=$?
set -e
if [ "$DUP_RC" -eq 0 ] \
  && [ "$(cat "$DUP_DIR/verdict.txt")" = "DUPLICATE" ] \
  && logged "status=needs-info" \
  && ! logged "status=Todo" \
  && ! logged "labels[]=agent:repro-confirmed"; then
  pass "DUPLICATE never reaches Todo and never claims a confirmed repro"
else
  fail "DUPLICATE never reaches Todo (rc=$DUP_RC): $DUP_OUT"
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
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent --allow-unsafe 2>&1)"
RUN_RC=$?
set -e
if [ "$RUN_RC" -eq 0 ] \
  && logged "status=needs-info" \
  && logged "status=Todo" \
  && logged "labels[]=agent:repro-confirmed" \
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
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent --allow-unsafe 2>&1)"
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
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent --allow-unsafe 2>&1)"
TIMEOUT_RC=$?
set -e
if [ "$TIMEOUT_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && ! logged "status=Todo"; then
  pass "a timed-out repro keeps CONFIRMED out of Todo"
else
  fail "a timed-out repro keeps CONFIRMED out of Todo (rc=$TIMEOUT_RC): $TIMEOUT_OUT"
fi

# A Cargo/toolchain failure proves nothing about the bug: it must not publish
# CONFIRMED just because the agent wrote expected/actual files.
cat > "$RUN_DIR/repro.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "Updating crates.io index"
echo "error: failed to get \`serde\` as a dependency of package \`repterm\`"
echo "error: failed to download from https://index.crates.io/"
exit 101
EOF
chmod +x "$RUN_DIR/repro.sh"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
export GH_LOG="$TMP/run-infra.gh.log"
: > "$GH_LOG"
set +e
INFRA_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent --allow-unsafe 2>&1)"
INFRA_RC=$?
set -e
if [ "$INFRA_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && contains "$(cat "$RUN_DIR/questions.md")" "did not execute" \
  && ! logged "status=Todo"; then
  pass "a Cargo/toolchain failure is classified NEEDS-INFO"
else
  fail "a Cargo/toolchain failure is classified NEEDS-INFO (rc=$INFRA_RC): $INFRA_OUT"
fi

cat > "$RUN_DIR/repro.sh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
echo "thread 'main' panicked at src/lib.rs:1:1:"
echo "assertion failed: left == right"
exit 101
EOF
chmod +x "$RUN_DIR/repro.sh"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
export GH_LOG="$TMP/run-assertion.gh.log"
: > "$GH_LOG"
set +e
ASSERT_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent --allow-unsafe 2>&1)"
ASSERT_RC=$?
set -e
if [ "$ASSERT_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "CONFIRMED" ] \
  && logged "status=Todo"; then
  pass "a genuine test failure stays CONFIRMED"
else
  fail "a genuine test failure stays CONFIRMED (rc=$ASSERT_RC): $ASSERT_OUT"
fi

printf '#!/usr/bin/env bash\nset -euo pipefail\nexit 1\n' > "$RUN_DIR/repro.sh"
printf 'CONFIRMED\n' > "$RUN_DIR/verdict.txt"
export GH_LOG="$TMP/run-no-bwrap.gh.log"
: > "$GH_LOG"
set +e
BW_OUT="$(clean_env PATH="$NOBWRAP:$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  DISPLAY=:0 \
  bash "$CONFIRMED_REPO/scripts/repro/repro.sh" run --issue 84 --body-file "$TMP/body.md" --dir "$RUN_DIR" --skip-agent 2>&1)"
BW_RC=$?
set -e
if [ "$BW_RC" -eq 0 ] \
  && [ "$(cat "$RUN_DIR/verdict.txt")" = "NEEDS-INFO" ] \
  && contains "$BW_OUT" "bubblewrap is required" \
  && ! logged "status=Todo"; then
  pass "a missing bubblewrap downgrades a run to NEEDS-INFO"
else
  fail "a missing bubblewrap downgrades a run to NEEDS-INFO (rc=$BW_RC): $BW_OUT"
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

ORDER_DIR="$TMP/publish-order"
mkdir -p "$ORDER_DIR"
printf 'NEEDS-INFO\n' > "$ORDER_DIR/verdict.txt"
export GH_LOG="$TMP/publish-order.gh.log"
: > "$GH_LOG"
PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  bash "$REPRO" publish --issue 84 --dir "$ORDER_DIR" > /dev/null 2>&1
PATCH_LINE="$(grep -n -- '-X PATCH' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
COMMENT_LINE="$(grep -n 'comments' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
if [ -n "$PATCH_LINE" ] && [ -n "$COMMENT_LINE" ] \
  && [ "$PATCH_LINE" -lt "$COMMENT_LINE" ]; then
  pass "publish updates the status before posting the comment"
else
  fail "publish updates the status before posting the comment (patch=${PATCH_LINE:-none} comment=${COMMENT_LINE:-none})"
fi

LABEL_DIR="$TMP/label-needs-info"
mkdir -p "$LABEL_DIR"
printf 'NEEDS-INFO\n' > "$LABEL_DIR/verdict.txt"
export GH_LOG="$TMP/label-needs-info.gh.log"
: > "$GH_LOG"
set +e
LABEL_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  bash "$REPRO" publish --issue 84 --dir "$LABEL_DIR" 2>&1)"
LABEL_RC=$?
set -e
if [ "$LABEL_RC" -eq 0 ] \
  && logged "label create agent:needs-info" \
  && logged "labels[]=agent:needs-info" \
  && contains "$(cat "$GH_LOG")" "labels/agent:needs-info" \
  && ! logged "labels[]=agent:repro-confirmed"; then
  pass "NEEDS-INFO clears other verdict labels and applies agent:needs-info"
else
  fail "NEEDS-INFO applies agent:needs-info (rc=$LABEL_RC): $LABEL_OUT"
fi

LABEL_OK="$TMP/label-confirmed"
mkdir -p "$LABEL_OK"
printf 'CONFIRMED\n' > "$LABEL_OK/verdict.txt"
export GH_LOG="$TMP/label-confirmed.gh.log"
: > "$GH_LOG"
set +e
LABEL_OK_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  bash "$REPRO" publish --issue 84 --dir "$LABEL_OK" 2>&1)"
LABEL_OK_RC=$?
set -e
if [ "$LABEL_OK_RC" -eq 0 ] \
  && ! contains "$(cat "$GH_LOG")" "labels[]=agent:needs-info" \
  && contains "$(cat "$GH_LOG")" "labels/agent:needs-info" \
  && logged "label create agent:repro-confirmed" \
  && logged "labels[]=agent:repro-confirmed"; then
  pass "CONFIRMED removes agent:needs-info, adds agent:repro-confirmed"
else
  fail "CONFIRMED applies agent:repro-confirmed (rc=$LABEL_OK_RC): $LABEL_OK_OUT"
fi

LABEL_ORDER="$TMP/label-confirmed-order"
mkdir -p "$LABEL_ORDER"
printf 'CONFIRMED\n' > "$LABEL_ORDER/verdict.txt"
export GH_LOG="$TMP/label-confirmed-order.gh.log"
: > "$GH_LOG"
set +e
LABEL_ORDER_OUT="$(PATH="$TMP/bin:$PATH" \
  GITHUB_REPOSITORY="owner/repo" \
  GH_STATUS="needs-info" \
  bash "$REPRO" publish --issue 84 --dir "$LABEL_ORDER" 2>&1)"
LABEL_ORDER_RC=$?
set -e
CONFIRM_LABEL_LINE="$(grep -nF -- 'labels[]=agent:repro-confirmed' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
TODO_PATCH_LINE="$(grep -nF -- 'status=Todo' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
if [ "$LABEL_ORDER_RC" -eq 0 ] \
  && [ -n "$CONFIRM_LABEL_LINE" ] && [ -n "$TODO_PATCH_LINE" ] \
  && [ "$CONFIRM_LABEL_LINE" -lt "$TODO_PATCH_LINE" ]; then
  pass "CONFIRMED applies agent:repro-confirmed before the Todo PATCH"
else
  fail "CONFIRMED applies agent:repro-confirmed before the Todo PATCH (rc=$LABEL_ORDER_RC label=${CONFIRM_LABEL_LINE:-none} patch=${TODO_PATCH_LINE:-none}): $LABEL_ORDER_OUT"
fi

# The handoff between the two workflows: agent-todo must never claim a bug in
# Todo unless the repro helper confirmed it. Extract the production jq filter so
# this test fails if the workflow query drifts.
cat > "$TMP/extract-todo-filter.awk" <<'AWK'
/-q '\.\[\] \| select\(\.pull_request == null\)/ { grab = 1 }
grab {
  line = $0
  sub(/^[ \t]*-q '/, "", line)
  last = (line ~ /'[ \t]*$/)
  if (last) sub(/'[ \t]*$/, "", line)
  buf = (buf == "" ? line : buf "\n" line)
  if (last) { print buf; exit }
}
AWK
TODO_FILTER="$(awk -f "$TMP/extract-todo-filter.awk" "$ROOT/.github/workflows/agent-todo.yml")"
cat > "$TMP/todo-issues.json" <<'EOF'
[
  {"number": 1, "title": "bug awaiting repro", "pull_request": null, "status": {"name": "Todo"}, "labels": [{"name": "bug"}]},
  {"number": 2, "title": "confirmed bug", "pull_request": null, "status": {"name": "Todo"}, "labels": [{"name": "bug"}, {"name": "agent:repro-confirmed"}]},
  {"number": 3, "title": "feature request", "pull_request": null, "status": {"name": "Todo"}, "labels": []},
  {"number": 4, "title": "bug already claimed", "pull_request": null, "status": {"name": "In progress"}, "labels": [{"name": "bug"}, {"name": "agent:repro-confirmed"}]},
  {"number": 5, "title": "pull request", "pull_request": {"url": "https://example.test/pr/5"}, "status": {"name": "Todo"}, "labels": []}
]
EOF
if [ -z "$TODO_FILTER" ] \
  || ! jq -r "$TODO_FILTER" < "$TMP/todo-issues.json" > "$TMP/todo-picked.txt"; then
  fail "agent-todo Todo filter is missing or invalid: ${TODO_FILTER:-empty}"
else
  TODO_PICKED="$(cat "$TMP/todo-picked.txt")"
  if contains "$TODO_PICKED" "confirmed bug" \
    && contains "$TODO_PICKED" "feature request" \
    && ! contains "$TODO_PICKED" "bug awaiting repro" \
    && ! contains "$TODO_PICKED" "bug already claimed" \
    && ! contains "$TODO_PICKED" "pull request"; then
    pass "agent-todo skips a Todo bug without agent:repro-confirmed"
  else
    fail "agent-todo skips a Todo bug without agent:repro-confirmed: ${TODO_PICKED:-empty}"
  fi
fi

TRACKED_REPO="$TMP/tracked-repo"
mkdir -p "$TRACKED_REPO/scripts" "$TRACKED_REPO/repro"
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
