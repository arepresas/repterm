#!/usr/bin/env bash
# Exercise the read-only triage helper without network access.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping triage helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
TRIAGE="$ROOT/scripts/agent/triage.sh"
TMP="$(mktemp -d)"
trap 'rm -rf -- "$TMP"' EXIT

FAIL=0

# Build a token-shaped fixture at runtime so the repo credential scan
# (gh[pousr]_[A-Za-z0-9]{20,}) does not match a hard-coded literal.
GH_PREFIX="gh"; GH_PREFIX+="p_"
TRIAGE_TEST_TOKEN="${GH_PREFIX}$(printf 'x%.0s' {1..30})"
export TRIAGE_TEST_TOKEN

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
  *"search issues"*)
    if [ "${GH_SEARCH_MODE:-ok}" = "fail" ]; then
      echo "gh: search failed" >&2
      exit 1
    fi
    if [ -n "${GH_SEARCH_FILE:-}" ]; then
      cat "$GH_SEARCH_FILE"
    else
      printf '[]\n'
    fi
    ;;
  *"-X DELETE"*"/labels/"*)
    if [ "${GH_LABEL_MODE:-ok}" = "fail" ]; then
      echo "gh: label update failed" >&2
      exit 1
    fi
    ;;
  *"-X POST"*"/labels"*)
    if [ "${GH_LABEL_MODE:-ok}" = "fail" ]; then
      echo "gh: label update failed" >&2
      exit 1
    fi
    ;;
  *"-X PATCH"*"issues/"*)
    if [ "${GH_STATUS_MODE:-ok}" = "fail" ]; then
      echo "gh: status update failed" >&2
      exit 1
    fi
    case "$args" in
      *"status=Backlog"*) printf 'Backlog\n' ;;
      *"status=Todo"*) printf 'Todo\n' ;;
      *) printf 'ok\n' ;;
    esac
    ;;
  *"comments"*"-F body=@"*)
    body="${args#*-F body=@}"
    body="${body%% *}"
    if [ -n "${GH_COMMENT_OUT:-}" ]; then
      cp "$body" "$GH_COMMENT_OUT"
    fi
    if [ "${GH_COMMENT_MODE:-ok}" = "fail" ]; then
      echo "gh: comment failed" >&2
      exit 1
    fi
    ;;
  *"git/commits"*)
    printf 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n'
    ;;
  *"-X POST"*"git/refs"*)
    if [ "${GH_LOCK_MODE:-ok}" = "fail" ]; then
      echo "gh: reference already exists" >&2
      exit 1
    fi
    ;;
  *"git/ref/agent-locks/"*)
    ;;
  *"-X PATCH"*"git/refs"*)
    ;;
  *"-X DELETE"*"git/refs"*)
    ;;
  *"repos/"*"issues/"*"--jq"*)
    printf '%s\n' "${GH_STATUS:-}"
    ;;
  *"repos/"*"issues/"*)
    if [ -n "${GH_ISSUE_FILE:-}" ]; then
      cat "$GH_ISSUE_FILE"
    else
      printf '%s\n' "${GH_ISSUE_JSON:-{\}}"
    fi
    ;;
  *)
    echo "unexpected gh call: $args" >&2
    exit 1
    ;;
esac
EOF
chmod +x "$TMP/bin/gh"

cat > "$TMP/bin/opencode" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
log="${OPENCODE_LOG:-/dev/null}"
{
  printf 'ARGS=%s\n' "$*"
  printf 'GH_TOKEN=%s\n' "${GH_TOKEN-unset}"
  printf 'GITHUB_TOKEN=%s\n' "${GITHUB_TOKEN-unset}"
  printf 'AGENT_PAT=%s\n' "${AGENT_PAT-unset}"
  printf 'CONFIG=%s\n' "${OPENCODE_CONFIG_CONTENT:-unset}"
  printf 'DISABLE_PROJECT_CONFIG=%s\n' "${OPENCODE_DISABLE_PROJECT_CONFIG:-unset}"
} >> "$log"
if [ "${OPENCODE_SLEEP:-0}" = "1" ]; then
  exec sleep 3
