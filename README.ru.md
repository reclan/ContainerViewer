# ContainerViewer

[English](README.md) · [Руководство](docs/guide.ru.md) · [Скачать и посмотреть изменения](https://github.com/reclan/ContainerViewer/releases/tag/v0.1.16)

ContainerViewer — нативный клиент Docker для Linux, Windows и macOS. В нём можно проверить настройки сервиса Compose, найти запрос в логах нескольких контейнеров или выяснить, какой шаг замедлил сборку.

Приложение работает с локальными и удалёнными движками через Docker CLI. Docker Desktop необязателен. Из Windows можно подключиться напрямую к Docker в WSL2.

![Раздел Containers в Linux с группами Compose и поиском в логах API](docs/screenshots/containers.png)

## Скачать 0.1.16

Выберите пакет для компьютера, на котором будете запускать клиент. Для работы нужны Docker CLI и доступ к запущенному движку.

| Система | Скачать | Установка и требования |
| --- | --- | --- |
| macOS 13 и новее, Apple Silicon или Intel | [Универсальный DMG](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_universal.dmg) | Перетащите **ContainerViewer** в **Программы**. |
| Windows 10 или 11, x64 | [Установщик Windows](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_x64_setup.exe) | Запустите установщик и откройте **ContainerViewer** через меню «Пуск». |
| Ubuntu или Debian, Intel или AMD x64 | [DEB · amd64](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_amd64.deb) | Нужна glibc 2.35 или новее. |
| Ubuntu или Debian, ARM64, включая DGX Spark | [DEB · arm64](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_arm64.deb) | Нужна glibc 2.39 или новее. |

**На Mac** система может заблокировать первый запуск. У приложения локальная подпись ad hoc без заверения Apple. [Подробнее о запуске в macOS](docs/guide.ru.md#macos).

**В Linux** выполните эти команды в папке со скачанным пакетом.

```sh
sudo apt install "./container-viewer_0.1.16_$(dpkg --print-architecture).deb"
container-viewer
```

Проверьте подключение командой `docker version`. В выводе должны быть разделы **Client** и **Server**. Чтобы выбрать другой контекст для текущего окна, нажмите **Ctrl+K** или **⌘K** на Mac. Контекст в терминале останется прежним. Для работы с Docker в WSL2 выберите свой дистрибутив, например **WSL: Ubuntu-24.04**.

## Экраны приложения

Снимки сделаны в Linux на демонстрационных данных. На всех экранах включена светлая тема, масштаб — 100 %. Интерфейс на английском языке. Можно выбрать тёмную тему и настроить масштаб от 75 до 150 %.

**Containers** показан выше. Выберите сервис, чтобы посмотреть файлы, точки монтирования, переменные окружения и графики нагрузки. На вкладке **Exec** можно открыть оболочку контейнера.

<details>
<summary><b>Images</b> · Какие образы используются</summary>

Заполненный кружок означает, что образ нужен хотя бы одному контейнеру. Остановленные контейнеры тоже учитываются.

![Теги, размеры и индикаторы использования образов](docs/screenshots/images.png)

</details>

<details>
<summary><b>Logs</b> · Поиск запроса в нескольких сервисах</summary>

Выберите контейнеры и интервал времени. Нажмите **Ctrl+F** или **⌘F**, чтобы найти идентификатор запроса в общем журнале. Поиск работает и в логах отдельных контейнеров и сборок.

![Сообщения нескольких контейнеров в хронологическом порядке](docs/screenshots/logs.png)

</details>

<details>
<summary><b>Volumes</b> · Подключения и экспорт данных</summary>

Откройте том, чтобы увидеть, какие контейнеры его используют. Перед клонированием или экспортом в tar-архив приостановите запись в том.

![Размеры томов и индикаторы использования](docs/screenshots/volumes.png)

</details>

<details>
<summary><b>Builds</b> · Время сборки и использование кэша</summary>

Изучите шаги сборки, найдите ошибку в логах или сравните до 30 запусков. Для просмотра истории нужен Buildx с поддержкой команды `docker buildx history ls`.

![История сборок, время выполнения, шаги из кэша и зависимости](docs/screenshots/builds.png)

</details>

<details>
<summary><b>Disk Usage</b> · Что можно удалить</summary>

Docker оценивает, сколько места освободится после очистки. Перед удалением проверьте контекст и список томов. Даже в неиспользуемом томе могут оставаться нужные данные.

![Занятое место по категориям и оценка доступного для очистки пространства](docs/screenshots/disk-usage.png)

</details>

## Документация

ContainerViewer написан на Rust и Slint.

- [Руководство](docs/guide.ru.md) · [Данные о сборках и расчёт времени](docs/builds.ru.md)
- Сборка из исходников для [Linux](docs/guide.ru.md#сборка-из-исходников), [Windows](https://github.com/reclan/ContainerViewer/blob/v0.1.16/packaging/windows/README.ru.md) и [macOS](https://github.com/reclan/ContainerViewer/blob/v0.1.16/packaging/macos/README.ru.md)
- [Системные адаптеры](https://github.com/reclan/ContainerViewer/blob/v0.1.16/docs/providers.ru.md) · [Известные проблемы](https://github.com/reclan/ContainerViewer/blob/v0.1.16/docs/technical-debt.ru.md)

## Лицензия

© 2026 Авторы ContainerViewer. [GNU GPL версии 3](LICENSE) · [Исходный код 0.1.16](https://github.com/reclan/ContainerViewer/tree/v0.1.16)

У [Inter](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/fonts/Inter-OFL.txt), [JetBrains Mono](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/fonts/JetBrainsMono-OFL.txt), [Lucide](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/icons/LICENSE) и [winit](https://github.com/reclan/ContainerViewer/blob/v0.1.16/vendor/winit/LICENSE) свои лицензии.
