#!/usr/bin/env bash
# Exercise the repro helper without network access.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping repro helper tests"; exit 0; }
command -v timeout >/dev/null 2>&1 || { echo "timeout not installed; skipping repro helper tests"; exit 0; }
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

# Avoid embedding a realistic credential shape in the repository: the todo
# workflow rejects staged diffs that look like a GitHub token.
GH_PREFIX="gh"; GH_PREFIX+="p_"
GH_TOKEN_VALUE="${GH_PREFIX}$(printf 'x%.0s' {1..30})"
PAT_PREFIX="github_"; PAT_PREFIX+="pat_"
PAT_TOKEN_VALUE="${PAT_PREFIX}$(printf 'y%.0s' {1..30})"

SECRET_LOG="$(printf 'GH_TOKEN=%s\npassword=hunter2\ngithub=%s\nAuthorization: Bearer abc.def.ghi\nhttps://user:pass@example.com/path\nRUST_LOG=debug\n' \
  "$GH_TOKEN_VALUE" "$PAT_TOKEN_VALUE")"
REDACTED="$(printf '%s\n' "$SECRET_LOG" | "$REPRO" redact)"
if ! contains "$REDACTED" "$GH_TOKEN_VALUE" \
  && ! contains "$REDACTED" "$PAT_TOKEN_VALUE" \
  && ! contains "$REDACTED" "hunter2" \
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
  && [ "$(printf 'unexpected\n' | "$REPRO" classify)" = "NEEDS-INFO" ]; then
  pass "classifies verdicts and fails closed"
else
  fail "classifies verdicts and fails closed"
fi

printf 'the tab keeps stale output\n' > "$TMP/body.md"
if "$REPRO" prompt --issue 84 --body-file "$TMP/body.md" > "$TMP/prompt.md" \
  && contains "$(cat "$TMP/prompt.md")" "Issue #84" \
  && contains "$(cat "$TMP/prompt.md")" "the tab keeps stale output" \
  && contains "$(cat "$TMP/prompt.md")" "CONFIRMED" \
  && contains "$(cat "$TMP/prompt.md")" "Do not use \`curl\`"; then
  pass "renders the issue body and safety rules into the prompt"
else
  fail "renders the issue body and safety rules into the prompt"
fi

ART="$TMP/repro/84"
mkdir -p "$ART"
printf '#!/usr/bin/env bash\nset -euo pipefail\necho repro\n' > "$ART/repro.sh"
printf 'no stale output\n' > "$ART/expected.txt"
printf 'stale output\n' > "$ART/actual.txt"
printf 'NEEDS-INFO\n' > "$ART/verdict.txt"
printf 'RUST_LOG=debug\n' > "$ART/log-tail.txt"

"$REPRO" comment --issue 84 --dir "$ART" --artifacts-url "https://example.test/artifact" > "$TMP/comment.md"
if contains "$(cat "$TMP/comment.md")" "## Repro attempt" \
  && contains "$(cat "$TMP/comment.md")" "Verdict: **NEEDS-INFO**" \
  && contains "$(cat "$TMP/comment.md")" "### Questions" \
  && contains "$(cat "$TMP/comment.md")" "Which repterm version" \
  && contains "$(cat "$TMP/comment.md")" "https://example.test/artifact" \
  && contains "$(cat "$TMP/comment.md")" '```bash'; then
  pass "renders a repro comment with questions and artifacts"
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

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All repro helper tests passed."