fi
printf 'agent note token %s\n' "${TRIAGE_TEST_TOKEN:-test-token}"
printf 'x%.0s' {1..9000}
printf '\n'
EOF
chmod +x "$TMP/bin/opencode"

run_triage() {
  local name="$1"
  shift
  export GH_LOG="$TMP/$name.gh.log"
  : > "$GH_LOG"
  export GH_COMMENT_OUT="$TMP/$name.comment.md"
  : > "$GH_COMMENT_OUT"
  export GITHUB_STEP_SUMMARY="$TMP/$name-summary.md"
  : > "$GITHUB_STEP_SUMMARY"
  set +e
  OUTPUT="$(PATH="$TMP/bin:$PATH" \
    GITHUB_REPOSITORY="${GH_REPO:-owner/repo}" \
    GH_STATUS="${GH_STATUS:-Todo}" \
    GH_LABEL_MODE="${GH_LABEL_MODE:-ok}" \
    GH_STATUS_MODE="${GH_STATUS_MODE:-ok}" \
    GH_COMMENT_MODE="${GH_COMMENT_MODE:-ok}" \
    GH_LOCK_MODE="${GH_LOCK_MODE:-ok}" \
    GH_SEARCH_MODE="${GH_SEARCH_MODE:-ok}" \
    GH_SEARCH_FILE="${GH_SEARCH_FILE:-}" \
    GH_ISSUE_FILE="${GH_ISSUE_FILE:-}" \
    GH_TOKEN="${GH_TOKEN:-}" \
    OPENCODE_LOG="${OPENCODE_LOG:-}" \
    OPENCODE_SLEEP="${OPENCODE_SLEEP:-0}" \
    TRIAGE_AGENT_TIMEOUT="${TRIAGE_AGENT_TIMEOUT:-300}" \
    TRIAGE_SKIP_DUPLICATES="${TRIAGE_SKIP_DUPLICATES:-1}" \
    bash "$TRIAGE" "$@" 2>&1)"
  RC=$?
  set -e
}

cat > "$TMP/feature.md" <<'EOF'
### Problem / motivation

Issue intake is manual and inconsistent.

### Proposed solution

Add an agent-triage helper.

### Area

Build / install

### Success criteria

- [ ] Every new issue gets an area label
EOF

run_triage "feature" analyze --issue 79 --title '[Feature]: Auto-triage' \
  --body-file "$TMP/feature.md" --labels enhancement
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "kind=feature" \
  && contains "$OUTPUT" "area=area:build" \
  && contains "$OUTPUT" "needs_info=0" \
  && contains "$OUTPUT" "template_mismatch=0" \
  && contains "$OUTPUT" "priority=P3"; then
  pass "classifies a complete feature request"
else
  fail "classifies a complete feature request (rc=$RC): $OUTPUT"
fi

run_triage "labels-flag" analyze --issue 79 --title '[Feature]: Auto-triage' \
  --body-file "$TMP/feature.md" --labels --dry-run
if [ "$RC" -eq 2 ] && contains "$OUTPUT" "--labels needs a value"; then
  pass "--labels rejects a flag as its value"
else
  fail "--labels consumed a flag as its value (rc=$RC): $OUTPUT"
fi

cat > "$TMP/bug-missing.md" <<'EOF'
### Description

Switching tabs leaves stale output.

### Steps to reproduce

### Expected behavior

The new tab renders.

### Actual behavior

The previous tab's output stays on screen.

### Area

Tabs / PTY

### Operating system

Linux

### Host terminal emulator

Ghostty 1.2.0

### repterm version or commit

a1b2c3d
EOF

