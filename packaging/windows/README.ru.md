# Сборка установщика для Windows x64

[English](README.md) · [О проекте](../../README.ru.md)

Установите Rust версии 1.100 или новее через rustup. Из корня репозитория выполните команды для своей системы. NSIS создаст файл `target/container-viewer_<версия>_x64_setup.exe` с номером версии из `Cargo.toml`.

## Windows и MSVC

Установите NSIS 3 и Visual Studio Build Tools с инструментами C++ и Windows SDK. В PowerShell выполните следующие команды.

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --release --locked --target x86_64-pc-windows-msvc --target-dir target
& "${env:ProgramFiles(x86)}\NSIS\makensis.exe" /INPUTCHARSET UTF8 /WX /DTARGET=x86_64-pc-windows-msvc packaging\windows\installer.nsi
```

## Кросс-компиляция в Ubuntu или Debian

```sh
sudo apt install g++-mingw-w64-x86-64 binutils-mingw-w64-x86-64 nsis
rustup target add x86_64-pc-windows-gnu
cargo build --release --locked --target x86_64-pc-windows-gnu --target-dir target
makensis -WX -DTARGET=x86_64-pc-windows-gnu packaging/windows/installer.nsi
```

Если компилятора ресурсов нет в `PATH`, укажите полный путь к `x86_64-w64-mingw32-windres` в переменной `WINDRES`.

## Проверка установщика

1. В Windows 10 или 11 x64 запустите установщик от имени пользователя, у которого ещё нет ContainerViewer. 32-разрядный установщик поместит 64-разрядное приложение в `%LOCALAPPDATA%\Programs\ContainerViewer`.
2. Запустите **ContainerViewer** из меню «Пуск». Если при установке выбрали ярлык на рабочем столе, проверьте и его.
3. Закройте приложение и запустите установщик новой версии, чтобы проверить обновление.
4. Удалите приложение через **Параметры → Приложения**. Убедитесь, что настройки пользователя и ресурсы Docker сохранились.

Для установки или удаления без диалоговых окон передайте ключ `/S` установщику или программе `uninstall.exe`.

## Обновление значка

После изменения `ui/icon.svg` пересоберите файл ICO. Понадобятся Bash, `librsvg2-bin` и `icoutils`.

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
