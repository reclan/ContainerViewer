#!/bin/bash
# Package the same Rust application for Apple Silicon and Intel.
set -euo pipefail
unset CDPATH
cd "$(dirname "$0")/../.."

if (( $# != 0 )); then
    echo "Usage: $0" >&2
    exit 2
fi
if [[ $(uname -s) != Darwin ]]; then
    echo "Build the macOS package on a Mac with Xcode Command Line Tools." >&2
    exit 1
fi

export MACOSX_DEPLOYMENT_TARGET=${MACOSX_DEPLOYMENT_TARGET:-13.0}
version=$(awk -F '"' '/^version *= *"/ { print $2; exit }' Cargo.toml)
if [[ ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ || ! $MACOSX_DEPLOYMENT_TARGET =~ ^[0-9]+\.[0-9]+(\.[0-9]+)?$ ]]; then
    echo "Expected a numeric release version and macOS deployment target." >&2
    exit 1
fi

for arch in aarch64 x86_64; do
    cargo build --release --locked --target "$arch-apple-darwin" --target-dir target
done

stage=$(mktemp -d "$PWD/target/.container-viewer.XXXXXXXX")
trap 'rm -rf "$stage"' EXIT
app="$stage/image/ContainerViewer.app"
exe="$app/Contents/MacOS/container-viewer"
resources="$app/Contents/Resources"
icons="$stage/ContainerViewer.iconset"
mkdir -p "$app/Contents/MacOS" "$resources/docs/screenshots" "$icons"

lipo -create target/{aarch64,x86_64}-apple-darwin/release/container-viewer -output "$exe"
# Some versions of Apple's lipo parse a second architecture as an input file.
lipo "$exe" -verify_arch arm64
lipo "$exe" -verify_arch x86_64
chmod 755 "$exe"
sed -e "s/@VERSION@/$version/g" -e "s/@MIN_MACOS@/$MACOSX_DEPLOYMENT_TARGET/g" \
    packaging/macos/Info.plist.in > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"

for size in 16 32 128 256 512; do
    base="$icons/icon_${size}x${size}"
    sips -z "$size" "$size" packaging/macos/icon.png --out "$base.png" >/dev/null
    sips -z "$((size * 2))" "$((size * 2))" packaging/macos/icon.png --out "$base@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$resources/ContainerViewer.icns"

install -m 644 README.md README.ru.md LICENSE ui/fonts/*-OFL.txt "$resources/"
install -m 644 ui/icons/LICENSE "$resources/Lucide-LICENSE"
install -m 644 vendor/winit/LICENSE "$resources/winit-LICENSE"
install -m 644 vendor/winit/CHANGES.md "$resources/winit-CHANGES.md"
install -m 644 docs/{guide,builds}{,.ru}.md "$resources/docs/"
install -m 644 docs/screenshots/{containers,images,logs,volumes,builds,disk-usage}.png "$resources/docs/screenshots/"

# Replace the linker signatures after lipo and seal all bundle resources.
codesign --force --sign - --timestamp=none "$app"
codesign --verify --strict --all-architectures "$app"

dmg="container-viewer_${version}_universal.dmg"
ln -s /Applications "$stage/image/Applications"
hdiutil create -srcfolder "$stage/image" -volname ContainerViewer -fs HFS+ -format UDZO "$stage/$dmg"
hdiutil verify "$stage/$dmg"

# Publish only after both verifications succeed. Keep staging on the same volume.
output=target/ContainerViewer.app
if [[ -d "target/$dmg" || -L "target/$dmg" || -L $output ]]; then
    echo "Unexpected output path in target. Check the existing app and DMG." >&2
    exit 1
fi
if [[ -e $output ]]; then
    existing=$(plutil -extract CFBundleIdentifier raw -o - "$output/Contents/Info.plist")
    if [[ $existing != io.github.reclan.ContainerViewer ]]; then
        echo "Refusing to replace another application at $output." >&2
        exit 1
    fi
    mv "$output" "$stage/old.app"
fi
mv "$app" "$output"
mv -f "$stage/$dmg" "target/$dmg"
printf 'Created target/ContainerViewer.app and target/%s\n' "$dmg"