run_triage "bug-missing" analyze --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "kind=bug" \
  && contains "$OUTPUT" "area=area:tabs" \
  && contains "$OUTPUT" "needs_info=1" \
  && contains "$OUTPUT" "Steps to reproduce" \
  && contains "$OUTPUT" "priority=P2"; then
  pass "flags an empty required bug field as needs-info"
else
  fail "flags an empty required bug field as needs-info (rc=$RC): $OUTPUT"
fi

cat > "$TMP/area-wrong.md" <<'EOF'
### Description

Copying text with OSC 52 fails in the clipboard.

### Steps to reproduce

1. Select text.

### Expected behavior

The clipboard receives the text.

### Actual behavior

Nothing is copied.

### Area

Git / GitHub status bar

### Operating system

Linux

### Host terminal emulator

Ghostty 1.2.0

### repterm version or commit

a1b2c3d
EOF

run_triage "area-wrong" analyze --issue 85 --title '[Bug]: clipboard OSC 52 copy fails' \
  --body-file "$TMP/area-wrong.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "area=area:clipboard"; then
  pass "title/body keywords correct a conflicting Area dropdown"
else
  fail "title/body keywords correct a conflicting Area dropdown (rc=$RC): $OUTPUT"
fi

run_triage "mismatch" analyze --issue 81 --title '[Bug]: add a new shortcut' \
  --body-file "$TMP/feature.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "kind=bug" \
  && contains "$OUTPUT" "template_mismatch=1" \
  && contains "$OUTPUT" "needs_info=1"; then
  pass "detects a title/body template mismatch"
else
  fail "detects a title/body template mismatch (rc=$RC): $OUTPUT"
fi

cat > "$TMP/area-token.md" <<'EOF'
### Description

The digit register overflows.
EOF

run_triage "area-token" analyze --issue 84 --title '[Bug]: digit register overflow' \
  --body-file "$TMP/area-token.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "area=area:other" \
  && ! contains "$OUTPUT" "area=area:git"; then
  pass "area matching uses whole tokens instead of substrings"
else
  fail "area matching uses whole tokens instead of substrings (rc=$RC): $OUTPUT"
fi

cat > "$TMP/area-false-positive.md" <<'EOF'
### Description

See https://github.com/arepresas/repterm/issues/79 for context.
Run `cargo run` to reproduce the stale tab output.

### Steps to reproduce

1. Run `cargo run`.

### Expected behavior

Tabs refresh.

### Actual behavior

Stale output.

### Area

Tabs / PTY

### Operating system

Linux

### Host terminal emulator

Ghostty 1.2.0

### repterm version or commit

a1b2c3d

### Shell

zsh 5.9
EOF

run_triage "area-false-positive" analyze --issue 86 --title '[Bug]: stale tab output' \
  --body-file "$TMP/area-false-positive.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "area=area:tabs"; then
  pass "body URLs and shell sections do not override a correct Area"
else
  fail "body URLs and shell sections do not override a correct Area (rc=$RC): $OUTPUT"
fi

cat > "$TMP/candidates.json" <<'EOF'
[
  {
    "number": 42,
    "title": "Auto-triage area duplicates needs info",
    "body": "### Problem / motivation\n\nIssue intake is manual.\n\n### Proposed solution\n\nAdd an agent-triage helper.\n\n### Area\n\nBuild / install\n\n### Success criteria\n\n- [ ] Every new issue gets an area label\n",
    "url": "https://example.test/issues/42",
    "state": "open"
  },
  {
    "number": 43,
    "title": "Unrelated renderer bug",
    "body": "The tab renderer draws a wrong cursor in a nested shell.",
    "url": "https://example.test/issues/43",
    "state": "open"
  }
]
EOF

run_triage "duplicate" analyze --issue 79 --title '[Feature]: Auto-triage area duplicates needs info' \
  --body-file "$TMP/feature.md" --candidates "$TMP/candidates.json"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "duplicate=#42" \
  && ! contains "$OUTPUT" "duplicate=#43"; then
  pass "links the strongest duplicate candidate without false positives"
