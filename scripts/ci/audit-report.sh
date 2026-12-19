#!/usr/bin/env bash
# shellcheck disable=SC2016 # jq uses $var; the shell must not expand it
# Turn `cargo audit --json` output into an actionable Markdown issue/comment.
#
# The audit workflow is maintainer-owned because agents cannot edit
# `.github/workflows/*`. See docs/SUPPLY-CHAIN.md for the wiring snippet.
#
# Usage:
#   cargo audit --json > audit.json || true
#   scripts/ci/audit-report.sh render --input audit.json
#   cargo audit --json 2>/dev/null | scripts/ci/audit-report.sh render
#   scripts/ci/audit-report.sh render --input audit.json --output report.md
set -euo pipefail
# Keep table output stable regardless of the runner locale.
export LC_ALL=C

usage() {
  cat <<'EOF'
Usage: scripts/ci/audit-report.sh render [--input FILE] [--output FILE]

Reads cargo-audit JSON (from FILE or stdin) and writes Markdown with the
RUSTSEC identifier, affected crate and version, CVSS/severity, and the
`cargo update -p <crate>` fix command.

Options:
  --input FILE    Audit JSON file. Default: stdin (`-` also means stdin).
  --output FILE   Write the report here instead of stdout.
  -h, --help      Show this help.
EOF
}

die() {
  echo "audit-report: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

render() {
  local input="-" output=""
  while (($#)); do
    case "$1" in
      --input) need_value "$1" "${2:-}"; input="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown render argument: $1" ;;
    esac
  done

  command -v jq >/dev/null 2>&1 || die "jq is required"

  local json
  if [ "$input" = "-" ]; then
    json="$(cat)"
  else
    [ -f "$input" ] || die "input not found: $input"
    json="$(cat "$input")"
  fi
  [ -n "$json" ] || die "empty audit JSON"

  if ! printf '%s\n' "$json" | jq -e . >/dev/null 2>&1; then
    die "input is not valid JSON"
  fi

  local report
  report="$(printf '%s\n' "$json" | jq -r '
    def text:
      if . == null then "" elif type == "string" then . else tostring end;
    def cvss:
      (.advisory.cvss // .advisory.severity // "") | text;
    def patched:
      (.versions.patched // .advisory.patched_versions // .advisory.versions.patched // .advisory.patched // [])
      | if type == "array" then map(text) | join(", ")
        elif . == null then ""
        else text
        end;
    (.vulnerabilities.list // []) as $list
    | if ($list | length) == 0 then
        "## Dependency audit\n\n`cargo audit` reported no known vulnerabilities.\n"
      else
        "## Dependency audit failed\n\n" +
        "`cargo audit` found \($list | length) advisory(ies) affecting the lockfile.\n\n" +
        "| Advisory | Crate | Installed | CVSS | Patched | Fix |\n" +
        "| --- | --- | --- | --- | --- | --- |\n" +
        ($list | map(
          . as $item
          | ($item.advisory.id // "unknown") as $id
          | ($item.package.name // $item.advisory.package // "unknown") as $crate
          | "| [\($id)](\(($item.advisory.url // "https://rustsec.org/advisories/\($id)"))) \(($item.advisory.title // "") | text) " +
            "| `\($crate)` | `\(($item.package.version // "?") | text)` " +
            "| \(if cvss == "" then "unknown" else cvss end) " +
            "| \(if patched == "" then "none" else patched end) " +
            "| `cargo update -p \($crate)` |"
        ) | join("\n")) +
        "\n\n### Suggested fixes\n\n```bash\n" +
        ($list | map(.package.name // .advisory.package // "unknown") | unique
          | map("cargo update -p \(.)") | join("\n")) +
        "\n```\n\n" +
        "Re-run `cargo audit` and the local gates after updating. If no patched " +
        "release exists, keep the issue open and use the reverse dependency " +
        "(`cargo tree -i <crate>`) to upgrade or replace the parent crate.\n"
      end
  ')"

  if [ -n "$output" ]; then
    printf '%s\n' "$report" > "$output"
  else
    printf '%s\n' "$report"
  fi
}

main() {
  if (($# == 0)); then
    render
    return
  fi
  local command="$1"
  case "$command" in
    render) shift; render "$@" ;;
    -h | --help) usage ;;
    --*) render "$@" ;;
    *) die "unknown command: $command" ;;
  esac
}

main "$@"
