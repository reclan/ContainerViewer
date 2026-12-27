# ContainerViewer user guide

[Русский](guide.ru.md) · [README](../README.md) · [Downloads](https://github.com/reclan/ContainerViewer/releases/tag/v0.1.15)

ContainerViewer uses your Docker CLI. To check access to the engine, run `docker version` from the account you use for the app. Look for both **Client** and **Server**. For **Builds**, also check `docker buildx history ls`.

[Windows](#windows-10-and-11-x64) · [macOS](#macos) · [Linux](#linux) · [Contexts](#docker-contexts) · [Logs](#logs) · [Cleanup](#deleting-resources) · [Shortcuts](#shortcuts) · [Build from source](#building-from-source)

## Windows 10 and 11 x64

Run `container-viewer_0.1.15_x64_setup.exe` and open **ContainerViewer** from Start. The installer runs for the current user.

- For **Windows**, make sure `docker.exe` is on your `PATH`.
- For **Docker in WSL2**, press **Ctrl+K** and select a distribution such as **WSL: Ubuntu-24.04**. The app runs the Linux CLI in its `default` context without requiring Docker Desktop or WSLg. To check connectivity in PowerShell, run `wsl.exe -d Ubuntu-24.04 --exec docker --context default version` with your distribution name.

For log and volume exports, choose a drive with file permissions, such as NTFS. If Windows cannot verify private access, the app stops before writing data.

When starting a container, the Windows CLI reads environment variables from a private temporary file in `%LOCALAPPDATA%\ContainerViewer-Environment`. The app deletes it after the command and checks for leftovers on startup. The WSL CLI reads the variables from standard input.

## macOS

Open `container-viewer_0.1.15_universal.dmg` and drag **ContainerViewer** to **Applications**. The same app runs on Apple Silicon and Intel with macOS 13 or later. The app is signed ad hoc. Apple has not notarized it, so macOS may block the first launch.

Start your Docker VM or choose a remote context with **⌘K**. When launched from Finder, the app also looks for `docker` in `~/.docker/bin`, `/opt/homebrew/bin`, `/usr/local/bin` and `/Applications/Docker.app/Contents/Resources/bin`. For a custom CLI path, run `/Applications/ContainerViewer.app/Contents/MacOS/container-viewer` from a shell where `docker version` works.

**Exec** opens a new Terminal window. If macOS asks for permission to control Terminal, you can review it under **System Settings → Privacy & Security → Automation**.

## Linux

On Ubuntu or Debian, open a terminal in the download directory. Pick the package that matches `dpkg --print-architecture`, including `arm64` on DGX Spark.

```sh
sudo apt install "./container-viewer_0.1.15_$(dpkg --print-architecture).deb"
container-viewer
```

Run the app as your regular user in a graphical session. For X2Go, use a terminal on the remote desktop. The Linux app inside WSL2 requires WSLg or another display server. To uninstall, run `sudo apt remove container-viewer`.

## Docker contexts

Press **Ctrl+K** (**⌘K** on Mac) or click the context in the status bar. Choose a connection and press **Enter**. A failed connection leaves the previous one active. If discovery fails in Windows or WSL, the list still shows available connections. Press **F5** to retry.

The app reads the CLI settings, including `DOCKER_CONTEXT` and `DOCKER_HOST`, at startup. Select **DOCKER_HOST (env)** to return to a direct address. Switching affects only this window. Running `docker context use` elsewhere leaves the window on its current context. **Close the app before changing the endpoint of an existing context.**

## Containers and images

In **Images**, use **Pull image** to download an image. Click **Run image** on its row to start a container. You can also use **+** in **Containers**. Enter one `KEY=value` per line. You can override the command, attach named volumes and publish ports on the Docker host’s `127.0.0.1`.

Click a container to open its details. Drag the divider to resize the pane or double-click it to expand. Right-click a row for actions. **Start**, **Stop** and **Restart** apply to checked containers, or to the open container if none are checked.

- **Inspect** hides environment values. Click the eye to show or hide one. **The full JSON includes all values.** Check JSON, logs and files for secrets before sharing.
- **Exec** runs `docker exec -it`. Choose a shell installed in the image. Use a named context if `DOCKER_HOST` contains credentials or a query string.
- **Files** previews text files up to 1 MiB in running Linux containers with `/bin/sh`, `stat` and `head`.
- **Stats** shows container metrics. Network and disk rates need two samples. Totals above the table come from `docker stats`. The app samples these metrics only while **Containers** is open. After a long gap, the charts start a new series. Host metrics are unavailable on macOS or when the app cannot verify a local engine.

## Logs

Open **Logs** for a time-ordered view across containers. Press **/** or click **Log filters** to select containers, time range, stream and line limit. Increase the limit for busy containers. For one container, open **Containers → Logs** and click the funnel. You can pause updates and export filtered lines to a new private file.

Docker collects no logs for containers that use the `none` logging driver. **Logs** skips them and marks them **Logging off** in the container list under **Log filters**.

Container logs keep up to 100,000 lines and 32 MiB of text in total. If either limit is reached, the viewer warns you and keeps recent lines from each container. Search, filters and export use only the retained lines. Select fewer containers or narrow the time range to focus on a busy service.

Search works the same way in individual container logs, combined logs and build logs.

- **Ctrl+F** searches loaded lines after filtering. Search ignores case by default and stops at 50,000 matches. Use `.*` for regular expressions.
- **Enter** and **Shift+Enter** in the search box move forward and back. **F3** and **Shift+F3** also work. **Esc** closes search.
- Use **Display options** to wrap lines or show container timestamps. **Copy** puts all filtered lines on the clipboard. **Clear terminal** hides history in this view only. **Restore history** brings it back.

## Volumes

You can select volumes while **Checking…** is visible. Deletion stays disabled until the check finishes. Sizes load separately.

Select a volume to inspect its mounts, clone it or export a tar archive. **Stop writes first**, especially for databases. Docker may pull `docker.io/library/alpine:3.22`. A temporary container mounts the source read-only with networking and logging disabled. A failed clone can leave an incomplete destination volume.

## Builds

Select a running build to open **Logs** or a finished one to open **Info**. Use **Stages** for step output or **Plain text** for the Buildx log. Search temporarily expands collapsed steps. **Source** shows the saved Dockerfile when available. **History** compares up to 30 related runs.

**Build image** sends the selected directory to the active builder, subject to `.dockerignore`, and loads the result into Docker. Check the Dockerfile and the files you send, especially with a remote builder. See [Builds](builds.md) for data sources and [limits](builds.md#limits).

## Deleting resources

Check the context first. Select rows, click **Delete selected** and review the list before confirming. The header checkbox respects the current filter. Docker processes deletions one at a time. If a batch stops, refresh and check what remains.

| Section | What to check |
| --- | --- |
| Containers | Stop containers first. A Compose group includes matching rows even when collapsed. |
| Images | A filled dot means at least one container uses the image, even if stopped. Removing a tag can leave the image on disk. |
| Volumes | A filled dot indicates a mount, including on a stopped container. Yellow means usage is unknown. **Deleting a volume destroys its data.** |
| Builds | Only finished records with unambiguous IDs can be removed. Collapsing a group clears its selection. Images remain. |

In **Images** and **Volumes**, **Delete unused** skips resources still in use. Volumes with unknown usage or missing creation times are also skipped.

In **Disk Usage**, choose which categories to clean up. You can remove stopped containers, unused images, build cache and unused volumes. You can limit image cleanup to those Docker marks as `dangling`. **Volume cleanup includes unused named volumes.** Docker checks usage when the command runs. Other clients can change the result. Stopped containers are removed last, so their volumes and images may remain. Shared layers can make the space recovered differ from the estimate.

## Shortcuts

On a Mac, use **⌘** in place of **Ctrl**. **⌘W** closes the window.

| Keys | Action |
| --- | --- |
| Ctrl+K | Choose a Docker context |
| Ctrl+Enter | Expand or restore the details pane |
| Esc | Close search, a dialog or the details pane |
| Ctrl+F or `/` | Find text or focus the resource filter. Use `/` to open filters in the combined log. |
| Ctrl+T | Switch themes |
| F5 or Ctrl+R | Refresh |
| Ctrl with +, = or − | Adjust zoom by 10 percentage points |
| Ctrl+scroll or Ctrl+0 | Adjust zoom by 5 points or reset to 100% |

## Settings and rendering

Click the gear in the sidebar to open **Settings**. Choose a theme, refresh interval and whether to group containers by Compose project. **Save** applies the changes. **Esc** or a click outside the panel discards them.

Click the percentage at the bottom right to set zoom from 75% to 150%. Automatic refreshes of **Volumes** and **Disk Usage** run at most once every 30 seconds.

| Platform | Settings file |
| --- | --- |
| Windows | `%APPDATA%\container-viewer\settings.json` |
| macOS | `~/Library/Application Support/container-viewer/settings.json` |
| Linux | `$XDG_CONFIG_HOME/container-viewer/settings.json` or `~/.config/container-viewer/settings.json` |

The app uses FemtoVG when a separate OpenGL check finds hardware acceleration. It falls back to software if the check fails or takes longer than three seconds. On Linux, use one of these commands to check the renderer or force a backend for one launch.

```sh
container-viewer --probe-gpu
SLINT_BACKEND=winit-software container-viewer
SLINT_BACKEND=winit-femtovg container-viewer
```

## Building from source

See the [Windows](https://github.com/reclan/ContainerViewer/blob/v0.1.15/packaging/windows/README.md) and [macOS](https://github.com/reclan/ContainerViewer/blob/v0.1.15/packaging/macos/README.md) instructions. On Linux, use Rust 1.95 or later and a system linker. Run these commands in the repository root.

```sh
cargo test --locked
cargo build --release --locked
./target/release/container-viewer
```

To create a DEB in `target/`, install binutils and dpkg and run `./packaging/build-deb.sh`. For ARM64 cross-compilation, install `gcc-aarch64-linux-gnu` and `libc6-dev-arm64-cross`, then run these commands.

```sh
rustup target add aarch64-unknown-linux-gnu
./packaging/build-deb.sh arm64
```

For Ubuntu 24.04 compatibility, use target libraries from that release or earlier. The script reads the minimum glibc version from the binary.