else
  fail "links the strongest duplicate candidate without false positives (rc=$RC): $OUTPUT"
fi

cat > "$TMP/security.md" <<'EOF'
### Description

cargo audit reports RUSTSEC-2023-0071 in the rsa crate.

Package: rsa
Version: 0.9.2
Patched versions: >= 0.9.4
Severity: high
EOF

run_triage "security" analyze --issue 82 --title '[Bug]: RUSTSEC-2023-0071 in rsa' \
  --body-file "$TMP/security.md"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "security=1" \
  && contains "$OUTPUT" "advisory=RUSTSEC-2023-0071" \
  && contains "$OUTPUT" "crate=rsa" \
  && contains "$OUTPUT" "affected=0.9.2" \
  && contains "$OUTPUT" "patched=0.9.4" \
  && contains "$OUTPUT" "hint=cargo update -p rsa --precise 0.9.4" \
  && contains "$OUTPUT" "priority=P0"; then
  pass "extracts RUSTSEC details and the cargo update hint"
else
  fail "extracts RUSTSEC details and the cargo update hint (rc=$RC): $OUTPUT"
fi

cat > "$TMP/audit.md" <<'EOF'
Scheduled `cargo audit` failed.

Run: https://github.com/owner/repo/actions/runs/123456
EOF

run_triage "audit" analyze --issue 86 --title 'Dependency audit failed' \
  --body-file "$TMP/audit.md" --labels security
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "security=1" \
  && contains "$OUTPUT" "advisory=security label (RUSTSEC id absent from body)" \
  && contains "$OUTPUT" "severity=unknown" \
  && contains "$OUTPUT" "priority=P0"; then
  pass "treats an audit issue with the security label as a security report"
else
  fail "treats an audit issue with the security label as a security report (rc=$RC): $OUTPUT"
fi

run_triage "prompt" prompt --issue 79 --title '[Feature]: Auto-triage' \
  --body-file "$TMP/feature.md" --candidates "$TMP/candidates.json"
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "Issue #79: [Feature]: Auto-triage" \
  && contains "$OUTPUT" "Issue intake is manual" \
  && contains "$OUTPUT" "Do not close or reopen an issue" \
  && ! contains "$OUTPUT" "{{BODY}}"; then
  pass "renders the issue and safety rules into the agent prompt"
else
  fail "renders the issue and safety rules into the agent prompt (rc=$RC): $OUTPUT"
fi

sed -n '/^agent_config() {/,/^}/p' "$TRIAGE" > "$TMP/agent-config.sh"
AGENT_CONFIG="$(MODEL="opencode-go/test" bash -c 'source "$1"; agent_config 84' _ "$TMP/agent-config.sh")"
if jq -e '
  (.permissions | any(.action == "read" and .resource == ".env*" and .effect == "deny")) and
  (.permissions | any(.action == "read" and .resource == "*.env*" and .effect == "deny")) and
  (.permissions | any(.action == "glob" and .resource == "*" and .effect == "deny")) and
  ([.permissions[] | select(.action == "glob" and .effect == "allow")] | length == 0) and
  (.permissions | any(.action == "grep" and .resource == "*" and .effect == "deny"))
' >/dev/null <<<"$AGENT_CONFIG"; then
  pass "the triage agent cannot read or enumerate env files"
else
  fail "the triage agent has ineffective env-file controls: $AGENT_CONFIG"
fi

sed -n '/^redact_stream() {/,/^}/p' "$TRIAGE" > "$TMP/redact.sh"
REDACTED="$(printf 'token %s\npassword=hunter2\n' "$TRIAGE_TEST_TOKEN" \
  | bash -c 'source "$1"; redact_stream' _ "$TMP/redact.sh")"
