# Platform adapters

[Русский](providers.ru.md) · [Technical debt](technical-debt.md)

The UI accesses the operating system through providers. Most are selected at compile time. Each Docker connection has its own CLI provider, so the Windows app can switch between the native CLI and WSL at runtime.

| Provider | Responsibility |
| --- | --- |
| [DesktopProvider](../src/desktop.rs) | Window controls, settings directory, GPU probe, browser, terminal and file dialogs. |
| [DockerProvider](../src/docker/provider.rs) | CLI discovery, connection label, build paths and delivery of environment variables. |
| [ProcessProvider](../src/process/provider.rs) | Start the CLI, read stdout and stderr, and stop a Unix process group or a Windows job. The shared [Job](../src/process.rs) enforces timeouts. |
| [StorageProvider and EnvFileProvider](../src/platform/storage.rs) | Create private exports, discard incomplete archives and manage Docker’s environment input. |
| [HostProvider](../src/telemetry.rs) | Report CPU and memory only when the engine runs on the host. On macOS, the app shows Docker’s container stats and omits Mac host metrics. |
| [ShortcutProvider](../src/zoom/shortcuts.rs) | Match Winit key events to Slint shortcut hints. Use Command on macOS and Control on Linux and Windows. |

## Adding a Docker operation

1. Capture `docker::snapshot()` before queuing work. Run every request in that operation inside `snapshot.run(...)`. A context switch takes effect only after the new engine responds.
2. Use `docker::command()` for the CLI. Take build paths and environment input from the same provider. WSL translates local paths with `wslpath` and passes variables over stdin.
3. Keep container and engine paths in their original format. Apply host conventions only to local files.
4. After cancellation, refresh before retrying. Stopping the local CLI can leave the operation running in WSL or on a remote engine.

For replaceable reads, keep a `docker::ReadSlot` in the view state. Call `replace()` before queuing the job and wrap the worker's read in `ticket.run(...)`. A new ticket cancels the previous CLI read, including nested inspection batches. Check the request revision when applying the result. Keep mutations, terminal launches and shared discovery outside the cancellation scope.

Keep OS-specific code in provider modules, platform tests, build scripts, packaging and executable metadata.

## Tests

Run on Linux, macOS or Windows.

```sh
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

The optional checks below read a live local engine with Buildx history support. They leave Docker resources and the default context unchanged.

On **Windows**, run the test in PowerShell. It checks the Windows CLI first. Set `CV_TEST_WSL` to also test a distribution. Use its actual name.

```powershell
$env:CV_TEST_WSL = 'Ubuntu-24.04'
cargo test --locked --test windows -- --ignored
```

On **macOS**, the test compares the active context before and after the requests.

```sh
cargo test --locked --test macos -- --ignored
```

To test Finder-style CLI discovery, run the test executable printed by Cargo with `--ignored` and `PATH=/usr/bin:/bin:/usr/sbin:/sbin`.
