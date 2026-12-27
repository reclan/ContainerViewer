# Сборка для macOS

[English](README.md) · [О проекте](../../README.ru.md)

Один образ DMG подходит для Mac на Apple Silicon и Intel с macOS 13 или новее. Установите на Mac Xcode Command Line Tools, затем через rustup установите Rust версии 1.95 или новее. Выполните команды из корня репозитория.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./packaging/macos/build.sh
open target/ContainerViewer.app
```

Скрипт объединяет сборки для обеих архитектур в одно приложение, проверяет его подпись и целостность образа. Чтобы изменить минимальную версию macOS, задайте `MACOSX_DEPLOYMENT_TARGET` перед запуском скрипта.

Для установки откройте `target/container-viewer_<версия>_universal.dmg` и перетащите **ContainerViewer** в **Программы**. Номер версии берётся из `Cargo.toml`.

Скрипт подписывает приложение локально (ad hoc). Без подписи Developer ID и заверения Apple система может заблокировать запуск приложения, скачанного из интернета.