if contains "$REDACTED" "[REDACTED]" \
  && ! contains "$REDACTED" "$TRIAGE_TEST_TOKEN" \
  && ! contains "$REDACTED" "hunter2"; then
  pass "redacts credentials before publishing agent notes"
else
  fail "does not redact credentials from agent notes: $REDACTED"
fi

sed -n '/^redact_stream() {/,/^}/p' "$ROOT/scripts/repro/repro.sh" > "$TMP/repro-redact.sh"
if [ -s "$TMP/repro-redact.sh" ] && cmp -s "$TMP/redact.sh" "$TMP/repro-redact.sh"; then
  pass "triage keeps the repro credential patterns in sync"
else
  fail "triage redaction drifted from scripts/repro/repro.sh"
fi

run_triage "dry-run" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md" --dry-run
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "## Agent triage" \
  && contains "$OUTPUT" "Labels: agent:triaged,area:tabs,needs-info" \
  && contains "$OUTPUT" "Status: Backlog" \
  && ! contains "$OUTPUT" "Status: Todo" \
  && [ ! -s "$GH_LOG" ]; then
  pass "the dry-run gate never writes and never sets Todo"
else
  fail "the dry-run gate never writes and never sets Todo (rc=$RC): $OUTPUT"
fi

GH_STATUS="Todo"
GH_LABEL_MODE="ok"
GH_STATUS_MODE="ok"
GH_COMMENT_MODE="ok"
run_triage "publish" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=agent:triaged" \
  && logged "labels[]=area:tabs" \
  && logged "labels[]=needs-info" \
  && logged "status=Backlog" \
  && logged "comments" \
  && ! logged "status=Todo" \
  && ! logged "state=closed" \
  && ! logged "labels/duplicate" \
  && ! logged "labels/security" \
  && contains "$(cat "$GH_COMMENT_OUT")" "### Needs info" \
  && contains "$(cat "$GH_COMMENT_OUT")" "Steps to reproduce"; then
  pass "publish applies intake labels, parks in Backlog, and posts one comment"
else
  fail "publish applies intake labels, parks in Backlog, and posts one comment (rc=$RC): $OUTPUT"
fi

PATCH_LINE="$(grep -n -- 'status=Backlog' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
COMMENT_LINE="$(grep -n 'comments' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
if [ -n "$PATCH_LINE" ] && [ -n "$COMMENT_LINE" ] \
  && [ "$PATCH_LINE" -lt "$COMMENT_LINE" ]; then
  pass "publish updates the status before posting the comment"
else
  fail "publish updates the status before posting the comment (patch=${PATCH_LINE:-none} comment=${COMMENT_LINE:-none})"
fi

GH_STATUS="Backlog"
GH_LABEL_MODE="ok"
GH_STATUS_MODE="ok"
GH_COMMENT_MODE="ok"
run_triage "publish-already-backlog" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=needs-info" \
  && ! logged "status=Backlog" \
  && logged "comments"; then
  pass "publish treats an issue already in Backlog as parked and skips the status PATCH"
else
  fail "publish does not skip the status PATCH for an issue already in Backlog (rc=$RC): $OUTPUT"
fi

GH_LABEL_MODE="fail"
GH_STATUS="Todo"
run_triage "label-fail" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
if [ "$RC" -ne 0 ] \
  && ! logged "status=Backlog" \
  && ! logged "comments"; then
  pass "a failed label write stops before the status update and comment"
else
  fail "a failed label write stops before the status update and comment (rc=$RC): $OUTPUT"
fi

GH_LABEL_MODE="ok"
GH_STATUS_MODE="fail"
GH_STATUS="Todo"
run_triage "status-fail" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
if [ "$RC" -ne 0 ] \
  && logged "labels[]=needs-info" \
  && ! logged "comments"; then
  pass "a failed status update stops before the comment"
else
  fail "a failed status update stops before the comment (rc=$RC): $OUTPUT"
fi

