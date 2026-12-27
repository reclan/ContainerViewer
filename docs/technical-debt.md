# Technical debt

[Русский](technical-debt.ru.md) · [Platform adapters](providers.md)

## Closed in 0.1.12

- [Setup](../packaging/windows/installer.nsi) can resume an interrupted Windows installation in the same folder. A failure before extraction still allows a different empty folder.
- [Connection discovery](../src/docker/provider/windows.rs) keeps available connections visible if Windows or WSL discovery fails. The error includes the Ctrl+K shortcut.
- [Exec](../src/desktop/windows.rs) opens a Windows console with its own input and output, even when the app starts with redirected streams.
- [Exports](../src/platform/storage/windows/private.rs) remove the new file by handle if the permissions check fails. If removal fails, the error identifies the leftover file.
- [Preferences](../src/settings.rs) combine rapid edits, write in the background and flush the last change on exit. A failed write leaves the previous file intact.
- [Docker contexts](../src/docker/context.rs) retry endpoint discovery after a temporary failure. The delay grows from 5 seconds to at most one minute.
- [Combined logs](../src/logs/tails.rs) use up to four workers. Each takes the next container as soon as it finishes. The result keeps its original order and size limits.
- [Build logs](../src/logs.rs) compare plain text in the background and send only changes to the UI.

## Closed on review · Low

- File dialogs in `operations.rs` and `logs.rs` now go through `DesktopProvider`. Only the desktop module calls `rfd`.
- The macOS packaging script runs Cargo for both architectures before creating the DMG. Removing `--prebuilt` prevents stale binaries from disagreeing with the version or minimum OS in `Info.plist`.
- CLI tests check that the fake `docker` is executable before making any calls. On macOS this prevents fallback to a real Docker installation.
- Containers reuses unchanged port labels so identical rows no longer trigger a redraw on each refresh.
- Volumes updates sizes when the disk report succeeds even if Docker cannot read the engine status.
- After Docker reconnects, the first successful container list starts loading logs and sidebar counts even if the engine status is still updating.
- Volumes skips the preview when the mount check finishes first. A failed sidebar request keeps the last valid volume count until it expires. CPU and memory tooltips no longer show zero capacity while Docker is connecting.
- In Run container, pressing Enter in the image list keeps the current reference until you move to another item. Holding Enter in a single-line form no longer resubmits it after an error.
- Disk cleanup blocks Settings until you close the confirmation. At high zoom, the Delete button stays clear of the trash icon in the Builds table.
- In log display options, Shift+Tab starts at the last option. Clicking anywhere on a checkbox row toggles it.
- When logging is disabled, the container inspector hides log controls so the explanation fits even at 150% zoom.
- In the light theme, the current search match uses white text on amber. Dockerfile keywords on a highlighted error line use the error color.
