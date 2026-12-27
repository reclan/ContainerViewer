# Build the Windows x64 installer

[Русский](README.ru.md) · [Project README](../../README.md)

Install Rust 1.100 or later via rustup. Run the commands for your platform from the repository root. NSIS writes `target/container-viewer_<version>_x64_setup.exe` using the version in `Cargo.toml`.

## Windows with MSVC

Install NSIS 3 and Visual Studio Build Tools with C++ support and the Windows SDK. Run the following in PowerShell.

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --release --locked --target x86_64-pc-windows-msvc --target-dir target
& "${env:ProgramFiles(x86)}\NSIS\makensis.exe" /INPUTCHARSET UTF8 /WX /DTARGET=x86_64-pc-windows-msvc packaging\windows\installer.nsi
```

## Cross-compile on Ubuntu or Debian

```sh
sudo apt install g++-mingw-w64-x86-64 binutils-mingw-w64-x86-64 nsis
rustup target add x86_64-pc-windows-gnu
cargo build --release --locked --target x86_64-pc-windows-gnu --target-dir target
makensis -WX -DTARGET=x86_64-pc-windows-gnu packaging/windows/installer.nsi
```

If the resource compiler is outside `PATH`, set `WINDRES` to the full path of `x86_64-w64-mingw32-windres`.

## Test the installer

1. Run the installer on Windows 10 or 11 x64 under a user account with no previous installation. The 32-bit installer puts the 64-bit app in `%LOCALAPPDATA%\Programs\ContainerViewer`.
2. Launch **ContainerViewer** from Start. Check the desktop shortcut if you selected it.
3. Close the app and run the new installer to test an upgrade.
4. Uninstall from **Settings → Apps**. User settings and Docker resources should remain intact.

For silent installation or removal, pass `/S` to the installer or `uninstall.exe`.

## Refresh the icon

After editing `ui/icon.svg`, regenerate the ICO file with Bash, `librsvg2-bin` and `icoutils`.

```bash
(
    set -e
    dir=$(mktemp -d)
    for size in 16 20 24 32 40 48 64 96 128 256; do
        rsvg-convert -w "$size" -h "$size" ui/icon.svg -o "$dir/icon-$size.png"
    done
    icotool -c -o packaging/windows/container-viewer.ico \
        "$dir"/icon-{16,20,24,32,40,48,64}.png \
        -r "$dir/icon-96.png" -r "$dir/icon-128.png" -r "$dir/icon-256.png"
    rm "$dir"/icon-*.png
    rmdir "$dir"
)
```
