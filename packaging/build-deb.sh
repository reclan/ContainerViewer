#!/bin/sh
# Build a native package by default, or cross-compile for an ARM64 desktop.
set -eu
export LC_ALL=C
cd "$(dirname "$0")/.."
host=$(dpkg --print-architecture)
arch=${1:-$host}
if [ "$#" -gt 1 ] || { [ "$arch" != "$host" ] && [ "$arch" != arm64 ]; }; then
    echo "Usage: $0 [arm64]" >&2
    exit 2
fi
if [ "$arch" = "$host" ]; then
    cargo build --release --locked --target-dir target
    binary=target/release/container-viewer
else
    triple=aarch64-unknown-linux-gnu
    export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=${CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER:-aarch64-linux-gnu-gcc}
    cargo build --release --locked --target-dir target --target "$triple"
    binary="target/$triple/release/container-viewer"
fi

# Host binutils can read foreign ELF headers and version requirements with readelf.
machine=$(readelf -h "$binary" | sed -n 's/^ *Machine: *//p')
case "$arch:$machine" in
    "arm64:AArch64"|"amd64:Advanced Micro Devices X86-64") ;;
    arm64:*|amd64:*) echo "Unexpected ELF machine for $arch: $machine" >&2; exit 1 ;;
esac
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n1)
glibc=$(readelf -V "$binary" | grep -o 'GLIBC_[0-9.]*' | sort -Vu | tail -1 | cut -d_ -f2)
test -n "$glibc"
out="target/container-viewer_${version}_${arch}.deb"
stage=$(mktemp -d)
trap 'find "$stage" -depth -delete' EXIT
install -Dm755 "$binary" "$stage/usr/bin/container-viewer"
install -Dm644 packaging/container-viewer.desktop "$stage/usr/share/applications/container-viewer.desktop"
install -Dm644 ui/icon.svg "$stage/usr/share/icons/hicolor/scalable/apps/container-viewer.svg"
doc="$stage/usr/share/doc/container-viewer"
install -d "$doc/docs/screenshots"
install -m644 README.md README.ru.md "$doc/"
install -m644 LICENSE "$doc/copyright"
ln -s copyright "$doc/LICENSE"
install -m644 docs/guide.md docs/guide.ru.md docs/builds.md docs/builds.ru.md "$doc/docs/"
for screen in containers images logs volumes builds disk-usage; do
    install -m644 "docs/screenshots/$screen.png" "$doc/docs/screenshots/"
done
install -m644 ui/fonts/*-OFL.txt "$doc"
install -m644 ui/icons/LICENSE "$doc/Lucide-LICENSE"
install -m644 vendor/winit/LICENSE "$doc/winit-LICENSE"
install -m644 vendor/winit/CHANGES.md "$doc/winit-CHANGES.md"
size=$(du -sk "$stage/usr" | cut -f1)
mkdir -p "$stage/DEBIAN"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: container-viewer
Version: $version
Architecture: $arch
Installed-Size: $size
Maintainer: ContainerViewer contributors <container-viewer@localhost>
Section: utils
Priority: optional
Depends: libc6 (>= $glibc), libgcc-s1, libfontconfig1, libxkbcommon0, libxkbcommon-x11-0, libwayland-client0, libx11-6, libxcursor1, libx11-xcb1, libxi6
Recommends: libegl1, libgl1, libwayland-egl1, xdg-desktop-portal, xdg-utils
Suggests: docker-ce-cli | docker-cli | docker.io, docker-buildx-plugin | docker-buildx
Description: Native desktop client for Docker Engine
 Inspect and manage containers, images, volumes, builds, logs and disk usage
 through the user's active Docker CLI context.
CONTROL
chmod 755 "$stage"
dpkg-deb --build --root-owner-group -Zxz -z3 "$stage" "$out"
