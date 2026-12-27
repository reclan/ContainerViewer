# Сборка ContainerViewer для macOS

Один образ DMG содержит приложение для Apple Silicon и Intel. По умолчанию минимальная версия системы — macOS 13.0. Для сборки на Mac нужны Xcode Command Line Tools и Rust через rustup.

Из корня репозитория выполните

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./packaging/macos/build.sh
open target/ContainerViewer.app
```

Сценарий объединяет две архитектуры, добавляет значок и документацию, проверяет подпись приложения и целостность образа. Файл `target/container-viewer_<версия>_universal.dmg` получает номер версии из `Cargo.toml`. Для установки откройте образ и перетащите **ContainerViewer** в **Applications**.

Сценарий каждый раз вызывает Cargo для обеих архитектур. Cargo повторно использует актуальные результаты сборки. Чтобы изменить минимальную версию macOS, задайте `MACOSX_DEPLOYMENT_TARGET` перед запуском сценария.

Сценарий использует локальную подпись ad hoc. Для загруженного из интернета приложения macOS может заблокировать запуск. Подпись Developer ID и нотариальное заверение у Apple в эту сборку не входят. [Руководство Apple по распространению приложений](https://developer.apple.com/documentation/xcode/packaging-mac-software-for-distribution).
