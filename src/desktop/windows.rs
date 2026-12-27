use super::DesktopProvider;
use crate::docker;
use anyhow::{Context, Result, ensure};
use std::{
    env,
    ffi::OsStr,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::ExitStatusExt,
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::WAIT_OBJECT_0,
    System::Threading::{
        CREATE_NEW_CONSOLE, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, GetExitCodeProcess,
        INFINITE, PROCESS_INFORMATION, STARTUPINFOW, WaitForSingleObject,
    },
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
        console(docker::command()?.args(args)).context("Cannot open a terminal for Docker")
    }
}

fn wide(value: &OsStr) -> Result<Vec<u16>> {
    let mut value: Vec<_> = value.encode_wide().collect();
    ensure!(!value.contains(&0), "Unexpected NUL in Windows command");
    value.push(0);
    Ok(value)
}

// Windows passes one string to the program. Escape a run of backslashes
// before a literal or closing quote, leaving other path separators intact.
fn command_line(command: &Command) -> Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    const SLASH: u16 = b'\\' as u16;
    let mut line = Vec::new();
    for arg in std::iter::once(command.get_program()).chain(command.get_args()) {
        if !line.is_empty() {
            line.push(b' ' as u16);
        }
        line.push(QUOTE);
        let mut slashes = 0;
        for unit in arg.encode_wide() {
            if unit == QUOTE {
                line.extend(std::iter::repeat_n(SLASH, slashes + 1));
            }
            line.push(unit);
            slashes = if unit == SLASH { slashes + 1 } else { 0 };
        }
        line.extend(std::iter::repeat_n(SLASH, slashes));
        line.push(QUOTE);
    }
    ensure!(!line.contains(&0), "Unexpected NUL in terminal arguments");
    line.push(0);
    Ok(line)
}

// Preserve the provider's pinned Docker context, including explicit removals.
// Never put DOCKER_HOST or other environment values on the command line.
fn environment(command: &Command) -> Result<Vec<u16>> {
    let mut vars: Vec<_> = env::vars_os().collect();
    for (key, value) in command.get_envs() {
        vars.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
        if let Some(value) = value {
            vars.push((key.to_owned(), value.to_owned()));
        }
    }
    vars.sort_by_cached_key(|(key, _)| key.to_ascii_uppercase());
    let mut block = Vec::new();
    for (mut name, value) in vars {
        name.push("=");
        name.push(value);
        block.extend(wide(&name)?);
    }
    block.push(0);
    Ok(block)
}

fn console(command: &Command) -> Result<ExitStatus> {
    let exe = command.get_program();
    ensure!(Path::new(exe).is_absolute(), "Expected a full CLI path");
    let program = wide(exe)?;
    let mut line = command_line(command)?;
    let env = environment(command)?;
    let cwd = command
        .get_current_dir()
        .map(|p| wide(p.as_os_str()))
        .transpose()?;
    // With no STARTF_USESTDHANDLES or inherited handles, Windows connects
    // all three streams to the new console even when the viewer's are pipes.
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut child = PROCESS_INFORMATION::default();
    // SAFETY: All UTF-16 buffers live through CreateProcessW. The command
    // line is writable and the environment block ends in two NULs. Only a
    // successful call returns handles, each transferred to one OwnedHandle.
    unsafe {
        if CreateProcessW(
            program.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_NEW_CONSOLE | CREATE_UNICODE_ENVIRONMENT,
            env.as_ptr().cast(),
            cwd.as_ref().map_or(null(), |path| path.as_ptr()),
            &startup,
            &mut child,
        ) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        drop(OwnedHandle::from_raw_handle(child.hThread));
        let process = OwnedHandle::from_raw_handle(child.hProcess);
        let mut code = 0;
        if WaitForSingleObject(process.as_raw_handle(), INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process.as_raw_handle(), &mut code) == 0
        {
            return Err(io::Error::last_os_error().into());
        }
        Ok(ExitStatus::from_raw(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_and_wsl_arguments_and_context_are_preserved() -> Result<()> {
        let mut cmd = Command::new(r"C:\Program Files\Docker\docker.exe");
        cmd.args([
            "--distribution",
            "Dev Linux",
            "--exec",
            "docker",
            "exec",
            "-it",
            "--",
            "abc",
            "sh",
        ])
        .args(["", "путь", r#"a\"b"#, r"C:\path with spaces\"])
        .env_remove("path")
        .env("DOCKER_HOST", "tcp://test:2375")
        .env("BUILDX_BUILDER", "test");
        let line = command_line(&cmd)?;
        assert_eq!(
            String::from_utf16_lossy(&line[..line.len() - 1]),
            r#""C:\Program Files\Docker\docker.exe" "--distribution" "Dev Linux" "--exec" "docker" "exec" "-it" "--" "abc" "sh" "" "путь" "a\\\"b" "C:\path with spaces\\""#
        );
        let block = environment(&cmd)?;
        assert!(block.ends_with(&[0, 0]));
        let vars = String::from_utf16_lossy(&block).to_ascii_lowercase();
        let mut entries = vars.split('\0');
        assert!(!entries.clone().any(|entry| entry.starts_with("path=")));
        assert_eq!(
            entries
                .clone()
                .filter(|e| e.starts_with("docker_host="))
                .count(),
            1
        );
        assert!(entries.clone().any(|e| e == "docker_host=tcp://test:2375"));
        assert!(entries.any(|e| e == "buildx_builder=test"));
        assert!(command_line(cmd.arg("invalid\0argument")).is_err());
        Ok(())
    }

    #[test]
    #[ignore = "opens a Windows console, run with redirected standard streams"]
    fn exec_gets_console_streams() -> Result<()> {
        // Use a fixed OS tool as a console probe. No live Docker engine is needed.
        let shell = PathBuf::from(env::var_os("SystemRoot").unwrap())
            .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
        let mut probe = Command::new(shell);
        probe.args(["-NoProfile", "-NonInteractive", "-Command", r#"
            if ([Console]::IsInputRedirected -or [Console]::IsOutputRedirected -or [Console]::IsErrorRedirected) { exit 1 }
            if ($env:DOCKER_CONTEXT -ne 'test context') { exit 2 }
            exit 37
        "#]).env("DOCKER_CONTEXT", "test context");
        assert_eq!(console(&probe)?.code(), Some(37));
        Ok(())
    }
}
