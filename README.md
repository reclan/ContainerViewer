# ContainerViewer

[Русский](README.ru.md) · [User guide](docs/guide.md) · [Downloads and release notes](https://github.com/reclan/ContainerViewer/releases/tag/v0.1.16)

ContainerViewer is a native Docker client for Linux, Windows and macOS. Inspect a Compose service, follow a request across container logs or find the slowest step in a build.

It uses your Docker CLI and works with local and remote engines. Docker Desktop is optional. On Windows, you can connect directly to Docker in WSL2.

![Containers on Linux with Compose groups and a search in the API logs](docs/screenshots/containers.png)

## Download 0.1.16

Choose the package for your desktop, even if Docker runs elsewhere. You need the Docker CLI and access to a running engine.

| System | Download | Installation and requirements |
| --- | --- | --- |
| macOS 13+, Apple Silicon or Intel | [Universal DMG](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_universal.dmg) | Drag **ContainerViewer** to **Applications**. |
| Windows 10 or 11, x64 | [Windows installer](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_x64_setup.exe) | Run the installer, then open **ContainerViewer** from Start. |
| Ubuntu or Debian, Intel or AMD x64 | [DEB · amd64](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_amd64.deb) | Requires glibc 2.35 or later. |
| Ubuntu or Debian, ARM64, including DGX Spark | [DEB · arm64](https://github.com/reclan/ContainerViewer/releases/download/v0.1.16/container-viewer_0.1.16_arm64.deb) | Requires glibc 2.39 or later. |

**On a Mac**, the app may be blocked on first launch. It has an ad hoc signature and no Apple notarization. See the [macOS guide](docs/guide.md#macos).

**On Linux**, run these commands from the download directory.

```sh
sudo apt install "./container-viewer_0.1.16_$(dpkg --print-architecture).deb"
container-viewer
```

Run `docker version` and look for both **Client** and **Server**. Press **Ctrl+K** (**⌘K** on Mac) to switch contexts in this window. Your terminal keeps its current context. For Docker in WSL2, select the entry for your distribution, such as **WSL: Ubuntu-24.04**.

## Screenshots

These Linux screenshots show sample data in the light theme at 100% zoom. The interface is in English. You can switch to the dark theme and adjust zoom from 75% to 150%.

**Containers** is shown above. Select a service to inspect its files, mounts, environment variables and resource usage. Open **Exec** for an interactive shell.

<details>
<summary><b>Images</b> · Check which images are still in use</summary>

A filled dot means at least one container uses the image. Stopped containers count too.

![Image tags, sizes and usage indicators](docs/screenshots/images.png)

</details>

<details>
<summary><b>Logs</b> · Trace a request across services</summary>

Select the containers and time range. Press **Ctrl+F** or **⌘F** to find a request ID in the combined log. Search also works in container and build logs.

![Log messages from several containers in time order](docs/screenshots/logs.png)

</details>

<details>
<summary><b>Volumes</b> · Check mounts and export data</summary>

Open a volume to see which containers mount it. Pause writes before cloning the volume or exporting a tar archive.

![Volumes with sizes and usage indicators](docs/screenshots/volumes.png)

</details>

<details>
<summary><b>Builds</b> · Compare build times and cache hits</summary>

Inspect steps, search logs and compare up to 30 related builds. Build history requires Buildx with `docker buildx history ls` support.

![Build history, timing, cache hits and dependencies](docs/screenshots/builds.png)

</details>

<details>
<summary><b>Disk Usage</b> · Review what you can remove</summary>

Docker estimates how much space cleanup will free. Check the selected context and volumes before deleting anything. Unused volumes can still contain data you need.

![Disk usage by resource type and estimated reclaimable space](docs/screenshots/disk-usage.png)

</details>

## Documentation

ContainerViewer is written in Rust with Slint.

- [User guide](docs/guide.md) · [Build data and timing](docs/builds.md)
- Build from source on [Linux](docs/guide.md#building-from-source), [Windows](https://github.com/reclan/ContainerViewer/blob/v0.1.16/packaging/windows/README.md) or [macOS](https://github.com/reclan/ContainerViewer/blob/v0.1.16/packaging/macos/README.md)
- [Platform adapters](https://github.com/reclan/ContainerViewer/blob/v0.1.16/docs/providers.md) · [Known issues](https://github.com/reclan/ContainerViewer/blob/v0.1.16/docs/technical-debt.md)

## License

Copyright © 2026 ContainerViewer contributors. [GNU GPL v3 only](LICENSE) · [Source for 0.1.16](https://github.com/reclan/ContainerViewer/tree/v0.1.16)

[Inter](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/fonts/Inter-OFL.txt), [JetBrains Mono](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/fonts/JetBrainsMono-OFL.txt), [Lucide](https://github.com/reclan/ContainerViewer/blob/v0.1.16/ui/icons/LICENSE) and [winit](https://github.com/reclan/ContainerViewer/blob/v0.1.16/vendor/winit/LICENSE) have separate licenses.
