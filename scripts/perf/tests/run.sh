#!/usr/bin/env bash
# shellcheck disable=SC2016
# Exercise the perf helper without building the GUI or touching the network.
command -v jq >/dev/null 2>&1 || { echo "jq not installed; skipping perf helper tests"; exit 0; }
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../../.." && pwd)"
PERF="$ROOT/scripts/perf/perf.sh"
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
  if shellcheck -x "$ROOT"/scripts/perf/*.sh "$ROOT"/scripts/perf/tests/*.sh; then
    pass "shellcheck"
  else
    fail "shellcheck"
  fi
else
  echo "shellcheck not installed; skipping lint"
fi

# 20 MiB / 100 s / 300 ms baseline. Values are deliberately small integers so
# the threshold cases below stay readable.
cat > "$TMP/base.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 100,
  "startup_ms": 300,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/jitter.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 22020096,
  "build_seconds": 105,
  "startup_ms": 315,
  "memory_kb": 104000,
  "frame_ms": 10.2,
  "loc": 10100,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/advisory.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 24117248,
  "build_seconds": 118,
  "startup_ms": 340,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/hard.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 26214400,
  "build_seconds": 100,
  "startup_ms": 300,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/startup-hard.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 100,
  "startup_ms": 710,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

# Startup grows by 110 ms (+5.5%) on a 2 s baseline: below the 10% label
# threshold but over the 100 ms hard-fail delta, so the label must still apply.
cat > "$TMP/slow-base.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 100,
  "startup_ms": 2000,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/slow-hard.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 100,
  "startup_ms": 2110,
  "memory_kb": 102400,
  "frame_ms": 10,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

cat > "$TMP/budget.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 27262976,
  "build_seconds": 100,
  "startup_ms": 900,
  "memory_kb": 102400,
  "frame_ms": 20,
  "loc": 10000,
  "vendor_bytes": 10485760
}
EOF

if "$PERF" compare --base "$TMP/base.json" --current "$TMP/jitter.json" > "$TMP/jitter.md"; then
  if contains "$(cat "$TMP/jitter.md")" "No regression" \
    && contains "$(cat "$TMP/jitter.md")" "Gate: pass"; then
    pass "sub-10% jitter stays advisory"
  else
    fail "sub-10% jitter stays advisory"
  fi
else
  fail "sub-10% jitter must exit zero"
fi

cat > "$TMP/tiny-base.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 10,
  "startup_ms": 10
}
EOF
cat > "$TMP/tiny-current.json" <<'EOF'
{
  "schema": 1,
  "binary_bytes": 20971520,
  "build_seconds": 13,
  "startup_ms": 13
}
EOF
if "$PERF" compare --base "$TMP/tiny-base.json" --current "$TMP/tiny-current.json" > "$TMP/tiny.md"; then
  pass "small build and startup samples do not trip the percentage hard gate"
else
  fail "small build and startup samples do not trip the percentage hard gate"
fi

if "$PERF" compare --base "$TMP/base.json" --current "$TMP/advisory.json" > "$TMP/advisory.md"; then
  if contains "$(cat "$TMP/advisory.md")" "Size +3.0MB (+15.0%)" \
    && contains "$(cat "$TMP/advisory.md")" 'Regression: `perf:regression`' \
    && contains "$(cat "$TMP/advisory.md")" "Gate: pass"; then
    pass "10-20% growth is labeled but does not fail"
  else
    fail "10-20% growth is labeled but does not fail"
  fi
else
  fail "10-20% growth must not exit non-zero"
fi

set +e
"$PERF" compare --base "$TMP/base.json" --current "$TMP/hard.json" > "$TMP/hard.md"
RC=$?
set -e
if [ "$RC" -eq 1 ] \
  && contains "$(cat "$TMP/hard.md")" "Gate: **FAIL**" \
  && contains "$(cat "$TMP/hard.md")" 'Regression: `perf:regression`'; then
  pass ">20% growth fails the hard gate after reporting"
else
  fail ">20% growth fails the hard gate after reporting (rc=$RC)"
fi

set +e
"$PERF" compare --base "$TMP/base.json" --current "$TMP/startup-hard.json" > "$TMP/startup-hard.md"
RC=$?
set -e
if [ "$RC" -eq 1 ] && contains "$(cat "$TMP/startup-hard.md")" "Gate: **FAIL**"; then
  pass "startup delta over 100 ms fails the hard gate"
else
  fail "startup delta over 100 ms fails the hard gate (rc=$RC)"
fi

if "$PERF" publish --pr 83 --base "$TMP/slow-base.json" --current "$TMP/slow-hard.json" --dry-run > "$TMP/slow-hard.md" \
  && contains "$(cat "$TMP/slow-hard.md")" "Label: perf:regression" \
  && contains "$(cat "$TMP/slow-hard.md")" 'Regression: `perf:regression`' \
  && contains "$(cat "$TMP/slow-hard.md")" "Gate: fail"; then
  pass "hard startup delta labels below the 10% advisory threshold"
else
  fail "hard startup delta labels below the 10% advisory threshold"
fi

if "$PERF" compare --base "$TMP/budget.json" --current "$TMP/budget.json" > "$TMP/budget.md" \
  && contains "$(cat "$TMP/budget.md")" "Budget warnings:" \
  && contains "$(cat "$TMP/budget.md")" "> 25 MB" \
  && contains "$(cat "$TMP/budget.md")" "> 800 ms" \
  && contains "$(cat "$TMP/budget.md")" "> 16.7 ms"; then
  pass "reports budget overruns without a hard failure"
else
  fail "reports budget overruns without a hard failure"
fi

: > "$TMP/empty.json"
printf '{"binary_bytes": }\n' > "$TMP/malformed.json"
set +e
"$PERF" compare --base "$TMP/empty.json" --current "$TMP/base.json" > "$TMP/empty.md" 2>&1
RC_EMPTY=$?
"$PERF" compare --base "$TMP/malformed.json" --current "$TMP/base.json" > "$TMP/malformed.md" 2>&1
RC_MALFORMED=$?
set -e
if [ "$RC_EMPTY" -eq 2 ] && [ "$RC_MALFORMED" -eq 2 ] \
  && contains "$(cat "$TMP/empty.md")" "must be JSON objects"; then
  pass "rejects empty and malformed perf JSON"
else
  fail "rejects empty and malformed perf JSON (rc=$RC_EMPTY/$RC_MALFORMED)"
fi

printf '{}\n{}\n' > "$TMP/two.json"
: > "$TMP/empty-base.json"
set +e
"$PERF" compare --base "$TMP/empty-base.json" --current "$TMP/two.json" > "$TMP/pair.md" 2>&1
RC_PAIR=$?
set -e
if [ "$RC_PAIR" -eq 2 ] && contains "$(cat "$TMP/pair.md")" "must be JSON objects"; then
  pass "rejects a slurped pair that is not two single objects"
else
  fail "rejects a slurped pair that is not two single objects (rc=$RC_PAIR)"
fi

cat > "$TMP/bloat.txt" <<'EOF'
 File  .text Size Crate
 2.3%  10.1% 1.2MiB repterm
 1.5%   5.2% 0.8MiB egui
 1.0%   3.1% 0.5MiB wgpu
 0.8%   2.0% 0.3MiB alacritty_terminal
 0.5%   1.4% 0.2MiB regex
 0.4%   1.0% 0.1MiB serde
EOF
"$PERF" bloat --input "$TMP/bloat.txt" --top 5 > "$TMP/bloat.md"
if contains "$(cat "$TMP/bloat.md")" "### Bloat (top 5)" \
  && contains "$(cat "$TMP/bloat.md")" "repterm" \
  && contains "$(cat "$TMP/bloat.md")" "regex" \
  && ! contains "$(cat "$TMP/bloat.md")" "serde"; then
  pass "keeps the top five bloat lines"
else
  fail "keeps the top five bloat lines"
fi

printf '#!/usr/bin/env bash\nexit 0\n' > "$TMP/repterm"
chmod +x "$TMP/repterm"
BINARY_BYTES="$(wc -c < "$TMP/repterm" | tr -d ' ')"
if "$PERF" measure \
  --output "$TMP/perf.json" \
  --binary "$TMP/repterm" \
  --skip-build \
  --build-seconds 18 \
  --startup-ms 40 \
  --memory-kb 102400 \
  --frame-ms 12.5 \
  --loc 12000 \
  --commit abc123 \
  --ref main > "$TMP/measure.out" \
  && jq -e --argjson bytes "$BINARY_BYTES" '
    .binary_bytes == $bytes
    and .build_seconds == 18
    and .startup_ms == 40
    and .memory_kb == 102400
    and .frame_ms == 12.5
    and .loc == 12000
    and .commit == "abc123"
    and .ref == "main"
    and .profile == "release"
  ' "$TMP/perf.json" >/dev/null; then
  pass "measure records size, build, startup and optional metrics"
else
  fail "measure records size, build, startup and optional metrics"
fi

if "$PERF" trend --input "$TMP/perf.json" --output "$TMP/benchmark.json" \
  && jq -e 'length == 7 and (map(.name) | index("binary_bytes") != null)' \
    "$TMP/benchmark.json" >/dev/null; then
  pass "renders benchmark-action trend input"
else
  fail "renders benchmark-action trend input"
fi

if "$PERF" prompt --base "$TMP/base.json" --current "$TMP/advisory.json" > "$TMP/prompt.md" \
  && contains "$(cat "$TMP/prompt.md")" "Agent Performance Triage" \
  && contains "$(cat "$TMP/prompt.md")" "Size +3.0MB (+15.0%)" \
  && contains "$(cat "$TMP/prompt.md")" "cargo bloat --release -n 5" \
  && ! contains "$(cat "$TMP/prompt.md")" "{{"; then
  pass "renders the read-only culprit prompt"
else
  fail "renders the read-only culprit prompt"
fi

if "$PERF" publish --pr 83 --base "$TMP/base.json" --current "$TMP/advisory.json" --dry-run > "$TMP/publish.md" \
  && contains "$(cat "$TMP/publish.md")" "Label: perf:regression" \
  && contains "$(cat "$TMP/publish.md")" "Gate: pass"; then
  pass "dry-run publish labels advisory regressions"
else
  fail "dry-run publish labels advisory regressions"
fi

if "$PERF" publish --pr 83 --base "$TMP/base.json" --current "$TMP/hard.json" --dry-run > "$TMP/publish-hard.md" \
  && contains "$(cat "$TMP/publish-hard.md")" "Gate: fail"; then
  pass "dry-run publish shows the hard gate"
else
  fail "dry-run publish shows the hard gate"
fi

# Stub gh so the non-dry-run publish path is exercised without network access.
cat > "$TMP/gh" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$*" >> "${GH_LOG:?}"
for arg in "$@"; do
  case "$arg" in
    body=@*) cat "${arg#body=@}" >> "${GH_LOG}.body" ;;
  esac
done
exit 0
EOF
chmod +x "$TMP/gh"

: > "$TMP/gh.log"
: > "$TMP/gh.log.body"
if GH_LOG="$TMP/gh.log" PATH="$TMP:$PATH" "$PERF" publish --repo arepresas/repterm --pr 83 \
  --base "$TMP/base.json" --current "$TMP/advisory.json" > "$TMP/publish-live.md" 2>&1 \
  && grep -Fq 'repos/arepresas/repterm/issues/83/comments' "$TMP/gh.log" \
  && grep -Fq -- '-X POST' "$TMP/gh.log" \
  && grep -Fq 'labels[]=perf:regression' "$TMP/gh.log" \
  && grep -Fq '## Performance report' "$TMP/gh.log.body" \
  && grep -Fq 'perf:regression' "$TMP/gh.log.body"; then
  pass "publish posts the comment and adds the regression label"
else
  fail "publish posts the comment and adds the regression label"
fi

: > "$TMP/gh.log"
if GH_LOG="$TMP/gh.log" PATH="$TMP:$PATH" "$PERF" publish --repo arepresas/repterm --pr 83 \
  --base "$TMP/base.json" --current "$TMP/jitter.json" > "$TMP/publish-jitter.md" 2>&1 \
  && grep -Fq 'repos/arepresas/repterm/issues/83/labels/perf%3Aregression' "$TMP/gh.log" \
  && grep -Fq -- '-X DELETE' "$TMP/gh.log"; then
  pass "publish removes the regression label when under threshold"
else
  fail "publish removes the regression label when under threshold"
fi

: > "$TMP/gh.log"
set +e
GH_LOG="$TMP/gh.log" PATH="$TMP:$PATH" "$PERF" publish --repo arepresas/repterm --pr 83 \
  --base "$TMP/base.json" --current "$TMP/hard.json" > "$TMP/publish-hard-live.md" 2>&1
RC=$?
set -e
if [ "$RC" -eq 1 ] \
  && grep -Fq 'repos/arepresas/repterm/issues/83/comments' "$TMP/gh.log" \
  && grep -Fq -- '-X POST' "$TMP/gh.log"; then
  pass "publish reports and exits non-zero on a hard regression"
else
  fail "publish reports and exits non-zero on a hard regression (rc=$RC)"
fi

if [ "$FAIL" -ne 0 ]; then
  exit 1
fi

echo "All perf helper tests passed."
