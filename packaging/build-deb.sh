#!/bin/sh
# Build a Debian package for this machine, without installing it or using sudo.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --locked --target-dir target
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
arch=$(dpkg --print-architecture)
binary=target/release/container-viewer
glibc=$(objdump -T "$binary" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 | cut -d_ -f2)
test -n "$glibc"
out="target/container-viewer_${version}_${arch}.deb"
stage=$(mktemp -d)
trap 'find "$stage" -depth -delete' EXIT
install -Dm755 "$binary" "$stage/usr/bin/container-viewer"
install -Dm644 packaging/container-viewer.desktop "$stage/usr/share/applications/container-viewer.desktop"
install -Dm644 ui/icon.svg "$stage/usr/share/icons/hicolor/scalable/apps/container-viewer.svg"
doc="$stage/usr/share/doc/container-viewer"
install -Dm644 README.md "$doc/README.md"
install -m644 ui/fonts/*-OFL.txt "$doc"
install -m644 ui/icons/LICENSE "$doc/Lucide-LICENSE"
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: container-viewer
Version: $version
Architecture: $arch
Maintainer: ContainerViewer contributors <container-viewer@localhost>
Section: utils
Priority: optional
Depends: libc6 (>= $glibc), libgcc-s1, libfontconfig1, libxkbcommon0, libwayland-client0, libx11-6, libxcursor1, libx11-xcb1, libxi6
Recommends: xdg-desktop-portal, xdg-utils
Suggests: docker-ce-cli | docker-cli | docker.io, docker-buildx-plugin | docker-buildx
Description: Native desktop client for Docker Engine
 Inspect and manage containers, images, volumes, builds, logs and disk usage
 through the user's active Docker CLI context.
CONTROL
chmod 755 "$stage"
dpkg-deb --build --root-owner-group -Zxz -z3 "$stage" "$out"
