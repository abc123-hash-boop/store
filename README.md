# Sbeam Store

SbeamOS native application store, built in Rust with rust-glass.

## Features in this first development build

- macOS App Store-inspired Discover, Apps, Installed and Updates sections.
- Featured apps and category shortcuts.
- Search the configured APT package index and Flathub remote.
- Installed desktop application inventory from .desktop entries and dpkg ownership, plus installed Flatpak apps.
- Application detail sheet with APT install/remove and per-user Flatpak install/uninstall actions.
- Background package workers keep long-running operations off the UI thread.
- APT elevation through PolicyKit (pkexec); the app itself never runs as root.

## Build

Requires Rust 1.90+, a Vulkan-capable GPU, and Linux runtime libraries for winit/wgpu.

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

APT uses the system's configured repositories. Flatpak uses the Flathub remote and installs apps into the current user's Flatpak installation. Sbeam Store does not maintain a separate package repository or invent a package format.

## Security and current limitations

- Package identifiers are passed as process arguments, never interpolated into shell commands.
- APT package changes require a PolicyKit authorization prompt.
- Flatpak installs are user-scoped; system-wide Flatpak administration is not exposed in this first build.
- Package operations currently report their final result; detailed per-package download progress and task cancellation are planned next.
- This is an early application build. App metadata, screenshots, ratings and curated editorial content will be expanded after the core package workflow is stable.
