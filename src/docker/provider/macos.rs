//! Finder starts applications without shell startup files. Keep CLI lookup
//! and Docker's search for plugins and credential helpers on the same PATH.
use super::{Command, Result};
use anyhow::Context;
use rustix::fs::{Access, access};
use std::{env, ffi::OsStr, path::PathBuf};

pub(super) fn command() -> Result<Command> {
    let path = env::var_os("PATH").unwrap_or_default();
    let home = env::var_os("HOME").map(PathBuf::from);
    let dirs = search_dirs(&path, home);
    let docker = dirs
        .iter()
        .map(|dir| dir.join("docker"))
        .find(|exe| exe.is_file() && access(exe, Access::EXEC_OK).is_ok())
        .context("Docker CLI not found. Install docker or add its directory to PATH.")?;
    let mut cmd = Command::new(docker);
    cmd.env("PATH", env::join_paths(dirs)?);
    Ok(cmd)
}

fn search_dirs(path: &OsStr, home: Option<PathBuf>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let defaults = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/Applications/Docker.app/Contents/Resources/bin",
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ];
    // Ignore empty and relative entries, including a relative HOME. A build
    // directory must never provide an implicit executable or credential helper.
    for dir in env::split_paths(path)
        .chain(home.map(|d| d.join(".docker/bin")))
        .chain(defaults.map(PathBuf::from))
    {
        if dir.is_absolute() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_paths_win_and_relative_directories_are_excluded() {
        let dirs = search_dirs(
            OsStr::new(".::/my cli/bin:relative:/opt/homebrew/bin"),
            Some("/Users/demo".into()),
        );
        assert_eq!(dirs[0], PathBuf::from("/my cli/bin"));
        assert_eq!(dirs[1], PathBuf::from("/opt/homebrew/bin"));
        assert_eq!(dirs[2], PathBuf::from("/Users/demo/.docker/bin"));
        assert!(dirs.iter().all(|dir| dir.is_absolute()));
        assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));
        assert!(dirs.contains(&PathBuf::from(
            "/Applications/Docker.app/Contents/Resources/bin"
        )));
    }
}
