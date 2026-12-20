#!/usr/bin/env bash
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"
VERSION="$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)"
ARCH="$(dpkg --print-architecture)"
PKG="sbeam-store_${VERSION}-1_${ARCH}.deb"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
cargo build --release --locked
install -D -m 0755 target/release/sbeam-store "$STAGE/usr/lib/sbeamos/sbeam-store"
install -D -m 0644 org.sbeamos.Store.desktop "$STAGE/usr/share/applications/org.sbeamos.Store.desktop"
install -D -m 0644 org.sbeamos.Store.svg "$STAGE/usr/share/icons/hicolor/scalable/apps/org.sbeamos.Store.svg"
install -D -m 0644 /dev/null "$STAGE/DEBIAN/control"
sed -e "s/@ARCH@/$ARCH/" -e "s/@VERSION@/$VERSION/" "$(dirname "$0")/control.in" > "$STAGE/DEBIAN/control"
install -D -m 0755 "$(dirname "$0")/postinst" "$STAGE/DEBIAN/postinst"
mkdir -p dist
chmod 0755 "$STAGE"
dpkg-deb --root-owner-group --build "$STAGE" "dist/$PKG"
dpkg-deb --info "dist/$PKG"
sha256sum "dist/$PKG" > "dist/$PKG.sha256"
printf '\nBuilt: %s\n' "$ROOT/dist/$PKG"
