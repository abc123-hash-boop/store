#!/usr/bin/env bash
set -Eeuo pipefail
ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
BIN="$ROOT/target/release/sbeam-store"

if [[ "$(id -u)" -ne 0 ]]; then
  echo "Run this installer with sudo: sudo $0" >&2
  exit 1
fi
[[ -x "$BIN" ]] || { echo "Build first: cargo build --release" >&2; exit 1; }

export DEBIAN_FRONTEND=noninteractive
apt-get install --yes --no-install-recommends pkexec polkitd flatpak libxkbcommon-x11-0 libvulkan1 imagemagick curl

# The remote is system-wide and can be used for per-user Flatpak installs.
flatpak remote-add --system --if-not-exists flathub https://flathub.org/repo/flathub.flatpakrepo || \
  echo "[WARN] Could not configure Flathub; add it later from Sbeam Store settings."

install -d -m 0755 /usr/lib/sbeamos /usr/share/applications /usr/share/icons/hicolor/scalable/apps
install -m 0755 "$BIN" /usr/lib/sbeamos/sbeam-store
install -m 0644 "$ROOT/org.sbeamos.Store.svg" /usr/share/icons/hicolor/scalable/apps/org.sbeamos.Store.svg
cat > /usr/share/applications/org.sbeamos.Store.desktop <<'DESKTOP'
[Desktop Entry]
Version=1.0
Type=Application
Name=Sbeam Store
GenericName=Software Center
Comment=Discover, install and manage applications
Exec=/usr/lib/sbeamos/sbeam-store
Icon=org.sbeamos.Store
Terminal=false
Categories=System;PackageManager;
StartupNotify=true
DESKTOP
update-desktop-database /usr/share/applications 2>/dev/null || true
echo "[INFO] Sbeam Store installed."
