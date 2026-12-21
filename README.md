# ContainerViewer

Нативный клиент Docker Engine для Linux на Rust и Slint. В приложении есть разделы Containers, Images, Logs, Volumes, Builds и Disk Usage.

Первая версия доступна в [ветке разработки](https://github.com/reclan/ContainerViewer/tree/codex/container-viewer). В ней находятся исходники, тесты и [инструкции по сборке](https://github.com/reclan/ContainerViewer/blob/codex/container-viewer/README.md).

Для запуска из локальной копии репозитория нужны Docker CLI, доступ к движку, графическая сессия Linux и Rust 1.95 или новее.

```sh
git switch codex/container-viewer
cargo run --release --locked
```