GH_STATUS_MODE="ok"
GH_LOCK_MODE="fail"
GH_STATUS="Todo"
run_triage "lock-fail" publish --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md"
GH_LOCK_MODE="ok"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=needs-info" \
  && ! logged "status=Backlog" \
  && logged "comments"; then
  pass "an unavailable agent lock leaves the status unchanged"
else
  fail "an unavailable agent lock still changes the status (rc=$RC): $OUTPUT"
fi

cat > "$TMP/issue.json" <<'EOF'
{
  "number": 83,
  "title": "[Feature]: Add a tab badge",
  "body": "### Problem / motivation\n\nI cannot see progress.\n\n### Proposed solution\n\nShow a badge.\n\n### Area\n\nTabs / PTY\n\n### Success criteria\n\n- [ ] Badge is visible\n",
  "labels": [{"name": "enhancement"}],
  "state": "open"
}
EOF

GH_ISSUE_FILE="$TMP/issue.json"
GH_SEARCH_FILE="$TMP/candidates.json"
GH_LABEL_MODE="ok"
GH_STATUS_MODE="ok"
GH_COMMENT_MODE="ok"
GH_STATUS="Todo"
TRIAGE_SKIP_DUPLICATES="0"
run_triage "run" run --issue 83 --skip-agent
unset GH_ISSUE_FILE GH_SEARCH_FILE
if [ "$RC" -eq 0 ] \
  && logged "labels[]=agent:triaged" \
  && logged "labels[]=area:tabs" \
  && ! logged "labels[]=needs-info" \
  && ! logged "status=Todo" \
  && ! logged "state=closed" \
  && logged "comments" \
  && contains "$(cat "$GH_COMMENT_OUT")" "Kind: \`feature\`" \
  && contains "$(cat "$GITHUB_STEP_SUMMARY")" "### agent-triage" \
  && contains "$(cat "$GITHUB_STEP_SUMMARY")" "Duplicate candidates: 2"; then
  pass "run fetches the issue, classifies it, and never closes or queues it"
else
  fail "run fetches the issue, classifies it, and never closes or queues it (rc=$RC): $OUTPUT"
fi

# The lock must be claimed before the issue fetch, label writes, and agent
# call, and must stay held until the comment lands. A concurrent
# issues.opened claim then cannot take a Todo issue during the intake window.
GH_LABEL_MODE="ok"
GH_STATUS_MODE="ok"
GH_COMMENT_MODE="ok"
GH_LOCK_MODE="ok"
GH_STATUS="Todo"
TRIAGE_SKIP_DUPLICATES="1"
run_triage "run-lock" run --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md" --skip-agent
GATE_LOCK_LINE="$(grep -n 'ref=refs/agent-locks/issue-80' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
GATE_LABEL_LINE="$(grep -n 'labels\[\]=agent:triaged' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
GATE_STATUS_LINE="$(grep -n 'status=Backlog' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
GATE_COMMENT_LINE="$(grep -n 'comments' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
GATE_RELEASE_LINE="$(grep -n -- '-X DELETE.*agent-locks' "$GH_LOG" | head -n 1 | cut -d: -f1 || true)"
if [ "$RC" -eq 0 ] \
  && [ -n "$GATE_LOCK_LINE" ] && [ -n "$GATE_LABEL_LINE" ] \
  && [ -n "$GATE_STATUS_LINE" ] && [ -n "$GATE_COMMENT_LINE" ] \
  && [ -n "$GATE_RELEASE_LINE" ] \
  && [ "$GATE_LOCK_LINE" -lt "$GATE_LABEL_LINE" ] \
  && [ "$GATE_LABEL_LINE" -lt "$GATE_STATUS_LINE" ] \
  && [ "$GATE_STATUS_LINE" -lt "$GATE_COMMENT_LINE" ] \
  && [ "$GATE_COMMENT_LINE" -lt "$GATE_RELEASE_LINE" ]; then
  pass "run claims the agent lock before the gate writes and holds it through the comment"
