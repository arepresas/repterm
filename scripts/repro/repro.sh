#!/usr/bin/env bash
# Build, run, and publish a minimal reproduction for a bug issue.
#
# A maintainer-owned workflow calls `repro.sh run --issue N` on `bug` issues
# that are in Todo. The helper keeps the agent read-only (it may only write
# under repro/N/), captures a bounded RUST_LOG=debug slice, redacts credentials,
# posts a Repro attempt comment, and moves only CONFIRMED issues to Todo.
#
# Low-level commands are available for tests and for wiring a workflow in
# pieces: prompt, collect, redact, classify, comment, and publish.
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"
REPO="${GITHUB_REPOSITORY:-}"
API_VERSION="2026-03-10"
MODEL="${MODEL_SELECTOR:-opencode-go/deepseek-v4.1-flash}"
TIMEOUT_SECONDS=600
PROMPT_TEMPLATE="${SCRIPT_DIR}/repro-prompt.md"
# The repro script is untrusted. Without bubblewrap there is no filesystem
# isolation, so collection fails closed unless the caller opts in explicitly.
ALLOW_UNSAFE=0

usage() {
  cat <<'EOF'
Usage:
  scripts/repro/repro.sh run     --issue N [--body-file FILE] [--dir DIR]
                                  [--skip-agent] [--dry-run] [--allow-unsafe]
                                  [--artifacts-url URL] [--timeout S]
  scripts/repro/repro.sh prompt  --issue N [--body-file FILE] [--output FILE]
  scripts/repro/repro.sh collect --issue N [--script PATH] [--dir DIR]
                                  [--timeout S] [--allow-unsafe]
  scripts/repro/repro.sh redact  [--input FILE] [--output FILE]
  scripts/repro/repro.sh classify [--input FILE]
  scripts/repro/repro.sh comment --issue N [--verdict V] [--dir DIR]
                                  [--artifacts-url URL] [--output FILE]
  scripts/repro/repro.sh publish --issue N [--verdict V] [--dir DIR]
                                  [--artifacts-url URL] [--dry-run]

Environment:
  GITHUB_REPOSITORY   Owner/repo used for gh calls (required for run/publish
                      unless a body file/dry run makes it unnecessary).
  GH_TOKEN            Token used by trusted gh calls, never passed to opencode.
  MODEL_SELECTOR      OpenCode model selector (default: opencode-go/deepseek-v4.1-flash).
  RUST_LOG            Log level used by repro.sh (default: debug).
  REPRO_MAX_LOG_BYTES Maximum captured log size in bytes (default: 1048576).
  REPRO_MAX_ARTIFACT_BYTES
                      Maximum total artifact size in bytes (default: 10485760).
  REPRO_MAX_SANDBOX_BYTES
                      Maximum sandbox size in bytes (default: 1073741824).
  REPRO_MAX_TMP_BYTES Maximum sandbox /tmp size in bytes (default: 67108864).

Verdicts:
  CONFIRMED           Move the issue to Todo for agent-todo.
  NEEDS-INFO          Keep the issue in needs-info and ask specific questions.
  DUPLICATE           Keep the issue in needs-info and link the existing issue.

Artifacts stay in repro/<issue>/. The workflow should upload that directory as
an artifact; this helper never commits, pushes, or opens a pull request.
The repro script runs in a throwaway checkout under bubblewrap, which hides
the helper environment and mounts the checkout read-only. Collection refuses to
run without bubblewrap (and always refuses when credentials are set);
--allow-unsafe opts into an unsandboxed local run with a loud warning and must
never be used where a token is present.
EOF
}

die() {
  echo "repro: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

gh_api() {
  gh api -H "X-GitHub-Api-Version: ${API_VERSION}" "$@"
}

require_issue() {
  [[ "${1:-}" =~ ^[0-9]+$ ]] || die "--issue must be numeric"
}

# The repro script is untrusted. Unsharing the PID namespace hides the helper's
# /proc entries (where `env -u` is no protection) and unsharing the network
# namespace blocks exfiltration.
has_credentials() {
  local name
  for name in GH_TOKEN GITHUB_TOKEN AGENT_PAT OPENCODE_API_KEY TINYFISH_API_KEY \
    ACTIONS_RUNTIME_TOKEN ACTIONS_ID_TOKEN_REQUEST_TOKEN ACTIONS_ID_TOKEN_REQUEST_URL; do
    if [ -n "${!name:-}" ]; then
      return 0
    fi
  done
  return 1
}

bwrap_works() {
  command -v bwrap >/dev/null 2>&1 \
    && bwrap --unshare-all --die-with-parent --clearenv --ro-bind / / true >/dev/null 2>&1
}

normalize_verdict() {
  # shellcheck disable=SC2016 # the sed class is a literal character set, not an expansion
  case "$(printf '%s' "${1:-}" | tr '[:lower:]' '[:upper:]' | tr '_' '-' | sed -E 's/^[[:space:]*`_]+//; s/[[:space:]*`_]+$//')" in
    CONFIRMED) printf 'CONFIRMED\n' ;;
    NEEDS-INFO|NEEDSINFO) printf 'NEEDS-INFO\n' ;;
    DUPLICATE|DUPLICATE\ [0-9]*|DUPLICATE\ \#[0-9]*) printf 'DUPLICATE\n' ;;
    *) printf 'NEEDS-INFO\n' ;;
  esac
}

status_for_verdict() {
  case "$1" in
    CONFIRMED) printf 'Todo\n' ;;
    *) printf 'needs-info\n' ;;
  esac
}

# Redact common credential shapes from stdin. Repro logs are attacker-influenced
# (the issue body comes from the reporter), so the comment and artifacts must
# never contain a live token even if the agent pasted one by mistake.
redact_stream() {
  sed -E \
    -e 's/github[_]pat_[A-Za-z0-9_]{20,}/[REDACTED]/g' \
    -e 's/gh[pousr]_[A-Za-z0-9]{20,}/[REDACTED]/g' \
    -e 's/(sk-(ant-)?)[A-Za-z0-9_-]{16,}/\1[REDACTED]/g' \
    -e 's/AKIA[0-9A-Z]{16}/[REDACTED]/g' \
    -e 's/([Bb][Ee][Aa][Rr][Ee][Rr][[:space:]]+)[A-Za-z0-9._~+\/=-]+/\1[REDACTED]/g' \
    -e 's/("[^"]*([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Tt][Oo][Kk][Ee][Nn]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy])[^"]*"[[:space:]]*:[[:space:]]*)"[^"]*"/\1"[REDACTED]"/g' \
    -e "s/(([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy]|[Aa][Cc][Cc][Ee][Ss][Ss][_-]?[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)(\"[^\"]*\"|'[^']*')/\1[REDACTED]/g" \
    -e 's/(([Pp][Aa][Ss][Ss][Ww][Oo][Rr][Dd]|[Pp][Aa][Ss][Ss][Ww][Dd]|[Ss][Ee][Cc][Rr][Ee][Tt]|[Tt][Oo][Kk][Ee][Nn]|[Aa][Pp][Ii][_-]?[Kk][Ee][Yy]|[Aa][Cc][Cc][Ee][Ss][Ss][_-]?[Kk][Ee][Yy])[[:space:]]*[:=][[:space:]]*)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's/([A-Z0-9_]*(KEY|TOKEN|SECRET|PASSWORD|PASSWD)[A-Z0-9_]*=)[^[:space:]]+/\1[REDACTED]/g' \
    -e 's#(https?://)[^/@[:space:]]+@#\1[REDACTED]@#g' \
    -e 's/(--(token|password|api-key)[ =]+)[^[:space:]]+/\1[REDACTED]/g'
}

