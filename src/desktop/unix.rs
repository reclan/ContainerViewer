use super::DesktopProvider;
use crate::docker;
use anyhow::{Context, Result, bail};
use std::{
    env, io,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
};

pub(super) struct Desktop;

impl DesktopProvider for Desktop {
    fn register(&self) -> Result<()> {
        // Match the desktop file so compositors can identify the app and its icon.
        slint::set_xdg_app_id("container-viewer")?;
        Ok(())
    }

    fn config_dir(&self) -> Option<PathBuf> {
        env::var_os("XDG_CONFIG_HOME")
            .filter(|p| !p.is_empty())
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
    }

    fn probe_command(&self) -> io::Result<Command> {
        // Never activate the probe window or consume the main window's token.
        let mut cmd = Command::new("/proc/self/exe");
        cmd.env_remove("XDG_ACTIVATION_TOKEN")
            .env_remove("DESKTOP_STARTUP_ID");
        Ok(cmd)
    }

    fn open_port(&self, url: &str) -> bool {
        Command::new("xdg-open")
            .arg(url)
            .status()
            .is_ok_and(|s| s.success())
    }

    fn run_docker_in_terminal(&self, args: &[&str]) -> Result<ExitStatus> {
        let docker = docker::terminal_command()?;
        for (terminal, flag) in [
            ("xdg-terminal-exec", "--"),
            ("ptyxis", "--"),
            ("gnome-terminal", "--"),
            ("x-terminal-emulator", "-e"),
            ("konsole", "-e"),
            ("xterm", "-e"),
        ] {
            // The emulator creates the TTY. Pass arguments without invoking a host shell.
            let mut cmd = Command::new(terminal);
            for (key, value) in docker.get_envs() {
                if let Some(value) = value {
                    cmd.env(key, value);
                } else {
                    cmd.env_remove(key);
                }
            }
            let status = cmd
                .arg(flag)
                .arg(docker.get_program())
                .args(docker.get_args())
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            match status {
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                result => return result.with_context(|| format!("Cannot launch {terminal}")),
            }
        }
        bail!(
            "No supported desktop terminal was found. Install a terminal emulator to open a shell."
        )
    }
}
