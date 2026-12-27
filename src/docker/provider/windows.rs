//! A WSL entry is a separate engine. Pin it in the worker snapshot like a
//! native context. Listing distributions must never boot one or run its CLI.
use super::{ContextList, DockerProvider, EnvFileProvider, storage};
use crate::docker::cli;
use anyhow::{Context, Result, ensure};
use std::{env, path::PathBuf, process::Command, sync::Arc};

// ':' cannot occur in a valid native context name.
const PREFIX: &str = "WSL: ";
const NO_CLI: &str = "Docker CLI not found. Press Ctrl+K to select WSL or add docker.exe to PATH.";

pub(super) struct Native;
impl DockerProvider for Native {
    fn command(&self) -> Result<Command> {
        // Do not search the working directory or a portable EXE's downloads folder.
        let paths = env::var_os("PATH").unwrap_or_default();
        let exe = env::split_paths(&paths)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("docker.exe"))
            .find(|exe| exe.is_file())
            .context(NO_CLI)?;
        Ok(Command::new(exe))
    }
}

// wsl.exe can produce UTF-16. Preserve the original bytes for the caller.
fn run_tool(command: Command, args: &[&str], seconds: u64) -> Result<Vec<u8>> {
    let (status, stdout, _) =
        cli::capture(command, args, seconds, std::process::Stdio::null(), || {
            false
        })?;
    ensure!(status.success(), "WSL command failed ({status}).");
    Ok(stdout)
}

fn wsl() -> Result<Option<Command>> {
    let root = PathBuf::from(env::var_os("SystemRoot").context("Windows directory not found")?);
    let exe = root.join(r"System32\wsl.exe");
    ensure!(exe.is_absolute(), "Invalid Windows directory.");
    Ok(exe.try_exists()?.then(|| Command::new(exe)))
}

fn valid_distro(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name
            .chars()
            .any(|c| c.is_control() || r#"/\:*?"<>|"#.contains(c))
        && !matches!(
            name.to_ascii_lowercase().as_str(),
            "docker-desktop" | "docker-desktop-data"
        )
}

fn distributions(raw: &[u8]) -> Result<Vec<String>> {
    // wsl --list writes UTF-16LE when redirected, except in UTF-8 mode.
    let text = if raw.starts_with(&[0xff, 0xfe]) || raw.contains(&0) {
        let (pairs, rest) = raw.as_chunks::<2>();
        ensure!(rest.is_empty(), "Incomplete WSL output");
        String::from_utf16(
            &pairs
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )?
    } else {
        std::str::from_utf8(raw)?.to_owned()
    };
    Ok(text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|name| valid_distro(name))
        .map(str::to_owned)
        .collect())
}

fn list_distributions() -> Result<Vec<String>> {
    // WSL is optional. A missing executable is normal on a Windows-only host.
    let Some(cmd) = wsl()? else {
        return Ok(Vec::new());
    };
    distributions(&run_tool(cmd, &["--list", "--quiet"], 6)?)
}

pub(super) fn contexts(native: Result<Vec<(String, String)>>) -> Result<ContextList> {
    merge_contexts(native, list_distributions())
}

fn merge_contexts(
    native: Result<Vec<(String, String)>>,
    distros: Result<Vec<String>>,
) -> Result<ContextList> {
    let (mut entries, distros, warning) = match (native, distros) {
        (Ok(entries), Ok(distros)) => (entries, distros, None),
        (Ok(entries), Err(_)) => {
            ensure!(
                !entries.is_empty(),
                "No Windows contexts found. Could not list WSL distributions. Press F5 to retry."
            );
            (
                entries,
                Vec::new(),
                Some(
                    "Could not list WSL distributions. Choose a Windows context or press F5 to retry.",
                ),
            )
        }
        (Err(error), Ok(distros)) => {
            if distros.is_empty() {
                return Err(error);
            }
            (
                Vec::new(),
                distros,
                Some(
                    "Windows contexts unavailable. Choose a WSL distribution or press F5 to retry.",
                ),
            )
        }
        (Err(error), Err(_)) => {
            anyhow::bail!("{error} Could not list WSL distributions. Press F5 to retry.")
        }
    };
    entries.extend(distros.into_iter().map(|name| {
        (
            format!("{PREFIX}{name}"),
            "Docker in WSL · default context".into(),
        )
    }));
    Ok(ContextList { entries, warning })
}