redact_file() {
  local file="${1:--}"
  if [ "$file" = "-" ] || [ -z "$file" ]; then
    redact_stream
  else
    redact_stream < "$file"
  fi
}

redact_in_place() {
  local file="$1"
  [ -s "$file" ] || return 0
  local tmp="${file}.redact.$$"
  # Keep the executable bit on repro.sh and other agent-produced scripts.
  cp -p "$file" "$tmp"
  redact_file "$file" > "$tmp"
  mv "$tmp" "$file"
}

redact_dir() {
  local dir="$1"
  [ -d "$dir" ] || return 0
  local file
  while IFS= read -r -d '' file; do
    redact_in_place "$file"
  done < <(find "$dir" -type f -print0)
}

write_prompt() {
  local issue="$1" body_file="$2" output="$3"
  [ -f "$body_file" ] || die "issue body file is missing: $body_file"
  [ -s "$PROMPT_TEMPLATE" ] || die "missing prompt template: $PROMPT_TEMPLATE"
  jq -nr \
    --arg repo "${REPO:-arepresas/repterm}" \
    --arg issue "$issue" \
    --rawfile body "$body_file" \
    --rawfile template "$PROMPT_TEMPLATE" \
    '$template
      | gsub("\\{\\{REPO\\}\\}"; $repo)
      | gsub("\\{\\{ISSUE\\}\\}"; $issue)
      | gsub("\\{\\{BODY\\}\\}"; $body)' > "$output"
}

