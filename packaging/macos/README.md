# Build for macOS

[Русский](README.ru.md) · [Project README](../../README.md)

One DMG supports Apple Silicon and Intel Macs running macOS 13 or later. Install Xcode Command Line Tools on your Mac and use rustup to install Rust 1.95 or later. Run these commands from the repository root.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./packaging/macos/build.sh
open target/ContainerViewer.app
```

The script builds both architectures, combines them into one app, then verifies the signature and disk image. To change the minimum macOS version, set `MACOSX_DEPLOYMENT_TARGET` before running the script.

To install, open `target/container-viewer_<version>_universal.dmg` and drag **ContainerViewer** to **Applications**. The version comes from `Cargo.toml`.

The script signs the app locally with an ad hoc signature. It skips Developer ID signing and Apple notarization, so macOS may block downloaded copies.
