# ContainerViewer

**Нативное приложение для управления Docker Engine в Linux, Windows и macOS.** Откройте проект Docker Compose, найдите ошибку в логах нескольких сервисов или проверьте, почему новая сборка заняла вдвое больше времени. Всё это можно сделать в одном окне.

ContainerViewer написан на Rust и Slint и работает через Docker CLI текущего пользователя. Можно подключиться к локальному движку, выбрать удалённый контекст или работать из Windows с Docker внутри WSL2. Docker Desktop для этого не нужен.

**[Скачать 0.1.8 для Windows и Linux](https://github.com/reclan/ContainerViewer/releases/tag/v0.1.8)** · [Установка](#установка) · [Экраны Linux](#экраны-linux) · [Руководство](docs/guide.md) · [GPLv3](LICENSE)

![ContainerViewer в Linux. Две группы Compose и поиск по запросам orders в журнале выбранного API](docs/screenshots/containers.png)

## Установка

Выберите пакет для системы, **в которой будет открываться окно**. Например, если Docker работает в Ubuntu под WSL2, а приложение вы хотите запускать из меню «Пуск», скачайте установщик Windows.

| Где запускать | Пакет | Требования |
| --- | --- | --- |
| Windows 10 или 11 на Intel и AMD | [Windows x64 · EXE](https://github.com/reclan/ContainerViewer/releases/download/v0.1.8/container-viewer_0.1.8_x64_setup.exe) | `docker.exe` в PATH или Docker CLI в WSL2 |
| Ubuntu или Debian на Intel и AMD, в том числе WSL2 с WSLg | [Linux amd64 · DEB](https://github.com/reclan/ContainerViewer/releases/download/v0.1.8/container-viewer_0.1.8_amd64.deb) | glibc 2.35 или новее |
| Ubuntu или Debian на ARM64, включая NVIDIA DGX Spark | [Linux arm64 · DEB](https://github.com/reclan/ContainerViewer/releases/download/v0.1.8/container-viewer_0.1.8_arm64.deb) | glibc 2.39 или новее |
| macOS на Apple Silicon или Intel | [Универсальный DMG из исходников](#macos) | macOS 13 или новее |

В пакеты входит графический клиент. Установите Docker CLI и проверьте доступ к движку командой `docker version`. В выводе должны быть разделы **Client** и **Server**. Для истории сборок нужен Buildx с поддержкой `docker buildx history ls`.

### Windows

1. Закройте предыдущую версию и запустите `container-viewer_0.1.8_x64_setup.exe`. Установка выполняется для текущего пользователя. Установщик пока без цифровой подписи. Контрольные суммы есть [на странице релиза](https://github.com/reclan/ContainerViewer/releases/tag/v0.1.8).
2. Откройте **ContainerViewer** через меню «Пуск». Если доступен `docker.exe`, приложение использует текущий контекст Windows.
3. Для Docker в WSL2 нажмите **Ctrl+K** и выберите, например, **WSL: Ubuntu-24.04**. Клиент запустит Docker CLI внутри дистрибутива с контекстом `default`. В этом режиме WSLg не требуется.

<details>
<summary>Как проверить подключение к WSL2 из PowerShell</summary>

Первая команда покажет доступные дистрибутивы. Во второй замените `Ubuntu-24.04` на имя из списка.

```powershell
wsl.exe --list --verbose
wsl.exe -d Ubuntu-24.04 --exec docker --context default version
```

</details>

### Linux

В терминале откройте каталог со скачанным пакетом. Команда `dpkg --print-architecture` подставит архитектуру системы.

```sh
sudo apt install "./container-viewer_0.1.8_$(dpkg --print-architecture).deb"
container-viewer
```

Приложение также доступно в меню рабочего стола. Запускайте его от обычного пользователя в графической сессии. Для DGX Spark подойдёт сеанс X2Go, а для запуска Linux-версии внутри WSL2 нужен WSLg или другой графический сервер.

### macOS

На Mac с Rust и Xcode Command Line Tools соберите один образ для Apple Silicon и Intel.

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
./packaging/macos/build.sh
open target/ContainerViewer.app
```

Для установки откройте `target/container-viewer_<версия>_universal.dmg` и перетащите **ContainerViewer** в **Applications**. У сборки локальная подпись ad hoc, заверения Apple нет. [Подробнее о запуске из Finder и подключении к Docker](docs/guide.md#macos).

## Экраны Linux

Снимки сделаны в Linux на демонстрационных данных. У приложения английский интерфейс, светлая и тёмная темы, масштаб от 75 до 150 %. При запуске клиент проверяет аппаратное ускорение OpenGL. Если оно недоступно, Slint использует программный рендеринг.

**Containers** показан в начале страницы. Выберите сервис в группе Compose, чтобы увидеть его журнал, переменные окружения, файлы, подключения томов и графики нагрузки. В **Inspect** значения переменных скрыты, каждое можно открыть отдельно. Через **Exec** запускается терминал контейнера.

<details>
<summary><b>Images</b> · Какие образы ещё нужны контейнерам?</summary>

Заполненный индикатор означает, что образ используется хотя бы одним контейнером, в том числе остановленным. Отфильтруйте свободные образы, отметьте нужные строки и проверьте список перед удалением. Из выбранного образа можно запустить контейнер с нужными портами, томами и переменными окружения.

![Linux, раздел Images с тегами, размерами и индикаторами использования образов](docs/screenshots/images.png)

</details>

<details>
<summary><b>Logs</b> · Что произошло с запросом на разных сервисах?</summary>

Выберите контейнеры и интервал времени. Сообщения объединятся по времени. Нажмите **Ctrl+F** и введите идентификатор запроса. Поиск сохраняет соседние строки, поддерживает регулярные выражения и работает также в журналах отдельных контейнеров и сборок.

![Linux, общий журнал нескольких контейнеров](docs/screenshots/logs.png)

</details>

<details>
<summary><b>Volumes</b> · Где хранятся данные и какой контейнер их использует?</summary>

Откройте том, чтобы проверить подключения. Том можно клонировать или экспортировать в tar-архив. Перед копированием остановите запись в том, чтобы получить согласованную копию.

![Linux, таблица томов Docker с их размерами и состоянием](docs/screenshots/volumes.png)

</details>

<details>
<summary><b>Builds</b> · На какой шаг ушло больше всего времени?</summary>

В **Info** видны время выполнения, доля кэша и результаты. Нажмите на участок **Build** или **Export**, чтобы перейти к самому долгому измеренному шагу. В **Source** можно открыть сохранённый Dockerfile, в **Logs** найти ошибку, а в **History** сравнить до 30 связанных запусков.

![Linux, тёмная тема. История сборок, время выполнения и экспорта, шаги из кэша и зависимости](docs/screenshots/builds.png)

</details>

<details>
<summary><b>Disk Usage</b> · Сколько места можно освободить?</summary>

Сравните объём образов, контейнеров, томов и кэша сборок. Откройте категорию и проверьте список перед очисткой. Оценка Docker может отличаться от фактического результата. Неиспользуемые именованные тома тоже могут содержать нужные данные.

![Linux, распределение занятого места и оценка доступного для очистки пространства](docs/screenshots/disk-usage.png)

</details>

## Управление

На Mac используйте **⌘** вместо **Ctrl**. Например, **⌘K** открывает список контекстов, **⌘F** ищет в журнале, **⌘W** закрывает окно.

| Действие | Клавиши |
| --- | --- |
| Выбрать Docker-контекст для текущего окна | **Ctrl+K** |
| Открыть фильтр списка или общего журнала | **/** |
| Найти текст в открытом журнале | **Ctrl+F** |
| Перейти к следующему или предыдущему совпадению | **F3** / **Shift+F3** |
| Развернуть нижнюю панель на всю высоту или вернуть её размер | **Ctrl+Enter** |
| Переключить тему | **Ctrl+T** |
| Изменить масштаб или вернуть 100 % | **Ctrl+колесо мыши** / **Ctrl+0** |

Контекст меняется только в этом окне. В терминале Docker CLI продолжает использовать прежние настройки. Перед удалением ресурсов проверьте имя подключения в левом нижнем углу. Перед отправкой журналов или полного JSON из **Inspect** проверьте, нет ли в них секретов.

## Сборка из исходников

Для Linux нужны Rust 1.95 или новее и системный линковщик. Для Windows x64 нужны Rust 1.100 или новее и NSIS 3.

```sh
cargo build --release --locked
cargo test --locked
```

В Linux запустите `./target/release/container-viewer`. Для создания пакета используйте `./packaging/build-deb.sh`.

- [Руководство, настройки рендеринга и сборка для ARM64](docs/guide.md)
- [Сборка Windows через MSVC или MinGW](https://github.com/reclan/ContainerViewer/blob/main/packaging/windows/README.md)
- [Системные адаптеры и провайдеры](https://github.com/reclan/ContainerViewer/blob/main/docs/providers.md)
- [Откуда берутся данные Builds](https://github.com/reclan/ContainerViewer/blob/main/docs/builds.md)

## Лицензия

Copyright © 2026 ContainerViewer contributors. Проект распространяется по [GNU General Public License версии 3](LICENSE) (`GPL-3.0-only`), без каких-либо гарантий. [Исходный код версии 0.1.8](https://github.com/reclan/ContainerViewer/tree/v0.1.8) доступен вместе с файлами сборки.

У [Inter](https://github.com/reclan/ContainerViewer/blob/main/ui/fonts/Inter-OFL.txt), [JetBrains Mono](https://github.com/reclan/ContainerViewer/blob/main/ui/fonts/JetBrainsMono-OFL.txt), [иконок Lucide](https://github.com/reclan/ContainerViewer/blob/main/ui/icons/LICENSE) и [winit](https://github.com/reclan/ContainerViewer/blob/main/vendor/winit/LICENSE) свои лицензии.