parse_verdict_file() {
  local file="$1"
  local lines line token count content
  if [ ! -s "$file" ]; then
    printf 'NEEDS-INFO\n'
    return
  fi
  lines="$(grep -Ei '^[[:space:]]*(#+[[:space:]]*)?verdict[[:space:]]*:' "$file" || true)"
  count="$(printf '%s\n' "$lines" | sed '/^$/d' | wc -l | tr -d ' ')"
  if [ "$count" -gt 1 ]; then
    printf 'NEEDS-INFO\n'
    return
  fi
  if [ "$count" -eq 1 ]; then
    line="$lines"
    # Require the whole value to be one allowed verdict. A line such as
    # "Verdict: not CONFIRMED; NEEDS-INFO" must not fail open to CONFIRMED.
    # shellcheck disable=SC2016 # the sed class is a literal character set, not an expansion
    token="$(printf '%s' "$line" \
      | sed -E 's/^[^:]*:[[:space:]]*//; s/[[:space:]]+$//; s/^[[:space:]*`_]+//; s/[[:space:]*`_]+$//' \
      | tr '[:lower:]' '[:upper:]')"
    case "$token" in
      CONFIRMED) printf 'CONFIRMED\n' ;;
      NEEDS-INFO|NEEDSINFO) printf 'NEEDS-INFO\n' ;;
      DUPLICATE|DUPLICATE\ [0-9]*|DUPLICATE\ \#[0-9]*) printf 'DUPLICATE\n' ;;
      *) printf 'NEEDS-INFO\n' ;;
    esac
    return
  fi
  # Accept a bare verdict file only when it contains exactly one verdict.
  content="$(tr -d '\r' < "$file" | sed -E 's/^[[:space:]]+//; s/[[:space:]]+$//')"
  if [[ "$content" =~ ^[Cc][Oo][Nn][Ff][Ii][Rr][Mm][Ee][Dd]$ ]]; then
    printf 'CONFIRMED\n'
  elif [[ "$content" =~ ^[Nn][Ee][Ee][Dd][Ss][-_]?[Ii][Nn][Ff][Oo]$ ]]; then
    printf 'NEEDS-INFO\n'
  elif [[ "$content" =~ ^[Dd][Uu][Pp][Ll][Ii][Cc][Aa][Tt][Ee]([[:space:]]+#?[0-9]+)?$ ]]; then
    printf 'DUPLICATE\n'
  else
    printf 'NEEDS-INFO\n'
  fi
}

file_text() {
  local file="$1" fallback="$2"
  if [ -s "$file" ]; then
    cat "$file"
  else
    printf '%s\n' "$fallback"
  fi
}

cap_text() {
  local text="$1" limit="$2" label="$3"
  if ((${#text} > limit)); then
    printf '%s\n\n(Truncated after %s characters; see the artifact for the full %s.)\n' \
      "${text:0:limit}" "$limit" "$label"
  else
    printf '%s\n' "$text"
  fi
}

# A Cargo/toolchain failure is infrastructure, not a reproduction. Publishing it
# as CONFIRMED would create a false bug, so the run is downgraded to NEEDS-INFO.
infra_failure() {
  local log="$1"
  [ -s "$log" ] || return 1
  if grep -Eqi \
    -e 'failed to download' \
    -e 'failed to get .* as a dependency' \
    -e 'failed to load source for dependency' \
    -e 'failed to update .*registry' \
    -e 'failed to fetch' \
    -e 'failed to resolve' \
    -e 'no matching package' \
    -e 'spurious network error' \
    -e 'error sending request for url' \
    -e 'network is unreachable' \
    -e 'could not connect' \
    -e 'no space left on device' \
    -e 'file size limit exceeded' \
    -e 'disk quota exceeded' \
    "$log"; then
    return 0
  fi
  # Cargo prints "Updating crates.io index" on a normal fetch too, so require
  # the same log to explain that the fetch or the registry access failed.
  grep -Eqi 'updating .*index|registry index' "$log" \
    && grep -Eqi 'spurious network error|failed to (update|fetch|download|load|could)|could not (connect|fetch|update)|timed out' "$log"
}

default_questions() {
  cat <<'EOF'
1. Which repterm version or commit are you running (`repterm --version` or `git rev-parse --short HEAD`)?
2. Which operating system and host terminal emulator/version are you using?
3. What is `$SHELL` (including Oh My Zsh/plugins), and can you attach a short recording or the exact keystrokes?
EOF
}

# Read the repro output continuously but keep only the first `limit` bytes.
# Draining the pipe avoids SIGPIPE changing the script exit status, and the
# cap applies while the script runs instead of after it has filled the disk.
capture_stream() {
  local limit="$1" output="$2"
  local total=0 take chunk truncated=0
  : > "$output"
  while IFS= read -r -N 65536 chunk || [ -n "$chunk" ]; do
    if (( total < limit )); then
      take=$(( limit - total ))
      if (( ${#chunk} > take )); then
        chunk="${chunk:0:take}"
        truncated=1
      fi
      printf '%s' "$chunk" >> "$output"
      total=$(( total + ${#chunk} ))
    else
      truncated=1
    fi
  done
  if [ "$truncated" -eq 1 ]; then
    : > "${output}.truncated"
  fi
}

checkout_manifest() {
  local root="$1" output="${2:-}"
  local tmp
  tmp="$(mktemp "${TMPDIR:-/tmp}/repro-manifest.XXXXXX")" || return 1
  local paths
  paths="$(mktemp "${TMPDIR:-/tmp}/repro-paths.XXXXXX")" || { rm -f -- "$tmp"; return 1; }
  ( cd "$root" && find . -path './repro' -prune -o \
      -path './.cargo' -prune -o -path './.rustup' -prune -o \
      -path './target' -prune -o -name '.sandbox-started' -prune -o \
      -print0 | LC_ALL=C sort -z > "$paths" ) || { rm -f -- "$tmp" "$paths"; return 1; }
  local path
  : > "$tmp"
  while IFS= read -r -d '' path; do
    if [ -L "$root/$path" ]; then
      printf 'L %s ' "$(stat -c '%a' -- "$root/$path")" >> "$tmp"
      printf '%q -> %q\n' "$path" "$(readlink -- "$root/$path")" >> "$tmp"
    elif [ -f "$root/$path" ]; then
      printf 'F %s ' "$(stat -c '%a' -- "$root/$path")" >> "$tmp"
      sha256sum -- "$root/$path" | sed "s|  $root/|  |" >> "$tmp"
    elif [ -d "$root/$path" ]; then
      printf 'D %s %q\n' "$(stat -c '%a' -- "$root/$path")" "$path" >> "$tmp"
    else
      printf 'O %s %q\n' "$(stat -c '%F:%a' -- "$root/$path")" "$path" >> "$tmp"
    fi
  done < "$paths"
  rm -f -- "$paths"
  if [ -n "$output" ]; then
    mv "$tmp" "$output"
  else
    cat "$tmp"
    rm -f -- "$tmp"
  fi
}

collect_repro() {
  local issue="$1" script="$2" dir="$3" timeout_s="$4"
  if [ ! -s "$script" ]; then
    echo "repro: repro script is missing: $script" >&2
    return 1
  fi
  mkdir -p "$dir"

  local raw="${dir}/.raw.log"
  local log="${dir}/log.txt"
  local tail_file="${dir}/log-tail.txt"
  local exit_file="${dir}/exit_code"
  local max_bytes="${REPRO_MAX_LOG_BYTES:-1048576}"
  local max_artifact_bytes="${REPRO_MAX_ARTIFACT_BYTES:-10485760}"
  local max_sandbox_bytes="${REPRO_MAX_SANDBOX_BYTES:-1073741824}"
  local tmpfs_bytes="${REPRO_MAX_TMP_BYTES:-67108864}"
  local truncated=""
  local -a prefix=()
  if [ -z "${DISPLAY:-}" ] && command -v xvfb-run >/dev/null 2>&1; then
    prefix=(xvfb-run -a)
  fi

  if ! [[ "$max_bytes" =~ ^[0-9]+$ ]] \
    || ! [[ "$max_artifact_bytes" =~ ^[0-9]+$ ]] \
    || ! [[ "$max_sandbox_bytes" =~ ^[0-9]+$ ]] \
    || ! [[ "$tmpfs_bytes" =~ ^[0-9]+$ ]]; then
    echo "repro: REPRO_MAX_* values must be numeric" >&2
    return 1
  fi

  local artifact_bytes
  artifact_bytes="$(du -sb "$dir" 2>/dev/null | cut -f1 || true)"
  if [ "${artifact_bytes:-0}" -gt "$max_artifact_bytes" ]; then
    echo "repro: repro artifacts exceed ${max_artifact_bytes} bytes" >&2
    return 1
  fi

  # Run the issue-controlled script in a throwaway checkout. The writable
  # checkout is host-visible so the watchdog can enforce the aggregate size;
  # integrity manifests stay in a sibling directory the sandbox cannot read.
  local sandbox source work
  sandbox="$(mktemp -d "${TMPDIR:-/tmp}/repro-sandbox.XXXXXX")"
  source="${sandbox}/source"
  work="${sandbox}/work"
  mkdir -p "$source" "$work"
  if ! git -C "$REPO_ROOT" archive --format=tar HEAD | tar -x -C "$source"; then
    rm -rf -- "$sandbox"
    echo "repro: could not create a throwaway checkout for the repro" >&2
    return 1
  fi
  local source_dir="${source}/repro/${issue}"
  mkdir -p "$source_dir"
  cp -a "$dir/." "$source_dir/"
  cp "$script" "${source_dir}/repro.sh"

  local before_manifest="${sandbox}/before.sha256"
  checkout_manifest "$source" "$before_manifest" || {
    rm -rf -- "$sandbox"
    echo "repro: could not snapshot the throwaway checkout" >&2
    return 1
  }

  local file_blocks=$(( max_sandbox_bytes / 1024 ))
  [ "$file_blocks" -gt 0 ] || file_blocks=1

  local -a isolate=()
  local sandbox_mode="none"
  local run_script="${source_dir}/repro.sh"
  local watched_dir="$source"
  if bwrap_works; then
    sandbox_mode="bwrap"
    run_script="/mnt/work/repro/${issue}/repro.sh"
    watched_dir="$work"
    local host_home="${HOME:-}"
    if host_home="$(getent passwd "$(id -u)" 2>/dev/null | cut -d: -f6)" && [ -n "$host_home" ]; then
      :
    else
      host_home="${HOME:-}"
    fi
    local cargo_bin_src="${CARGO_HOME:-}"
    if [ -z "$cargo_bin_src" ] || [ ! -x "${cargo_bin_src}/bin/cargo" ]; then
      cargo_bin_src="${host_home}/.cargo"
    fi
    local cargo_cache_src="${CARGO_HOME:-}"
    if [ -z "$cargo_cache_src" ] || [ ! -d "${cargo_cache_src}/registry" ]; then
      cargo_cache_src="${host_home}/.cargo"
    fi
    local rustup_src="${RUSTUP_HOME:-${HOME:-}/.rustup}"
    if [ ! -d "${rustup_src}/toolchains" ]; then
      rustup_src="${host_home}/.rustup"
    fi
    isolate=(bwrap --unshare-all --unshare-user --disable-userns --die-with-parent --clearenv --as-pid-1
      --ro-bind / / --dev /dev --proc /proc
      --size "$tmpfs_bytes" --tmpfs /home
      --size "$tmpfs_bytes" --tmpfs /root
      --size "$tmpfs_bytes" --tmpfs /run
      --size "$tmpfs_bytes" --tmpfs /dev/shm
      --size "$tmpfs_bytes" --tmpfs /mnt
      --dir /mnt/source --ro-bind "$source" /mnt/source
      --dir /mnt/work --bind "$work" /mnt/work
      --dir /mnt/work/.cargo --dir /mnt/work/.cargo/bin
      --dir /mnt/work/.cargo/registry --dir /mnt/work/.cargo/git
      --chdir /mnt/work
      --ro-bind-try "${cargo_bin_src}/bin" /mnt/work/.cargo/bin
      --ro-bind-try "${cargo_cache_src}/registry" /mnt/work/.cargo/registry
      --ro-bind-try "${cargo_cache_src}/git" /mnt/work/.cargo/git)
    if [ -d "$rustup_src" ]; then
      isolate+=(--overlay-src "$rustup_src" --tmp-overlay /mnt/work/.rustup)
    fi
    isolate+=(--size "$tmpfs_bytes" --tmpfs /tmp
      --setenv PATH "/mnt/work/.cargo/bin:$PATH" --setenv HOME /tmp --setenv TMPDIR /tmp
      --setenv CARGO_HOME /mnt/work/.cargo --setenv RUSTUP_HOME /mnt/work/.rustup
      --setenv RUST_LOG "${RUST_LOG:-debug}")
  elif has_credentials; then
    rm -rf -- "$sandbox"
    echo "repro: bubblewrap is unavailable while credentials are set; install bubblewrap or run collection in a secretless job" >&2
    return 1
  elif [ "${ALLOW_UNSAFE:-0}" -eq 1 ]; then
    echo "::warning::Running the repro script WITHOUT bubblewrap because --allow-unsafe was passed; it is not sandboxed and can read or modify the host" >&2
  else
    rm -rf -- "$sandbox"
    echo "repro: bubblewrap is required to run the repro script; install bubblewrap or pass --allow-unsafe for an unsandboxed local run" >&2
    return 1
  fi
  if [ "$sandbox_mode" != "bwrap" ]; then
    # The unsafe path has no isolated copy step, so the script runs directly
    # in the host-visible checkout the integrity check watches. Snapshot that
    # checkout after the copy, not the untouched source tree.
    run_script="${work}/repro/${issue}/repro.sh"
    watched_dir="$work"
    cp -a "$source/." "$work/"
    mkdir -p "${work}/repro/${issue}"
    cp -a "$source_dir/." "${work}/repro/${issue}/"
    checkout_manifest "$work" "$before_manifest"

  fi

  local full
  full="$(mktemp "${TMPDIR:-/tmp}/repro-output.XXXXXX")"
  local fifo_dir
  fifo_dir="$(mktemp -d "${TMPDIR:-/tmp}/repro-fifo.XXXXXX")"
  local fifo="${fifo_dir}/capture"
  mkfifo "$fifo"

  local rc=0 run_pid watchdog_pid="" reader_pid size
  set +e
  capture_stream "$max_bytes" "$full" < "$fifo" &
  reader_pid=$!
  local -a run_command
  if [ "$sandbox_mode" = "bwrap" ]; then
    run_command=(timeout --kill-after=15 "$timeout_s" "${isolate[@]}" \
      ${prefix[@]+"${prefix[@]}"} \
      bash -c '
        # The script body is single-quoted data; nothing here expands in the parent.
        set -u
        tar -C /mnt/source --exclude="./.cargo" --exclude="./.rustup" -cf - . |
          tar -C /mnt/work -xf - || exit 125
        touch /mnt/work/.sandbox-started || exit 125
        echo "repro: sandbox started"
        bash "$1"
        exit $?
      ' _ "$run_script")
  else
    run_command=(env -u GH_TOKEN -u GITHUB_TOKEN -u AGENT_PAT \
      -u OPENCODE_API_KEY -u TINYFISH_API_KEY \
      -u GITHUB_WORKSPACE -u RUNNER_WORKSPACE -u OLDPWD \
      -u GITHUB_ENV -u GITHUB_OUTPUT -u GITHUB_PATH \
      -u GITHUB_STEP_SUMMARY -u GITHUB_STATE \
      -u ACTIONS_RUNTIME_TOKEN -u ACTIONS_ID_TOKEN_REQUEST_TOKEN \
      -u ACTIONS_ID_TOKEN_REQUEST_URL \
      RUST_LOG="${RUST_LOG:-debug}" \
      timeout --kill-after=15 "$timeout_s" \
      ${isolate[@]+"${isolate[@]}"} ${prefix[@]+"${prefix[@]}"} bash "$run_script")
  fi
  ( ulimit -f "$file_blocks" 2>/dev/null || true
    cd "$watched_dir" || exit 1
    exec setsid --wait "${run_command[@]}"
  ) > "$fifo" &
  run_pid=$!
  (
    while kill -0 "$run_pid" 2>/dev/null; do
      size="$(du -sb "$watched_dir" 2>/dev/null | cut -f1 || true)"
      if [ "${size:-0}" -gt "$max_sandbox_bytes" ]; then
        echo "repro sandbox exceeded ${max_sandbox_bytes} bytes" >&2
        : > "${sandbox}/.oversize"
        kill -TERM -- "-$run_pid" 2>/dev/null || true
        sleep 1
        kill -KILL -- "-$run_pid" 2>/dev/null || true
        break
      fi
      sleep 1
    done
  ) &
  watchdog_pid=$!
  wait "$run_pid"
  rc=$?
  if [ -n "$watchdog_pid" ]; then
    kill "$watchdog_pid" 2>/dev/null || true
    wait "$watchdog_pid" 2>/dev/null || true
  fi
  local wait_left=10
  while [ "$wait_left" -gt 0 ] && kill -0 "$reader_pid" 2>/dev/null; do
    sleep 0.2
    wait_left=$((wait_left - 1))
  done
  if kill -0 "$reader_pid" 2>/dev/null; then
    kill -TERM "$reader_pid" 2>/dev/null || true
  fi
  wait "$reader_pid" 2>/dev/null || true
  rm -rf -- "$fifo_dir"
  set -e
  [ -n "$rc" ] || rc=0

  if [ "$sandbox_mode" = "bwrap" ] && [ ! -e "${work}/.sandbox-started" ]; then
    rm -rf -- "$sandbox"
    rm -f -- "$full" "${full}.truncated"
    echo "repro: the bubblewrap sandbox failed to start; refusing to treat its exit as a repro" >&2
    return 1
  fi
  if [ -e "${sandbox}/.oversize" ]; then
    rm -rf -- "$sandbox"
    rm -f -- "$full" "${full}.truncated"
    echo "repro: the repro sandbox exceeded ${max_sandbox_bytes} bytes" >&2
    return 1
  fi

  local after_manifest="${sandbox}/after.sha256"
  if ! checkout_manifest "$watched_dir" "$after_manifest"; then
    rm -rf -- "$sandbox"
    rm -f -- "$full" "${full}.truncated"
    echo "repro: could not verify the throwaway checkout" >&2
    return 1
  fi
  local sandbox_changed=0
  if ! cmp -s "$before_manifest" "$after_manifest"; then
    sandbox_changed=1
  fi
  rm -rf -- "$sandbox"

  if [ -e "${full}.truncated" ]; then
    truncated=" (truncated at ${max_bytes} bytes)"
  fi
  head -c "$max_bytes" "$full" > "$raw"
  rm -f -- "$full" "${full}.truncated"

  printf '%s\n' "$rc" > "$exit_file"
  redact_file "$raw" > "$log"
  tail -n 200 "$log" > "$tail_file"
  rm -f -- "$raw"

  artifact_bytes="$(du -sb "$dir" 2>/dev/null | cut -f1 || true)"
  if [ "${artifact_bytes:-0}" -gt "$max_artifact_bytes" ]; then
    echo "repro: repro artifacts exceed ${max_artifact_bytes} bytes" >&2
    return 1
  fi
  if [ "$sandbox_changed" -eq 1 ]; then
    echo "repro: the repro script modified tracked files in its throwaway checkout" >&2
    return 1
  fi
  printf 'Captured %s log lines (exit %s) in %s%s\n' "$(wc -l < "$log" | tr -d ' ')" "$rc" "$log" "$truncated"
}

build_comment() {
  local issue="$1" verdict="$2" dir="$3" artifacts_url="$4" output="$5"
  local expected actual script log questions duplicate status_note exit_code

  expected="$(cap_text "$(file_text "${dir}/expected.txt" '_Not captured._')" 4000 'expected output')"
  actual="$(cap_text "$(file_text "${dir}/actual.txt" '_Not captured._')" 4000 'actual output')"
  script="$(cap_text "$(file_text "${dir}/repro.sh" '# No repro script was produced.')" 12000 'repro script')"
  log="$(cap_text "$(file_text "${dir}/log-tail.txt" '_No log captured._')" 20000 'log')"
  questions="$(cap_text "$(file_text "${dir}/questions.md" "$(default_questions)")" 4000 'questions')"
  duplicate="$(cap_text "$(file_text "${dir}/duplicate.txt" '_No duplicate issue was identified._')" 4000 'duplicate evidence')"
  exit_code="$(file_text "${dir}/exit_code" 'not run')"

  case "$verdict" in
    CONFIRMED) status_note="\`Todo\` (agent-todo may now claim this issue)" ;;
    DUPLICATE) status_note="\`needs-info\` (tracked at the duplicate issue)" ;;
    *) status_note="\`needs-info\` (answer the questions to unlock \`Todo\`)" ;;
  esac

  jq -nr \
    --arg issue "$issue" \
    --arg verdict "$verdict" \
    --arg artifacts "$artifacts_url" \
    --arg status_note "$status_note" \
    --arg expected "$expected" \
    --arg actual "$actual" \
    --arg script "$script" \
    --arg log "$log" \
    --arg exit_code "$exit_code" \
    --arg questions "$questions" \
    --arg duplicate "$duplicate" \
    '"## Repro attempt\n\n" +
     "Verdict: **\($verdict)**\n\n" +
     (if $artifacts != "" then
        "Artifacts: [repro/\($issue)/](\($artifacts))\n\n"
      else
        "Artifacts: `repro/\($issue)/`\n\n"
      end) +
     "### Expected vs actual\n\n**Expected**\n\n<pre>\n\($expected | @html)\n</pre>\n\n" +
     "**Actual**\n\n<pre>\n\($actual | @html)\n</pre>\n\n" +
     (if $verdict == "NEEDS-INFO" then
        "### Questions\n\n<pre>\n\($questions | @html)\n</pre>\n\n"
      else
        ""
      end) +
     (if $verdict == "DUPLICATE" then
        "### Duplicate\n\n<pre>\n\($duplicate | @html)\n</pre>\n\n"
      else
        ""
      end) +
     "### repro.sh\n\n<pre>\n\($script | @html)\n</pre>\n\n" +
     "### Log (exit \($exit_code); last 200 lines, RUST_LOG=debug)\n\n<pre>\n\($log | @html)\n</pre>\n\n" +
     "---\nStatus: \($status_note)."' > "$output"
}

# `agent:repro-confirmed` is the handoff that lets agent-todo claim a bug in
# Todo, so it must be applied before the status PATCH back to Todo.
apply_verdict_label() {
  local issue="$1" verdict="$2"
  local needs_info="agent:needs-info"
  local confirmed="agent:repro-confirmed"

  gh label create "$needs_info" --force --repo "$REPO" \
    --color 'D4C5F9' --description 'Repro needs more information before Todo' \
    >/dev/null 2>&1 || true
  gh label create "$confirmed" --force --repo "$REPO" \
    --color '0E8A16' --description 'Repro confirmed; agent-todo may claim this bug' \
    >/dev/null 2>&1 || true

  # Only manage our own labels: deleting every agent:* label can erase a
  # concurrent agent-todo claim such as agent:in-progress.
  gh_api -X DELETE "repos/${REPO}/issues/${issue}/labels/${needs_info}" \
    >/dev/null || true
  if [ "$verdict" != "CONFIRMED" ]; then
    gh_api -X DELETE "repos/${REPO}/issues/${issue}/labels/${confirmed}" \
      >/dev/null || true
  fi

  if [ "$verdict" = "CONFIRMED" ]; then
    gh_api -X POST "repos/${REPO}/issues/${issue}/labels" \
      -f "labels[]=${confirmed}" >/dev/null \
      || return 1
  else
    gh_api -X POST "repos/${REPO}/issues/${issue}/labels" \
      -f "labels[]=${needs_info}" >/dev/null \
      || echo "::warning::Could not apply the ${needs_info} label to #${issue}" >&2
  fi
}

publish_result() {
  local issue="$1" verdict="$2" dir="$3" artifacts_url="$4" dry_run="$5"
  local status comment current status_skipped=0
  status="$(status_for_verdict "$verdict")"
  comment="$(mktemp "${TMPDIR:-/tmp}/repro-comment.XXXXXX")"

  build_comment "$issue" "$verdict" "$dir" "$artifacts_url" "$comment"

  if [ "$dry_run" -eq 1 ]; then
    cat "$comment"
    printf '\nStatus: %s\n' "$status"
    rm -f -- "$comment"
    return 0
  fi

  [ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --repo through the workflow"

  # Update the status before the comment: a failed PATCH must not leave a
  # comment claiming a transition that did not happen. Do not clobber a
  # concurrent claim (In progress/In review) that happened while we ran.
  if ! current="$(gh_api "repos/${REPO}/issues/${issue}" --jq '.status.name // ""' 2>/dev/null)"; then
    rm -f -- "$comment"
    die "could not read the status of #${issue}; refusing to publish"
  fi
  case "$current" in
    ""|needs-info|Todo)
      # Apply the verdict label before the status PATCH: a bug must never sit in
      # Todo without agent:repro-confirmed, or agent-todo can claim it and the
      # CAS lock makes this gate skip.
      if ! apply_verdict_label "$issue" "$verdict"; then
        rm -f -- "$comment"
        die "could not apply the verdict label to #${issue}"
      fi
      if ! gh_api -X PATCH "repos/${REPO}/issues/${issue}" \
          -f status="$status" --jq '.status.name' >/dev/null; then
        if [ "$verdict" = "CONFIRMED" ]; then
          gh_api -X DELETE "repos/${REPO}/issues/${issue}/labels/agent:repro-confirmed" \
            >/dev/null 2>&1 || true
        fi
        rm -f -- "$comment"
        die "could not update #${issue} status to ${status}"
      fi
      ;;
    *)
      status_skipped=1
      echo "::warning::Issue #${issue} status is '${current}'; leaving it unchanged" >&2
      ;;
  esac

  if [ "$status_skipped" -eq 1 ]; then
    printf '\n> Status left unchanged: issue is %s.\n' "$current" >> "$comment"
  fi

  gh_api "repos/${REPO}/issues/${issue}/comments" -F body=@"$comment" >/dev/null

  rm -f -- "$comment"
  echo "Posted repro attempt for #${issue}: ${verdict} (status ${status})."
}

agent_config() {
  local issue="$1"
  jq -nc \
    --arg model "$MODEL" \
    --arg sid "ses_agent_repro_${issue}" \
    --arg issue "$issue" \
    '{
      "$schema": "https://opencode.ai/config.json",
      "model": $model,
      "providers": {
        "opencode-go": {
          "headers": {
            "x-opencode-session": $sid
          }
        }
      },
      "permissions": [
        {"action": "*", "resource": "*", "effect": "deny"},
        {"action": "external_directory", "resource": "*", "effect": "deny"},
        {"action": "read", "resource": "*", "effect": "allow"},
        {"action": "read", "resource": ".env*", "effect": "deny"},
        {"action": "read", "resource": "*.env*", "effect": "deny"},
        {"action": "glob", "resource": "*", "effect": "allow"},
        {"action": "glob", "resource": ".env*", "effect": "deny"},
        {"action": "glob", "resource": "*.env*", "effect": "deny"},
        {"action": "grep", "resource": "*", "effect": "deny"},
        {"action": "edit", "resource": ("repro/" + $issue + "/*"), "effect": "allow"}
      ]
    }'
}

tracked_changes() {
  local status
  if ! status="$( cd "$REPO_ROOT" && git status --porcelain --untracked-files=all )"; then
    echo "repro: git status failed" >&2
    return 1
  fi
  printf '%s\n' "$status" | grep -vE '^\?\? repro/' || true
}

restore_protected_paths() {
  local base_sha="$1"
  [ -n "$base_sha" ] || return 1
  local path
  for path in scripts/agent scripts/perf scripts/repro .github AGENTS.md commitlint.config.js; do
    if ! git -C "$REPO_ROOT" cat-file -e "${base_sha}:${path}" 2>/dev/null; then
      continue
    fi
    git -C "$REPO_ROOT" checkout "$base_sha" -- "$path" || return 1
  done
  git -C "$REPO_ROOT" clean -fdq -- scripts/agent scripts/perf scripts/repro .github || return 1
}

# Claim the same compare-and-swap ref agent-todo uses so a status read followed
# by a PATCH cannot race a concurrent claim. The lock commit is fresh so
# agent-todo's stale-lock threshold measures when we claimed, not the base
# commit date.
lock_issue() {
  local issue="$1" base_sha="$2"
  [ -n "$REPO" ] || return 0
  local tree lock_sha
  if ! tree="$(gh_api "repos/${REPO}/git/commits/${base_sha}" --jq '.tree.sha' 2>/dev/null)"; then
    return 1
  fi
  if ! lock_sha="$(gh_api -X POST "repos/${REPO}/git/commits" \
      -f message="agent-repro-lock issue ${issue} run ${GITHUB_RUN_ID:-0}" \
      -f tree="$tree" --jq '.sha' 2>/dev/null)"; then
    return 1
  fi
  if ! gh_api -X POST "repos/${REPO}/git/refs" \
      -f ref="refs/agent-locks/issue-${issue}" \
      -f sha="$lock_sha" >/dev/null 2>&1; then
    # A stale lock blocks retries. Steal it the same way agent-todo does, once
    # the lock commit is older than the 4200s threshold.
    local existing age
    existing="$(gh_api "repos/${REPO}/git/ref/agent-locks/issue-${issue}" --jq '.object.sha' 2>/dev/null || true)"
    if [ -z "$existing" ]; then
      return 1
    fi
    age="$(gh_api "repos/${REPO}/git/commits/${existing}" --jq '.committer.date' 2>/dev/null || true)"
    if [ -z "$age" ] || [ "$(( $(date +%s) - $(date -d "$age" +%s) ))" -lt 4200 ]; then
      return 1
    fi
    if ! gh_api -X PATCH "repos/${REPO}/git/refs/agent-locks/issue-${issue}" \
        -f sha="$lock_sha" -F force=true >/dev/null 2>&1; then
      return 1
    fi
  fi
  LOCK_ISSUE="$issue"
  LOCK_HELD=1
  return 0
}

release_lock() {
  [ "${LOCK_HELD:-0}" -eq 1 ] || return 0
  local issue="$LOCK_ISSUE"
  LOCK_HELD=0
  LOCK_ISSUE=""
  [ -n "$REPO" ] || return 0
  gh_api -X DELETE "repos/${REPO}/git/refs/agent-locks/issue-${issue}" >/dev/null 2>&1 || true
}

park_issue() {
  local issue="$1" dry_run="$2" base_sha="$3"
  [ "$dry_run" -eq 0 ] || return 0
  [ -n "$REPO" ] || return 0
  if ! lock_issue "$issue" "$base_sha"; then
    echo "::warning::Could not claim the agent lock for #${issue}; skipping repro" >&2
    return 1
  fi
  local current
  if ! current="$(gh_api "repos/${REPO}/issues/${issue}" --jq '.status.name // ""' 2>/dev/null)"; then
    release_lock
    die "could not read the status of #${issue}; refusing to park it"
  fi
  case "$current" in
    ""|Todo)
      # Park the issue outside Todo before the agent/repro starts so agent-todo
      # cannot claim it concurrently. CONFIRMED moves it back to Todo at publish.
      if ! gh_api -X PATCH "repos/${REPO}/issues/${issue}" \
          -f status=needs-info --jq '.status.name' >/dev/null; then
        release_lock
        die "could not park issue #${issue} outside Todo before the repro run"
      fi
      ;;
    needs-info)
      # Already parked; the lock still prevents a concurrent claim.
      ;;
    *)
      echo "::warning::Issue #${issue} is ${current}; skipping repro" >&2
      release_lock
      return 1
      ;;
  esac
}

run_repro() {
  local issue="$1" body_file="$2" dir="$3" skip_agent="$4" dry_run="$5"
  local artifacts_url="$6" timeout_s="$7"
  local issue_dir="$dir"
  local agent_rc=0
  local changed=""
  local collect_rc restore_rc
  local base_sha
  base_sha="$(git -C "$REPO_ROOT" rev-parse HEAD 2>/dev/null || true)"
  [ -n "$base_sha" ] || die "repro requires a git checkout"

  local rel_dir=""
  if [ "$skip_agent" -eq 0 ]; then
    rel_dir="$(realpath -m --relative-to="$REPO_ROOT" -- "$dir" 2>/dev/null || true)"
    if [ "$rel_dir" != "repro/${issue}" ]; then
      die "--dir must be repro/${issue} when the repro agent runs"
    fi
  fi

  mkdir -p "$issue_dir"
  local deadline=$((SECONDS + timeout_s))
  LOCK_HELD=0
  LOCK_ISSUE=""
  # Redact and release the claim on every exit path, including early failures.
  ARTIFACT_DIR="$issue_dir"
  trap 'redact_dir "${ARTIFACT_DIR:-}" || true; release_lock || true' EXIT

  if [ -z "$body_file" ]; then
    [ -n "$REPO" ] || die "set GITHUB_REPOSITORY or pass --body-file"
    gh_api "repos/${REPO}/issues/${issue}" > "${issue_dir}/issue.json"
    jq -r '.body // ""' "${issue_dir}/issue.json" > "${issue_dir}/issue.md"
    body_file="${issue_dir}/issue.md"
  else
    cp "$body_file" "${issue_dir}/issue.md"
    body_file="${issue_dir}/issue.md"
  fi

  write_prompt "$issue" "$body_file" "${issue_dir}/prompt.md"

  if [ "$skip_agent" -eq 0 ]; then
    command -v opencode >/dev/null 2>&1 || die "opencode is not installed"
  fi

  # Park only after the body, prompt, and tool checks succeed so a failure in
  # that window cannot leave the issue stranded in needs-info.
  if ! park_issue "$issue" "$dry_run" "$base_sha"; then
    return 0
  fi

  if [ "$skip_agent" -eq 0 ]; then
    OPENCODE_CONFIG_CONTENT="$(agent_config "$issue")"
    export OPENCODE_CONFIG_CONTENT

    local remaining=$((deadline - SECONDS))
    if ((remaining < 1)); then
      agent_rc=124
      : > "${issue_dir}/agent.raw.md"
    else
      set +e
      env -u GH_TOKEN -u GITHUB_TOKEN -u AGENT_PAT \
        -u TINYFISH_API_KEY -u ACTIONS_RUNTIME_TOKEN \
        -u ACTIONS_ID_TOKEN_REQUEST_TOKEN -u ACTIONS_ID_TOKEN_REQUEST_URL \
        OPENCODE_DISABLE_PROJECT_CONFIG=1 \
        timeout --kill-after=15 "$remaining" opencode --standalone run \
        --model "$MODEL" \
        --auto \
        --session "ses_agent_repro_${issue}" \
        --archived \
        -f "${issue_dir}/prompt.md" \
        "Build a minimal reproduction for issue #${issue} following the attached prompt file." \
        > "${issue_dir}/agent.raw.md" 2>&1
      agent_rc=$?
      set -e
    fi

    redact_file "${issue_dir}/agent.raw.md" > "${issue_dir}/agent.md"
    rm -f -- "${issue_dir}/agent.raw.md"
    if [ "$agent_rc" -ne 0 ]; then
      printf 'NEEDS-INFO\n' > "${issue_dir}/verdict.txt"
      {
        echo "The repro agent exited with status ${agent_rc}."
        default_questions
      } > "${issue_dir}/questions.md"
    fi

    if ! changed="$(tracked_changes)"; then
      printf 'NEEDS-INFO\n' > "${issue_dir}/verdict.txt"
      {
        echo "The helper could not verify the checkout after the repro agent ran."
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    elif [ -n "$changed" ]; then
      printf 'NEEDS-INFO\n' > "${issue_dir}/verdict.txt"
      {
        echo "The repro agent modified tracked or protected files, so the attempt was not confirmed:"
        echo
        printf '%s\n' "$changed"
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    fi
    # Call restore in a subshell with errexit: under `if !` Bash disables it
    # inside the function, which could hide a failed checkout or clean.
    set +e
    ( set -e; restore_protected_paths "$base_sha" )
    restore_rc=$?
    set -e
    if [ "$restore_rc" -ne 0 ]; then
      printf 'NEEDS-INFO\n' > "${issue_dir}/verdict.txt"
      {
        echo "The helper could not restore protected files after the repro agent ran."
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    fi
  fi

  local verdict
  if [ -s "${issue_dir}/verdict.txt" ]; then
    verdict="$(parse_verdict_file "${issue_dir}/verdict.txt")"
  elif [ -s "${issue_dir}/agent.md" ]; then
    verdict="$(parse_verdict_file "${issue_dir}/agent.md")"
    printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
  else
    verdict="NEEDS-INFO"
    printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
  fi

  if [ ! -s "${issue_dir}/repro.sh" ]; then
    verdict="NEEDS-INFO"
    printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
    [ -s "${issue_dir}/questions.md" ] || default_questions > "${issue_dir}/questions.md"
  fi

  if [ "$verdict" = "CONFIRMED" ]; then
    local remaining=$((deadline - SECONDS))
    if ((remaining < 1)); then
      verdict="NEEDS-INFO"
      printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
      {
        echo "The repro exceeded the shared ${timeout_s}s time budget before it could run."
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    else
      set +e
      ( set -e; collect_repro "$issue" "${issue_dir}/repro.sh" "$issue_dir" "$remaining" )
      collect_rc=$?
      set -e
      if [ "$collect_rc" -ne 0 ]; then
        verdict="NEEDS-INFO"
        printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
        {
          echo "The helper could not run the repro script (bubblewrap is required, or the script could not start), so the attempt was not confirmed."
          echo
          default_questions
        } > "${issue_dir}/questions.md"
      else
        local exit_code reason=""
        exit_code="$(file_text "${issue_dir}/exit_code" '0')"
        case "$exit_code" in
          0)
            reason="The repro script exited 0, so it did not reproduce a failure. Make repro/$(printf '%s' "$issue")/repro.sh fail (non-zero) when the bug is present."
            ;;
          124|137|143|153)
            reason="The repro script timed out or hit a process/filesystem limit (exit ${exit_code}) before it produced a usable failure."
            ;;
          125|126|127)
            reason="The repro script could not start one of its commands (exit ${exit_code}); install the toolchain in the sandbox or provide simpler steps."
            ;;
        esac
        if [ -z "$reason" ] && [ "$exit_code" != "0" ] \
          && infra_failure "${issue_dir}/log.txt"; then
          reason="The repro run did not execute the reproduction: the log shows a Cargo/toolchain or network failure (exit ${exit_code}). Prefetch dependencies (cargo fetch --locked) or install the toolchain in the sandbox, then re-run; this attempt was not confirmed."
        fi
        if [ -z "$reason" ] \
          && { [ ! -s "${issue_dir}/expected.txt" ] || [ ! -s "${issue_dir}/actual.txt" ]; }; then
          reason="The attempt has no expected.txt/actual.txt evidence, so it cannot be confirmed."
        fi
        if [ -n "$reason" ]; then
          verdict="NEEDS-INFO"
          printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
          {
            echo "$reason"
            echo
            default_questions
          } > "${issue_dir}/questions.md"
        fi
      fi
    fi
    set +e
    ( set -e; restore_protected_paths "$base_sha" )
    restore_rc=$?
    set -e
    if [ "$restore_rc" -ne 0 ]; then
      verdict="NEEDS-INFO"
      printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
      {
        echo "The helper could not restore protected files after the repro script ran."
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    elif ! changed="$(tracked_changes)"; then
      verdict="NEEDS-INFO"
      printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
      {
        echo "The helper could not verify the checkout after the repro script ran."
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    elif [ -n "$changed" ]; then
      verdict="NEEDS-INFO"
      printf '%s\n' "$verdict" > "${issue_dir}/verdict.txt"
      {
        echo "The repro script modified tracked or protected files, so the attempt was not confirmed:"
        echo
        printf '%s\n' "$changed"
        echo
        default_questions
      } > "${issue_dir}/questions.md"
    fi
  fi

  # Redact every artifact, including issue.json/issue.md/prompt.md and any
  # files the repro script created, before the comment or artifact upload.
  redact_dir "$issue_dir"

  publish_result "$issue" "$verdict" "$issue_dir" "$artifacts_url" "$dry_run"
}

if (($# < 1)); then
  usage
  exit 2
fi

COMMAND="$1"
shift

case "$COMMAND" in
  run)
    ISSUE=""
    BODY_FILE=""
    DIR=""
    SKIP_AGENT=0
    DRY_RUN=0
    ARTIFACTS_URL=""
    TIMEOUT="$TIMEOUT_SECONDS"
    while (($#)); do
      case "$1" in
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --body-file) need_value "$1" "${2:-}"; BODY_FILE="$2"; shift 2 ;;
        --dir) need_value "$1" "${2:-}"; DIR="$2"; shift 2 ;;
        --skip-agent) SKIP_AGENT=1; shift ;;
        --dry-run) DRY_RUN=1; shift ;;
        --allow-unsafe) ALLOW_UNSAFE=1; shift ;;
        --artifacts-url) need_value "$1" "${2:-}"; ARTIFACTS_URL="$2"; shift 2 ;;
        --timeout) need_value "$1" "${2:-}"; TIMEOUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown run argument: $1" ;;
      esac
    done
    require_issue "$ISSUE"
    [[ "$TIMEOUT" =~ ^[0-9]+$ ]] || die "--timeout must be an integer"
    ((TIMEOUT > 0)) || die "--timeout must be greater than zero"
    [ -n "$DIR" ] || DIR="repro/${ISSUE}"
    run_repro "$ISSUE" "$BODY_FILE" "$DIR" "$SKIP_AGENT" "$DRY_RUN" "$ARTIFACTS_URL" "$TIMEOUT"
    ;;
  prompt)
    ISSUE=""
    BODY_FILE=""
    OUTPUT=""
    while (($#)); do
      case "$1" in
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --body-file) need_value "$1" "${2:-}"; BODY_FILE="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown prompt argument: $1" ;;
      esac
    done
    require_issue "$ISSUE"
    [ -n "$BODY_FILE" ] || die "--body-file is required for prompt"
    if [ -n "$OUTPUT" ]; then
      write_prompt "$ISSUE" "$BODY_FILE" "$OUTPUT"
      echo "Wrote repro prompt to ${OUTPUT}."
    else
      TMP_PROMPT="$(mktemp "${TMPDIR:-/tmp}/repro-prompt.XXXXXX")"
      write_prompt "$ISSUE" "$BODY_FILE" "$TMP_PROMPT"
      cat "$TMP_PROMPT"
      rm -f -- "$TMP_PROMPT"
    fi
    ;;
  collect)
    ISSUE=""
    SCRIPT=""
    DIR=""
    TIMEOUT="$TIMEOUT_SECONDS"
    while (($#)); do
      case "$1" in
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --script) need_value "$1" "${2:-}"; SCRIPT="$2"; shift 2 ;;
        --dir) need_value "$1" "${2:-}"; DIR="$2"; shift 2 ;;
        --timeout) need_value "$1" "${2:-}"; TIMEOUT="$2"; shift 2 ;;
        --allow-unsafe) ALLOW_UNSAFE=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown collect argument: $1" ;;
      esac
    done
    [ -n "$ISSUE$DIR" ] || die "collect needs --issue or --dir"
    [ -n "$DIR" ] || DIR="repro/${ISSUE}"
    if [ -n "$ISSUE" ]; then
      require_issue "$ISSUE"
    fi
    [ -n "$SCRIPT" ] || SCRIPT="${DIR}/repro.sh"
    [[ "$TIMEOUT" =~ ^[0-9]+$ ]] || die "--timeout must be an integer"
    ((TIMEOUT > 0)) || die "--timeout must be greater than zero"
    collect_repro "${ISSUE:-0}" "$SCRIPT" "$DIR" "$TIMEOUT"
    ;;
  redact)
    INPUT=""
    OUTPUT=""
    while (($#)); do
      case "$1" in
        --input) need_value "$1" "${2:-}"; INPUT="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown redact argument: $1" ;;
      esac
    done
    if [ -n "$OUTPUT" ]; then
      redact_file "${INPUT:--}" > "$OUTPUT"
    else
      redact_file "${INPUT:--}"
    fi
    ;;
  classify)
    INPUT=""
    while (($#)); do
      case "$1" in
        --input) need_value "$1" "${2:-}"; INPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown classify argument: $1" ;;
      esac
    done
    if [ -n "$INPUT" ]; then
      parse_verdict_file "$INPUT"
    else
      TMP_INPUT="$(mktemp "${TMPDIR:-/tmp}/repro-verdict.XXXXXX")"
      cat > "$TMP_INPUT"
      parse_verdict_file "$TMP_INPUT"
      rm -f -- "$TMP_INPUT"
    fi
    ;;
  comment)
    ISSUE=""
    VERDICT=""
    DIR=""
    ARTIFACTS_URL=""
    OUTPUT=""
    while (($#)); do
      case "$1" in
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --verdict) need_value "$1" "${2:-}"; VERDICT="$2"; shift 2 ;;
        --dir) need_value "$1" "${2:-}"; DIR="$2"; shift 2 ;;
        --artifacts-url) need_value "$1" "${2:-}"; ARTIFACTS_URL="$2"; shift 2 ;;
        --output) need_value "$1" "${2:-}"; OUTPUT="$2"; shift 2 ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown comment argument: $1" ;;
      esac
    done
    require_issue "$ISSUE"
    [ -n "$DIR" ] || DIR="repro/${ISSUE}"
    redact_dir "$DIR"
    if [ -z "$VERDICT" ]; then
      VERDICT="$(parse_verdict_file "${DIR}/verdict.txt")"
    fi
    VERDICT="$(normalize_verdict "$VERDICT")"
    if [ -n "$OUTPUT" ]; then
      build_comment "$ISSUE" "$VERDICT" "$DIR" "$ARTIFACTS_URL" "$OUTPUT"
    else
      TMP_COMMENT="$(mktemp "${TMPDIR:-/tmp}/repro-comment.XXXXXX")"
      build_comment "$ISSUE" "$VERDICT" "$DIR" "$ARTIFACTS_URL" "$TMP_COMMENT"
      cat "$TMP_COMMENT"
      rm -f -- "$TMP_COMMENT"
    fi
    ;;
  publish)
    ISSUE=""
    VERDICT=""
    DIR=""
    ARTIFACTS_URL=""
    DRY_RUN=0
    while (($#)); do
      case "$1" in
        --issue) need_value "$1" "${2:-}"; ISSUE="$2"; shift 2 ;;
        --verdict) need_value "$1" "${2:-}"; VERDICT="$2"; shift 2 ;;
        --dir) need_value "$1" "${2:-}"; DIR="$2"; shift 2 ;;
        --artifacts-url) need_value "$1" "${2:-}"; ARTIFACTS_URL="$2"; shift 2 ;;
        --dry-run) DRY_RUN=1; shift ;;
        -h|--help) usage; exit 0 ;;
        *) die "unknown publish argument: $1" ;;
      esac
    done
    require_issue "$ISSUE"
    [ -n "$DIR" ] || DIR="repro/${ISSUE}"
    redact_dir "$DIR"
    if [ -z "$VERDICT" ]; then
      VERDICT="$(parse_verdict_file "${DIR}/verdict.txt")"
    fi
    VERDICT="$(normalize_verdict "$VERDICT")"
    publish_result "$ISSUE" "$VERDICT" "$DIR" "$ARTIFACTS_URL" "$DRY_RUN"
    ;;
  -h|--help)
    usage
    ;;
  *)
    die "unknown command: $COMMAND"
    ;;
esac
