#!/usr/bin/env bash
set -euo pipefail

if [ "$#" -ne 3 ]; then
    echo "Usage: $0 VERSION BINARY OUTPUT_DIR" >&2
    exit 2
fi

version=$1
binary=$2
out=$3
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    echo "Expected a release version (X.Y.Z): $version" >&2
    exit 2
fi

repo=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
root=$(mktemp -d)
trap 'rm -rf -- "$root"' EXIT
chmod 755 "$root"
deb="repterm_${version}_amd64.deb"
mkdir -p "$out" "$root/DEBIAN" "$root/usr/bin" "$root/usr/lib/repterm" \
    "$root/usr/share/doc/repterm" "$root/usr/share/applications" \
    "$root/usr/share/icons/hicolor/scalable/apps" \
    "$root/usr/share/icons/hicolor/256x256/apps" "$root/usr/share/pixmaps"
install -m 755 "$binary" "$root/usr/lib/repterm/repterm"
cat > "$root/usr/bin/repterm" <<'LAUNCHER'
#!/bin/sh
if ! zsh_path=$(command -v zsh 2>/dev/null) || [ -z "$zsh_path" ]; then
    echo "repterm requires zsh. Install it with: sudo apt install zsh" >&2
    exit 1
fi
SHELL="$zsh_path"
export SHELL
exec /usr/lib/repterm/repterm "$@"
LAUNCHER
chmod 755 "$root/usr/bin/repterm"
install -m 644 "$repo/packaging/repterm.desktop" "$root/usr/share/applications/repterm.desktop"
install -m 644 "$repo/assets/repterm.svg" "$root/usr/share/icons/hicolor/scalable/apps/repterm.svg"
install -m 644 "$repo/assets/repterm.png" "$root/usr/share/icons/hicolor/256x256/apps/repterm.png"
install -m 644 "$repo/assets/repterm.png" "$root/usr/share/pixmaps/repterm.png"
install -m 755 "$repo/packaging/postinst" "$repo/packaging/postrm" "$root/DEBIAN/"
install -m 644 "$repo/README.md" "$repo/LICENSE" "$root/usr/share/doc/repterm/"
cat > "$root/DEBIAN/control" <<EOF
Package: repterm
Version: ${version}
Section: utils
Priority: optional
Architecture: amd64
Maintainer: repterm maintainers <noreply@github.com>
Homepage: https://github.com/arepresas/repterm
Depends: libc6, libgcc-s1, zsh, libxkbcommon-x11-0, xdg-utils, hicolor-icon-theme, desktop-file-utils, gtk-update-icon-cache
Description: Fast terminal emulator with an AI chat agent
 repterm is built with Rust, egui and egui_term, with git status,
 a branch and diff picker, and a LiteLLM-backed AI chat agent.
EOF
dpkg-deb --build --root-owner-group "$root" "$out/$deb"
(cd -- "$out" && sha256sum "$deb" > "$deb.sha256")
