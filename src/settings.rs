//! Keep the most recent preferences. Only the writer touches the file after startup.
use crate::{AppWindow, Theme, View, desktop, notice, zoom};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

#[derive(Serialize, Deserialize)]
struct Settings {
    dark: bool,
    grouped: bool,
    compact: bool,
    interval: i32,
    #[serde(default = "zoom::default_percent")]
    ui_zoom: i32,
}
fn prefs_path() -> Option<PathBuf> {
    let dir = desktop::provider().config_dir()?;
    Some(dir.join("container-viewer/settings.json"))
}

pub fn restore(ui: &AppWindow) -> i32 {
    let view = ui.global::<View>();
    let mut saved_zoom = zoom::default_percent();
    if let Some(p) = prefs_path()
        .and_then(|f| std::fs::read(f).ok())
        .and_then(|b| serde_json::from_slice::<Settings>(&b).ok())
    {
        saved_zoom = p.ui_zoom;
        ui.global::<Theme>().set_dark(p.dark);
        view.set_compact(p.compact);
        view.set_grouped(p.grouped);
        if matches!(p.interval, 0 | 2 | 5 | 10 | 30) {
            view.set_interval(p.interval);
        }
    }
    saved_zoom
}

fn capture(ui: &AppWindow) -> Settings {
    let view = ui.global::<View>();
    Settings {
        dark: ui.global::<Theme>().get_dark(),
        grouped: view.get_grouped(),
        compact: view.get_compact(),
        interval: view.get_interval(),
        ui_zoom: view.get_zoom(),
    }
}

// Stage in the same directory so replacement never exposes a truncated JSON file.
fn replace(path: &Path, write: impl FnOnce(&mut fs::File) -> io::Result<()>) -> io::Result<()> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    write(file.as_file_mut())?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

#[derive(Default, Clone)]
struct Pending(Arc<Mutex<Option<Settings>>>);

impl Pending {
    fn update(&self, prefs: Settings, wake: &mpsc::SyncSender<()>) {
        *self.0.lock().unwrap() = Some(prefs);
        // A queued wakeup already covers every edit up to the next take.
        let _ = wake.try_send(());
    }

    fn run(
        self,
        wake: mpsc::Receiver<()>,
        mut save: impl FnMut(Settings) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut result = Ok(());
        while wake.recv().is_ok() {
            // Disconnection ends the wait immediately on window close.
            while wake.recv_timeout(Duration::from_millis(250)).is_ok() {}
            let prefs = self.0.lock().unwrap().take();
            if let Some(prefs) = prefs {
                result = save(prefs);
            }
        }
        result
    }
}

pub fn watch(ui: &AppWindow) -> io::Result<thread::JoinHandle<io::Result<()>>> {
    let pending = Pending::default();
    let updates = pending.clone();
    let (wake, rx) = mpsc::sync_channel(1);
    let weak = ui.as_weak();
    ui.global::<View>().on_persist(move || {
        if let Some(ui) = weak.upgrade() {
            updates.update(capture(&ui), &wake);
        }
    });
    let path = prefs_path();
    let weak = ui.as_weak();
    thread::Builder::new()
        .name("settings".into())
        .spawn(move || {
            pending.run(rx, |prefs| {
                let Some(path) = &path else { return Ok(()) };
                let result = replace(path, |file| {
                    serde_json::to_writer_pretty(file, &prefs)?;
                    Ok(())
                });
                if let Err(error) = &result {
                    let message = format!("Could not save settings: {error}");
                    let _ = weak.upgrade_in_event_loop(move |ui| notice(&ui, &message, true));
                }
                result
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn old_settings_default_to_native_dpi() {
        let old = r#"{"dark":true,"grouped":true,"compact":false,"interval":5}"#;
        let mut prefs: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(prefs.ui_zoom, 100);
        prefs.ui_zoom = 125;
        let saved = serde_json::to_string(&prefs).unwrap();
        let prefs: Settings = serde_json::from_str(&saved).unwrap();
        assert_eq!(prefs.ui_zoom, 125);
        assert!(prefs.dark);
    }

    #[test]
    fn rapid_zoom_edits_flush_only_the_last_snapshot_at_shutdown() {
        let pending = Pending::default();
        let (tx, rx) = mpsc::sync_channel(1);
        for ui_zoom in 75..=150 {
            pending.update(
                Settings {
                    dark: true,
                    grouped: false,
                    compact: false,
                    interval: 5,
                    ui_zoom,
                },
                &tx,
            );
        }
        drop(tx);
        let mut saved = Vec::new();
        pending
            .run(rx, |prefs| {
                saved.push(prefs.ui_zoom);
                Ok(())
            })
            .unwrap();
        assert_eq!(saved, [150]);
    }

    #[test]
    fn a_failed_write_preserves_the_old_file_and_leaves_no_staging_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        replace(&path, |f| f.write_all(b"previous")).unwrap();
        let result = replace(&path, |f| {
            f.write_all(b"partial")?;
            Err(io::Error::other("write interrupted"))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&path).unwrap(), b"previous");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        replace(&path, |f| f.write_all(b"new")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}
