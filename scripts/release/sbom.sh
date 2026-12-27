#!/usr/bin/env bash
# shellcheck disable=SC2016 # jq uses $var; the shell must not expand it
# Generate a CycloneDX SBOM for a release asset.
#
# Preference order: `cargo sbom` (cargo-sbom), `syft`, then a
# `cargo metadata` fallback so the release workflow still produces an SBOM on a
# runner without the optional tools. The CI wiring is maintainer-owned because
# agents cannot edit `.github/workflows/*`; see docs/SUPPLY-CHAIN.md.
#
# Usage:
#   scripts/release/sbom.sh generate --artifact dist/repterm_0.8.0_amd64.deb
#   scripts/release/sbom.sh generate --artifact dist/repterm_0.8.0_amd64.deb \
#     --output dist/repterm_0.8.0_amd64.deb.sbom.json
#   scripts/release/sbom.sh generate --output dist/repterm.sbom.json
set -euo pipefail
export LC_ALL=C

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_ROOT="$(cd -- "${SCRIPT_DIR}/../.." && pwd)"

TMP_FILES=()
cleanup_tmp() {
  local file
  for file in "${TMP_FILES[@]:-}"; do
    [ -n "$file" ] && rm -f -- "$file"
  done
  return 0
}
trap cleanup_tmp EXIT

usage() {
  cat <<'EOF'
Usage: scripts/release/sbom.sh generate [options]

Create a CycloneDX JSON SBOM for a release asset. When --output is omitted the
SBOM is written next to the artifact as `<artifact>.sbom.json`.

Options:
  --repo-root DIR    Repository root (default: this checkout).
  --artifact PATH    Release asset to describe.
  --output PATH      SBOM path.
  --version X.Y.Z    Component version (default: Cargo.toml).
  --format FORMAT    cyclonedx-json (default) or spdx-json.
  -h, --help         Show this help.

Environment:
  SBOM_GENERATOR     auto (default), cargo-sbom, syft, or metadata.
EOF
}

