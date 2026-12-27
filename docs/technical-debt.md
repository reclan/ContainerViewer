# Technical debt

[Русский](technical-debt.ru.md) · [Platform adapters](providers.md)

## Open · Windows x64 · Low

| Area | Issue | How to verify a fix |
| --- | --- | --- |
| [Installer](../packaging/windows/installer.nsi) | An interrupted first install can leave files behind before the installer registers the directory. A retry then rejects the nonempty directory. | Interrupt extraction and retry in the same directory. Check that setup restores its own files and leaves unrelated files alone. |
| [WSL discovery](../src/docker/provider/windows.rs) and [contexts](../src/docker/context.rs) | If WSL discovery fails, the list may show only Windows contexts. If `docker.exe` is missing, a context error can hide the Ctrl+K hint. | Test each failure separately. Keep available connections visible and explain how to select one. |
| [Exec](../src/desktop/windows.rs) | If the app starts with redirected streams, Exec may inherit them. | Launch from Start and again with stdin, stdout and stderr redirected. Verify interactive input and output in a separate terminal with `docker exec -it`. |
| [Export permissions](../src/platform/storage/windows/private.rs) | If the filesystem cannot enforce the required permissions, a failed access check can leave an empty file that blocks a retry at the same path. No data is written. | Simulate an ACL check failure. Delete the newly created file by handle when possible, or warn the user that the file remains. |

## Open · All platforms · Low

- [Zoom](../src/zoom.rs) writes settings on the UI thread for each step. Combine rapid changes and flush the final value on exit. Check that the previous file survives a failed write.
- [Docker contexts](../src/docker/context.rs) can cache a fallback endpoint after a temporary inspect failure. Retry with backoff and verify recovery without switching contexts.
- [Combined logs](../src/logs.rs) wait for the slowest container in each batch of four. Test a slow source alongside fast ones before switching to a queue with four workers. Keep the ordering and memory limits.
- [Build logs](../src/logs.rs) still compare the full plain text on the UI thread. Measure input latency during long builds and move the comparison to the producer if needed.

## Closed on review · Low

- File dialogs in `operations.rs` and `logs.rs` now go through `DesktopProvider`. Only the desktop module calls `rfd`.
- The macOS packaging script runs Cargo for both architectures before creating the DMG. Removing `--prebuilt` prevents stale binaries from disagreeing with the version or minimum OS in `Info.plist`.
- CLI tests check that the fake `docker` is executable before making any calls. On macOS this prevents fallback to a real Docker installation.
- Containers reuses unchanged port labels so identical rows no longer trigger a redraw on each refresh.
- Volumes updates sizes when the disk report succeeds even if Docker cannot read the engine status.
- After Docker reconnects, the first successful container list starts loading logs and sidebar counts even if the engine status is still updating.
- Volumes skips the preview when the mount check finishes first. A failed sidebar request keeps the last valid volume count until it expires. CPU and memory tooltips no longer show zero capacity while Docker is connecting.
