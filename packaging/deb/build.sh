#!/usr/bin/env bash
# Builds target/deb/dragline_<version>_<arch>.deb.
#
#   packaging/deb/build.sh              # for this machine's release of Debian/Ubuntu and newer
#   packaging/deb/build.sh --portable   # in a Debian 12 container: Debian 12+, Ubuntu 22.04+
#
# Needs: cargo, a C++ compiler and dpkg-dev; with --portable, only podman or docker.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

if [ "${1:-}" = "--portable" ]; then
  ENGINE="$(command -v podman || command -v docker)" || { echo "Needs podman or docker"; exit 1; }
  mkdir -p target/deb
  # The source is mounted read-only; only the finished package comes back out. Downloaded
  # crates are kept in a volume, so a build cut short by the network picks up where it was.
  exec "$ENGINE" run --rm -v "$ROOT:/src:ro" -v "$ROOT/target/deb:/out" \
    -v dragline-crates:/usr/local/cargo/registry -e CARGO_NET_RETRY=10 -e CARGO_HTTP_MULTIPLEXING=false \
    -e CARGO_TARGET_DIR=/tmp/target -e DEB_OUT=/out docker.io/library/rust:1-bookworm /src/packaging/deb/build.sh
fi

cargo build --locked --release -p dragline
BIN="${CARGO_TARGET_DIR:-target}/release/dragline"
OUT="${DEB_OUT:-$ROOT/target/deb}"
VERSION="$("$BIN" --version | cut -d' ' -f2)"
ARCH="$(dpkg --print-architecture)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
PKG="$WORK/pkg"

install -Dm755 "$BIN" "$PKG/usr/bin/dragline"
install -Dm644 packaging/deb/dragline.service "$PKG/usr/lib/systemd/user/dragline.service"
install -Dm644 packaging/deb/dragline.desktop "$PKG/usr/share/applications/dragline.desktop"
install -Dm644 crates/daemon/web/icon.svg "$PKG/usr/share/icons/hicolor/scalable/apps/dragline.svg"
install -Dm644 /dev/stdin "$PKG/usr/share/doc/dragline/copyright" <<EOF
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: Dragline
Source: https://github.com/the-web-crawler/dragline

Files: *
Copyright: 2026 theWebCrawler
License: GPL-3
 On Debian systems the full text is in /usr/share/common-licenses/GPL-3.
EOF

# The libraries the binary really links against, with the versions it needs.
mkdir -p "$WORK/debian" "$PKG/DEBIAN"
printf 'Source: dragline\n\nPackage: dragline\nArchitecture: any\n' > "$WORK/debian/control"
DEPS="$(cd "$WORK" && dpkg-shlibdeps -O pkg/usr/bin/dragline | sed -n 's/^shlibs:Depends=//p')"
[ -n "$DEPS" ] || { echo "Could not work out the library dependencies"; exit 1; }

cat > "$PKG/DEBIAN/control" <<EOF
Package: dragline
Version: $VERSION
Architecture: $ARCH
Maintainer: theWebCrawler <109045184+the-web-crawler@users.noreply.github.com>
Installed-Size: $(du -sk "$PKG/usr" | cut -f1)
Depends: $DEPS
Recommends: xdg-utils
Suggests: adb, chromium
Section: net
Priority: optional
Homepage: https://github.com/the-web-crawler/dragline
Description: Links an Android phone to this computer
 Shared clipboard, text messages, calls, notifications, files, a trackpad and
 keyboard for the computer, and each device's screen on the other.
 .
 After installing, run "dragline service install" once, as yourself, to start
 it now and at every login.
EOF

mkdir -p "$OUT"
DEB="$OUT/dragline_${VERSION}_${ARCH}.deb"
dpkg-deb --root-owner-group --build "$PKG" "$DEB"
