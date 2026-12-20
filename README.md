# Sbeam Store

SbeamOS native application store, built in Rust with rust-glass.

## Features

- macOS App Store-inspired Discover, Apps, Installed and Updates sections.
- Featured app tiles use real application artwork from the Flathub AppStream icon CDN, with local desktop-entry and hicolor icon-theme lookup as a fallback.
- Search the configured APT package index and Flathub remote independently. A failure in one source does not discard results from the other; command failures and missing Flatpak/Flathub remotes are shown in the search status and empty state.
- Installed desktop application inventory from `.desktop` entries and dpkg ownership, plus installed Flatpak apps.
- Application detail sheet with real app icon, package/source information, AppStream version/developer metadata when published, and a horizontally browsable screenshot gallery.
- Screenshot URLs are read from installed AppStream metadata and cached under `$XDG_CACHE_HOME/sbeam-store/screenshots` (or `~/.cache/sbeam-store/screenshots`). Icons are cached under `$XDG_CACHE_HOME/sbeam-store/icons`.
- APT install/remove and system-wide Flatpak install/uninstall actions.
- Background package workers keep long-running operations off the UI thread.
- APT elevation through PolicyKit (`pkexec`); the app itself never runs as root.

## Build

Requires Rust 1.90+, a Vulkan-capable GPU, Linux runtime libraries for winit/wgpu, and ImageMagick `convert` for decoding SVG/PNG/JPEG artwork into rust-glass textures.

```sh
cargo build --release --locked
cargo test --locked
```

## Install on SbeamOS

Build on the target architecture, then run:

```sh
sudo ./install.sh
```

The installer adds the runtime dependencies (pkexec, polkitd, Flatpak, Vulkan loader and XKB/X11 support), configures the Flathub system remote, and installs the executable, desktop entry and icon.

## Package sources

APT uses the system's configured repositories and local package indexes. Flatpak uses the Flathub remote and installs apps into the system installation shared by all users. Sbeam Store does not maintain a separate package repository or invent a package format.

## Security and limitations

- Package identifiers are passed as process arguments, never interpolated into shell commands.
- APT package changes automatically request administrator authorization for non-root users. A working desktop PolicyKit authentication agent is required; when already root, commands run directly.
- Flatpak installs, removals, inventory and updates target the system installation and request administrator authorization through PolicyKit. User-scoped Flatpak installations are not managed.
- AppStream metadata and screenshots are only available when the relevant metadata is installed or published by a configured source. Apps without published screenshots show an explicit unavailable state.
- Ratings and editorial reviews are not fabricated; they are not displayed unless a trusted metadata source is integrated.
- APT installs simulate dependency resolution before changing the system, estimate archive download size and additional installed size from package metadata, and show live package-manager progress in the app detail sheet. APT resolves dependencies automatically and uses --fix-broken to repair dependency state during install.
- Flatpak installs and removals also stream package-manager output into the detail sheet. Before installation, Sbeam Store reads Flathub remote metadata for the app ref and displays its published download and installed sizes; runtime dependencies can increase the actual transaction size.

## Debian package

Build a native `.deb` for the current Debian/Ubuntu architecture:

```sh
./packaging/build-deb.sh
sudo apt install ./dist/sbeam-store_0.1.0-1_$(dpkg --print-architecture).deb
```

The package installs the application binary, desktop launcher and icon. Its package dependencies provide the runtime tools and libraries; the post-install hook attempts to add the Flathub remote as a system remote (a network failure does not abort installation). The build script produces a SHA-256 checksum beside the package. Packages are architecture-specific and must be built separately for each target architecture.
