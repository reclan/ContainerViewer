# Сборка ContainerViewer для Windows x64

Команды выполняются из корня репозитория. Нужны Rust 1.100 или новее и NSIS 3.
Версия в свойствах приложения, установщике и имени пакета берётся из `Cargo.toml`.
Иконка и манифест Windows встраиваются в `container-viewer.exe` при сборке.

## Windows и MSVC

Установите Visual Studio Build Tools с инструментами C++ и Windows SDK. Запустите PowerShell и соберите пакет.

```powershell
rustup target add x86_64-pc-windows-msvc
cargo build --release --locked --target x86_64-pc-windows-msvc --target-dir target
& "${env:ProgramFiles(x86)}\NSIS\makensis.exe" /INPUTCHARSET UTF8 /WX /DTARGET=x86_64-pc-windows-msvc packaging\windows\installer.nsi
```

## Кросс-компиляция из Ubuntu или Debian

Нужны MinGW-w64 и его утилиты, включая `x86_64-w64-mingw32-windres`. Для нестандартного пути к компилятору ресурсов задайте переменную окружения `WINDRES`.

```sh
sudo apt install g++-mingw-w64-x86-64 binutils-mingw-w64-x86-64 nsis
rustup target add x86_64-pc-windows-gnu
cargo build --release --locked --target x86_64-pc-windows-gnu --target-dir target
makensis -WX -DTARGET=x86_64-pc-windows-gnu packaging/windows/installer.nsi
```

## Установка и проверка

Результат находится в `target/container-viewer_<версия>_x64_setup.exe`. Стандартный загрузчик NSIS запускает установку в 32-разрядном процессе. Само приложение 64-разрядное.

Установщик помещает приложение в `%LOCALAPPDATA%\Programs\ContainerViewer` и добавляет ярлык в меню «Пуск». Ярлык на рабочем столе можно выбрать при установке. Для обновления закройте приложение и запустите новый установщик. Удаление доступно в настройках Windows в разделе «Установленные приложения». Пользовательские настройки и ресурсы Docker сохраняются.

Проверяйте установку в отдельной учётной записи Windows 10 или 11 без уже установленного ContainerViewer. Проверьте запуск через ярлык, обновление поверх закрытого приложения и удаление через параметры Windows. Для установки и удаления без интерфейса используйте ключ `/S`.

## Обновление иконки

После изменения `ui/icon.svg` обновите многоразмерный ICO из корня репозитория. Нужны Bash, `librsvg2-bin` и `icoutils`.

```bash
dir=$(mktemp -d)
for size in 16 20 24 32 40 48 64 96 128 256; do
    rsvg-convert -w "$size" -h "$size" ui/icon.svg -o "$dir/icon-$size.png"
done
icotool -c -o packaging/windows/container-viewer.ico \
    "$dir"/icon-{16,20,24,32,40,48,64}.png \
    -r "$dir/icon-96.png" -r "$dir/icon-128.png" -r "$dir/icon-256.png"
rm "$dir"/icon-*.png
rmdir "$dir"
```