else
  fail "run does not hold the agent lock across the gate writes (rc=$RC lock=${GATE_LOCK_LINE:-none} label=${GATE_LABEL_LINE:-none} status=${GATE_STATUS_LINE:-none} comment=${GATE_COMMENT_LINE:-none} release=${GATE_RELEASE_LINE:-none}): $OUTPUT"
fi

GH_LOCK_MODE="fail"
GH_STATUS="Todo"
run_triage "run-lock-busy" run --issue 80 --title '[Bug]: stale tab output' \
  --body-file "$TMP/bug-missing.md" --skip-agent
GH_LOCK_MODE="ok"
if [ "$RC" -eq 0 ] \
  && logged "labels[]=needs-info" \
  && ! logged "status=Backlog" \
  && logged "comments"; then
  pass "run leaves the status alone when a concurrent claim already holds the lock"
else
  fail "run changes the status when a concurrent claim holds the lock (rc=$RC): $OUTPUT"
fi

GH_ISSUE_FILE="$TMP/issue.json"
GH_SEARCH_MODE="fail"
TRIAGE_SKIP_DUPLICATES="0"
run_triage "search-fail" run --issue 83 --skip-agent
unset GH_ISSUE_FILE
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "duplicate search failed" \
  && logged "comments"; then
  pass "a failed duplicate search does not block triage"
else
  fail "a failed duplicate search does not block triage (rc=$RC): $OUTPUT"
fi

GH_ISSUE_FILE="$TMP/issue.json"
TRIAGE_SKIP_DUPLICATES="1"
run_triage "title-override" run --issue 83 \
  --title '[Bug]: custom triage title' --skip-agent --dry-run
unset GH_ISSUE_FILE
if [ "$RC" -eq 0 ] \
  && contains "$OUTPUT" "Kind: \`bug\`" \
  && contains "$OUTPUT" "Template mismatch"; then
  pass "run keeps an explicit --title when it fetches the issue body"
else
  fail "run overwrote the explicit --title during the body fetch (rc=$RC): $OUTPUT"
fi

GH_ISSUE_FILE="$TMP/issue.json"
TRIAGE_SKIP_DUPLICATES="1"
GH_TOKEN="supersecret-token"
OPENCODE_LOG="$TMP/opencode.log"
: > "$OPENCODE_LOG"
run_triage "agent" run --issue 83 --dry-run
unset GH_TOKEN OPENCODE_LOG GH_ISSUE_FILE
if [ "$RC" -eq 0 ] \
  && contains "$(cat "$TMP/opencode.log")" "GH_TOKEN=unset" \
  && contains "$(cat "$TMP/opencode.log")" "DISABLE_PROJECT_CONFIG=1" \
  && contains "$OUTPUT" "Agent notes" \
  && contains "$OUTPUT" "[REDACTED]" \
  && ! contains "$OUTPUT" "$TRIAGE_TEST_TOKEN" \
  && [ "${#OUTPUT}" -lt 20000 ]; then
  pass "run invokes the agent with a scrubbed environment and publishes redacted notes"
else
  fail "run does not safely capture the agent output (rc=$RC): $OUTPUT"
fi

GH_ISSUE_FILE="$TMP/issue.json"
TRIAGE_SKIP_DUPLICATES="1"
OPENCODE_LOG="$TMP/opencode-timeout.log"
OPENCODE_SLEEP="1"
TRIAGE_AGENT_TIMEOUT="1"
run_triage "agent-timeout" run --issue 83 --dry-run
unset OPENCODE_LOG OPENCODE_SLEEP TRIAGE_AGENT_TIMEOUT GH_ISSUE_FILE
if [ "$RC" -eq 0 ] && contains "$OUTPUT" "triage agent exited 124"; then
  pass "a timed-out agent falls back to the deterministic triage decision"
else
  fail "a timed-out agent does not fall back cleanly (rc=$RC): $OUTPUT"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All triage helper tests passed."