die() {
  echo "sbom: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

cargo_version() {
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
  ' "$1"
}

sha256_file() {
  local file="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum -- "$file" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 -- "$file" | awk '{print $1}'
  else
    printf 'unknown\n'
  fi
}

write_metadata_sbom() {
  local root="$1" artifact="$2" output="$3" version="$4" format="$5"
  command -v jq >/dev/null 2>&1 || die "jq is required for the metadata fallback"
  command -v cargo >/dev/null 2>&1 || die "cargo is required for the metadata fallback"

  local metadata artifact_name sha timestamp tmp
  metadata="$(mktemp)"
  tmp="$(mktemp)"
  TMP_FILES+=("$metadata" "$tmp")
  if ! (cd "$root" && cargo metadata --locked --format-version 1) > "$metadata"; then
    die "cargo metadata failed"
  fi

  local described="$artifact"
  [ -n "$described" ] || described="$output"
  artifact_name="$(basename -- "$described")"
  sha="unknown"
  if [ -n "$artifact" ] && [ -f "$artifact" ]; then
    sha="$(sha256_file "$artifact")"
  fi
  timestamp="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

  if [ "$format" = "spdx-json" ]; then
    jq -r \
      --arg version "$version" --arg artifact "$artifact_name" --arg sha "$sha" \
      --arg timestamp "$timestamp" '
        .packages as $packages
        | ([$packages[]
            | select(.name != "repterm")
            | . as $package
            | ($package.name | gsub("[^A-Za-z0-9.-]"; "-")) as $slug
            | ($package.version | gsub("[^A-Za-z0-9.-]"; "-")) as $package_version
            | {
                id: ("SPDXRef-Package-" + $slug + "-" + $package_version),
                package: $package
              }
           ]) as $dependencies
        | {
            spdxVersion: "SPDX-2.3",
            dataLicense: "CC0-1.0",
            SPDXID: "SPDXRef-DOCUMENT",
            name: ("repterm-" + $version),
            documentNamespace: ("https://github.com/arepresas/repterm/sbom/" + $version + "/" + $artifact),
            creationInfo: {
              created: $timestamp,
              creators: ["Tool: scripts/release/sbom.sh"]
            },
            packages: ([
              {
                name: "repterm",
                SPDXID: "SPDXRef-Package-repterm",
                versionInfo: $version,
                downloadLocation: "NOASSERTION",
                filesAnalyzed: false,
                licenseConcluded: "MIT",
                licenseDeclared: "MIT",
                copyrightText: "NOASSERTION",
                checksums: (if $sha == "unknown" then [] else [{algorithm: "SHA256", checksumValue: $sha}] end)
              }
            ] + [
              $dependencies[]
              | . as $dependency
              | {
                  name: $dependency.package.name,
                  SPDXID: $dependency.id,
                  versionInfo: $dependency.package.version,
                  downloadLocation: "NOASSERTION",
                  filesAnalyzed: false,
                  licenseConcluded: "NOASSERTION",
                  licenseDeclared: (if ($dependency.package.license // "") != "" then $dependency.package.license else "NOASSERTION" end),
                  copyrightText: "NOASSERTION",
                  externalRefs: [
                    {
                      referenceCategory: "PACKAGE-MANAGER",
                      referenceType: "purl",
                      referenceLocator: ("pkg:cargo/" + $dependency.package.name + "@" + $dependency.package.version)
                    }
                  ]
                }
            ]),
            relationships: ([
              {
                spdxElementId: "SPDXRef-DOCUMENT",
                relationshipType: "DESCRIBES",
                relatedSpdxElement: "SPDXRef-Package-repterm"
              }
            ] + [
              $dependencies[]
              | {
                  spdxElementId: "SPDXRef-Package-repterm",
                  relationshipType: "DEPENDS_ON",
                  relatedSpdxElement: .id
                }
            ])
          }
      ' "$metadata" > "$tmp"
  else
    jq -r \
      --arg version "$version" --arg artifact "$artifact_name" --arg sha "$sha" \
      --arg timestamp "$timestamp" '
        .packages as $packages
        | {
            bomFormat: "CycloneDX",
            specVersion: "1.5",
            version: 1,
            metadata: {
              timestamp: $timestamp,
              tools: [{vendor: "repterm", name: "scripts/release/sbom.sh", version: "1"}],
              component: ({
                type: "application",
                name: "repterm",
                version: $version,
                properties: [
                  {name: "repterm:artifact", value: $artifact},
                  {name: "repterm:sha256", value: $sha}
                ]
              })
            },
            components: [
              $packages[]
              | select(.name != "repterm")
              | . as $package
              | ({
                  type: "library",
                  name: $package.name,
                  version: $package.version,
                  purl: ("pkg:cargo/" + $package.name + "@" + $package.version)
                }
                + (if ($package.license // "") != "" then
                    {licenses: [{expression: $package.license}]}
                  else {} end)
                + (if ($package.source // "") != "" then
                    {properties: [{name: "cargo:source", value: $package.source}]}
                  else {} end))
            ]
          }
      ' "$metadata" > "$tmp"
  fi

  mv -- "$tmp" "$output"
}

cmd_generate() {
  local root="$DEFAULT_ROOT" artifact="" output="" version="" format="cyclonedx-json"
  while (($#)); do
    case "$1" in
      --repo-root) need_value "$1" "${2:-}"; root="$2"; shift 2 ;;
      --artifact) need_value "$1" "${2:-}"; artifact="$2"; shift 2 ;;
      --output) need_value "$1" "${2:-}"; output="$2"; shift 2 ;;
      --version) need_value "$1" "${2:-}"; version="$2"; shift 2 ;;
      --format) need_value "$1" "${2:-}"; format="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      *) die "unknown generate argument: $1" ;;
    esac
  done

  case "$format" in
    cyclonedx-json | spdx-json) ;;
    *) die "unsupported --format: $format (use cyclonedx-json or spdx-json)" ;;
  esac
  if [ -n "$artifact" ]; then
    [ -f "$artifact" ] || die "artifact not found: $artifact"
    [ -n "$output" ] || output="${artifact}.sbom.json"
  fi
  [ -n "$output" ] || die "--artifact or --output is required"
  if [ -z "$version" ]; then
    [ -f "$root/Cargo.toml" ] || die "Cargo.toml not found: $root/Cargo.toml"
    version="$(cargo_version "$root/Cargo.toml")"
  fi
  [ -n "$version" ] || die "could not determine version"
  mkdir -p -- "$(dirname -- "$output")"

  local generator="${SBOM_GENERATOR:-auto}"
  local tmp
  tmp="$(mktemp)"
  TMP_FILES+=("$tmp")

  if { [ "$generator" = "auto" ] || [ "$generator" = "cargo-sbom" ]; } \
    && command -v cargo >/dev/null 2>&1 \
    && cargo sbom --version >/dev/null 2>&1; then
    local cargo_format="cyclone_dx_json_1_4"
    [ "$format" = "spdx-json" ] && cargo_format="spdx_json_2_3"
    if (cd "$root" && cargo sbom --output-format "$cargo_format") > "$tmp" 2>/dev/null \
      && [ -s "$tmp" ] && jq -e . "$tmp" >/dev/null 2>&1; then
      mv -- "$tmp" "$output"
      echo "sbom: wrote $output (cargo-sbom, $format)"
      return 0
    fi
  fi

  if { [ "$generator" = "auto" ] || [ "$generator" = "syft" ]; } \
    && command -v syft >/dev/null 2>&1; then
    local syft_target="$root"
    [ -n "$artifact" ] && syft_target="$artifact"
    local syft_format="cyclonedx-json"
    [ "$format" = "spdx-json" ] && syft_format="spdx-json"
    if syft "$syft_target" -o "${syft_format}=${tmp}" >/dev/null 2>&1 \
      && [ -s "$tmp" ] && jq -e . "$tmp" >/dev/null 2>&1; then
      mv -- "$tmp" "$output"
      echo "sbom: wrote $output (syft, $format)"
      return 0
    fi
  fi

  if [ "$generator" != "auto" ] && [ "$generator" != "metadata" ]; then
    die "requested generator '$generator' is not available"
  fi
  write_metadata_sbom "$root" "$artifact" "$output" "$version" "$format"
  echo "sbom: wrote $output (cargo metadata fallback, $format)"
}

main() {
  (($#)) || die "missing command (try --help)"
  local command="$1"
  case "$command" in
    generate) shift; cmd_generate "$@" ;;
    -h | --help) usage ;;
    --*) cmd_generate "$@" ;;
    *) die "unknown command: $command" ;;
  esac
}

main "$@"
