#!/usr/bin/env bash
# Sign release assets with a detached GPG `.asc` signature and verify them.
#
# The release workflow is maintainer-owned because agents cannot edit
# `.github/workflows/*`. Keep the signing key in a repository secret and import
# it only in the signing step; never pass it on the command line or commit it.
# See docs/SUPPLY-CHAIN.md for the wiring and the cosign alternative.
#
# Usage:
#   scripts/release/sign.sh sign --key "$GPG_KEY_ID" dist/*.tar.gz dist/*.deb
#   scripts/release/sign.sh sign --key "$GPG_KEY_ID" --dir dist
#   scripts/release/sign.sh verify --keyring release.gpg dist/*.asc
set -euo pipefail
export LC_ALL=C

usage() {
  cat <<'EOF'
Usage:
  scripts/release/sign.sh sign [--key KEYID] [--dir DIR] [--cosign] FILE...
  scripts/release/sign.sh verify [--keyring FILE] FILE...

sign writes `<file>.asc` next to each asset. With --cosign it writes
`<file>.sigstore.json` through `cosign sign-blob` instead (keyless in CI needs
`id-token: write`).

Options:
  --key KEYID        GPG key id/fingerprint (default: $GPG_KEY_ID or default key).
  --dir DIR          Add every regular file in DIR except `*.asc`/`*.sigstore.json`.
  --keyring FILE     Keyring for verify (default: the current GPG keyring).
  --cosign           Use cosign instead of GPG.
  -h, --help         Show this help.

Environment:
  GPG_KEY_ID         Default signing key id.
  GPG_PASSPHRASE     Passphrase for a protected signing key.
EOF
}

die() {
  echo "sign: $*" >&2
  exit 2
}

need_value() {
  [ -n "${2:-}" ] || die "$1 needs a value"
}

collect_dir() {
  local dir="$1"
  [ -d "$dir" ] || die "not a directory: $dir"
  find "$dir" -maxdepth 1 -type f \
    ! -name '*.asc' ! -name '*.sigstore.json' ! -name 'SHA256SUMS' -print0 \
    | sort -z
}

cmd_sign() {
  local key="${GPG_KEY_ID:-}" dir="" cosign=0
  local files=()
  while (($#)); do
    case "$1" in
      --key) need_value "$1" "${2:-}"; key="$2"; shift 2 ;;
      --dir) need_value "$1" "${2:-}"; dir="$2"; shift 2 ;;
      --cosign) cosign=1; shift ;;
      -h | --help) usage; exit 0 ;;
      -*) die "unknown sign argument: $1" ;;
      *) files+=("$1"); shift ;;
    esac
  done
  if [ -n "$dir" ]; then
    while IFS= read -r -d '' file; do
      files+=("$file")
    done < <(collect_dir "$dir")
  fi
  ((${#files[@]})) || die "no files to sign"

  if [ "$cosign" -eq 1 ]; then
    command -v cosign >/dev/null 2>&1 || die "cosign is not installed"
    local file
    for file in "${files[@]}"; do
      [ -f "$file" ] || die "file not found: $file"
      cosign sign-blob --yes --bundle "${file}.sigstore.json" "$file"
      echo "sign: wrote ${file}.sigstore.json"
    done
    return 0
  fi

  command -v gpg >/dev/null 2>&1 || die "gpg is not installed"
  local args=(--batch --yes --pinentry-mode loopback --armor --detach-sign)
  [ -n "$key" ] && args+=(--local-user "$key")
  local passphrase="${GPG_PASSPHRASE:-}"
  local file
  for file in "${files[@]}"; do
    [ -f "$file" ] || die "file not found: $file"
    if [ -n "$passphrase" ]; then
      gpg "${args[@]}" --passphrase-fd 3 --output "${file}.asc" "$file" \
        3<<<"$passphrase"
    else
      gpg "${args[@]}" --output "${file}.asc" "$file"
    fi
    echo "sign: wrote ${file}.asc"
  done
}

cmd_verify() {
  local keyring=""
  local files=()
  while (($#)); do
    case "$1" in
      --keyring) need_value "$1" "${2:-}"; keyring="$2"; shift 2 ;;
      -h | --help) usage; exit 0 ;;
      -*) die "unknown verify argument: $1" ;;
      *) files+=("$1"); shift ;;
    esac
  done
  ((${#files[@]})) || die "no signature files to verify"
  command -v gpg >/dev/null 2>&1 || die "gpg is not installed"

  local args=(--batch)
  if [ -n "$keyring" ]; then
    [ -f "$keyring" ] || die "keyring not found: $keyring"
    args+=(--no-default-keyring --keyring "$keyring")
  fi

  local signature file
  for signature in "${files[@]}"; do
    [ -f "$signature" ] || die "signature not found: $signature"
    case "$signature" in
      *.asc) file="${signature%.asc}" ;;
      *) die "not a detached .asc signature: $signature" ;;
    esac
    [ -f "$file" ] || die "signed file not found: $file"
    gpg "${args[@]}" --verify "$signature" "$file"
  done
}

main() {
  (($#)) || die "missing command (try --help)"
  local command="$1"
  case "$command" in
    sign) shift; cmd_sign "$@" ;;
    verify) shift; cmd_verify "$@" ;;
    -h | --help) usage ;;
    --*) cmd_sign "$@" ;;
    *) die "unknown command: $command" ;;
  esac
}

main "$@"