pub(super) fn alternative(name: &str) -> Result<Option<Arc<dyn DockerProvider>>> {
    let Some(distro) = name.strip_prefix(PREFIX) else {
        return Ok(None);
    };
    ensure!(valid_distro(distro), "Invalid WSL distribution");
    Ok(Some(Arc::new(Wsl { label: name.into() })))
}

struct Wsl {
    label: String,
}

impl Wsl {
    fn exec(&self) -> Result<Command> {
        let distro = &self.label[PREFIX.len()..];
        let mut cmd = wsl()?.context("WSL is not installed.")?;
        cmd.args(["--distribution", distro, "--cd", "~", "--exec"]);
        Ok(cmd)
    }
}

impl DockerProvider for Wsl {
    fn label(&self) -> Option<&str> {
        Some(&self.label)
    }
    fn env_file(&self) -> &'static dyn EnvFileProvider {
        storage::stdin_env()
    }
    fn command(&self) -> Result<Command> {
        let mut cmd = self.exec()?;
        // Use the Linux CLI without a shell. Clear forwarded overrides even when
        // the Windows user has added them to WSLENV.
        cmd.args([
            "/usr/bin/env",
            "-u",
            "DOCKER_HOST",
            "-u",
            "DOCKER_CONTEXT",
            "BUILDX_BUILDER=default",
            "docker",
            "--context",
            "default",
        ]);
        Ok(cmd)
    }

    fn build_path(&self, path: &str) -> Result<String> {
        let raw = run_tool(self.exec()?, &["wslpath", "-a", "-u", path], 10)?;
        let path = std::str::from_utf8(&raw)?.trim_end_matches(['\r', '\n']);
        ensure!(
            path.starts_with('/') && !path.contains(['\0', '\r', '\n']),
            "Folder is unavailable in WSL."
        );
        Ok(path.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_wsl_keeps_windows_connections_visible() {
        let native = vec![("work".into(), "ssh://host".into())];
        let none = merge_contexts(Ok(native.clone()), Ok(Vec::new())).unwrap();
        assert_eq!(none.entries, native);
        assert!(none.warning.is_none());
        let failed = merge_contexts(Ok(native.clone()), distributions(&[0xff, 0xfe, 0])).unwrap();
        assert_eq!(failed.entries, native);
        let warning = failed.warning.unwrap();
        assert!(warning.contains("WSL") && warning.contains("F5"));
        let both = merge_contexts(Ok(native), Ok(vec!["Ubuntu".into()])).unwrap();
        assert_eq!(both.entries[0].0, "work");
        assert_eq!(both.entries[1].0, "WSL: Ubuntu");
        assert!(both.warning.is_none());
    }

    #[test]
    fn missing_docker_keeps_wsl_selectable_and_explains_recovery() {
        let missing = || Err(anyhow::anyhow!(NO_CLI));
        let list = merge_contexts(missing(), Ok(vec!["Dev".into()])).unwrap();
        assert_eq!(list.entries[0].0, "WSL: Dev");
        assert!(list.warning.unwrap().contains("Choose a WSL distribution"));
        let error = merge_contexts(missing(), Err(anyhow::anyhow!("timeout")))
            .err()
            .unwrap();
        assert!(error.to_string().contains("Ctrl+K") && error.to_string().contains("F5"));
        assert!(merge_contexts(missing(), Ok(Vec::new())).is_err());
        assert!(merge_contexts(Ok(Vec::new()), Err(anyhow::anyhow!("timeout"))).is_err());
    }

    #[test]
    fn list_handles_both_wsl_encodings_and_omits_internals() {
        let names = "Ubuntu-24.04\r\ndocker-desktop\r\ndocker-desktop-data\r\nDev Linux\r\n";
        let raw: Vec<u8> = format!("\u{feff}{names}")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        for data in [names.as_bytes(), raw.as_slice()] {
            assert_eq!(distributions(data).unwrap(), ["Ubuntu-24.04", "Dev Linux"]);
        }
    }

    #[test]
    fn wsl_only_accepts_explicit_names() {
        assert!(alternative("WSL: --help").is_err());
        assert!(alternative("WSL: docker-desktop").is_err());
        assert!(alternative("desktop-linux").unwrap().is_none());
        let provider = alternative("WSL: Dev Linux").unwrap().unwrap();
        assert_eq!(provider.label(), Some("WSL: Dev Linux"));
    }
}
