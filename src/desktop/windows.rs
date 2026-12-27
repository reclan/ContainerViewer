use super::DesktopProvider;
use crate::docker;
use anyhow::{Context, Result};
use std::{
    env, io,
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Command, ExitStatus},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    System::Threading::CREATE_NEW_CONSOLE,
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
};

pub(super) struct Desktop;

impl DesktopProvider for Desktop {
    fn register(&self) -> Result<()> {
        // Windows reads the application identity and icon from executable resources.
        Ok(())
    }

    fn config_dir(&self) -> Option<PathBuf> {
        ["APPDATA", "LOCALAPPDATA"]
            .into_iter()
            .filter_map(env::var_os)
            .map(PathBuf::from)
            .find(|path| path.is_absolute())
    }

    fn probe_command(&self) -> io::Result<Command> {
        Ok(Command::new(env::current_exe()?))
    }

    fn open_port(&self, url: &str) -> bool {
        let wide: Vec<_> = url.encode_utf16().chain([0]).collect();
        // SAFETY: The UTF-16 URL stays alive for the call and is NUL-terminated.
        // All optional arguments are null.
        let result = unsafe {
            ShellExecuteW(
                null_mut(),
                null(),
                wide.as_ptr(),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        result as isize > 32
    }

    fn run_docker_in_terminal(&self, args: &[&str]) -> Result<ExitStatus> {
        // Give the CLI its own TTY. Do not route the arguments through cmd.exe
        // or PowerShell, even when the selected Docker CLI lives in WSL.
        docker::command()?
            .args(args)
            .creation_flags(CREATE_NEW_CONSOLE)
            .status()
            .context("Cannot open a terminal for Docker")
    }
}
