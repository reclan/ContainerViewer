//! Explicitly confirmed copies through a temporary, network-disabled helper.
//! The destination archive is opened by this process, never mounted into Docker.
use crate::docker;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::Value;
use std::{
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};
use wait_timeout::ChildExt;

const IMAGE: &str = "docker.io/library/alpine:3.22";
const OWNER: &str = "io.container-viewer.clone-id";

// Wait for the desktop to verify the mounted volumes before writing anything.
// Docker holds the volumes in use throughout this check and the subsequent copy.
const COPY: &str = r#"
set -eu
echo viewer-ready >&2
read -r -t 90 answer && [ "$answer" = start ] || exit 1
if [ "$1" = export ]; then
    exec tar -cf - -C /source .
fi
for entry in /target/* /target/.[!.]* /target/..?*; do
    if [ -e "$entry" ] || [ -L "$entry" ]; then
        echo 'The destination is not empty.' >&2
        exit 1
    fi
done
set -o pipefail
tar -cf - -C /source . | tar -xkf - -C /target
"#;

fn valid(name: &str) -> Result<()> {
    ensure!(
        (2..=255).contains(&name.len())
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)),
        "Invalid Docker volume name."
    );
    Ok(())
}

fn helper(name: &str, target: Option<&str>) -> Result<Command> {
    valid(name)?;
    let mut cmd = Command::new("docker");
    cmd.args([
        "run",
        "--rm",
        "--interactive",
        "--quiet",
        "--network",
        "none",
        "--read-only",
        "--security-opt",
        "no-new-privileges",
        "--cap-drop",
        "ALL",
        "--cap-add",
        "DAC_OVERRIDE",
        "--mount",
    ])
    .arg(format!(
        "type=volume,src={name},dst=/source,readonly,volume-nocopy"
    ));
    if let Some(target) = target {
        valid(target)?;
        ensure!(name != target, "Choose a different name for the clone.");
        cmd.args([
            "--cap-add",
            "CHOWN",
            "--cap-add",
            "FOWNER",
            "--cap-add",
            "FSETID",
            "--mount",
        ])
        .arg(format!(
            "type=volume,src={target},dst=/target,volume-nocopy"
        ));
    }
    cmd.args([
        "--entrypoint",
        "/bin/sh",
        "--",
        IMAGE,
        "-c",
        COPY,
        "viewer",
        if target.is_some() { "clone" } else { "export" },
    ]);
    cmd.stdout(Stdio::null());
    Ok(cmd)
}

struct Job(Child);
impl Drop for Job {
    fn drop(&mut self) {
        // Close the gate on validation errors and reap the CLI on timeouts.
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn execute(cmd: &mut Command, check: Option<&dyn Fn() -> Result<()>>) -> Result<()> {
    let mut job = Job(cmd
        .stdin(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Cannot start Docker CLI")?);
    let stderr = job.0.stderr.take().unwrap();
    let (ready, gate) = mpsc::channel();
    let diagnostics = thread::spawn(move || {
        let mut message = String::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if line == "viewer-ready" {
                let _ = ready.send(());
            } else if message.len() < 4096 {
                message.push_str(&line);
                message.push('\n');
            }
        }
        message
    });
    let mut authorized = check.is_none();
    if let Some(check) = check {
        match gate.recv_timeout(Duration::from_secs(600)) {
            Ok(()) => {
                check()?;
                job.0.stdin.take().unwrap().write_all(b"start\n")?;
                authorized = true;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => bail!("Timed out starting the copy container."),
            Err(mpsc::RecvTimeoutError::Disconnected) => {} // Surface the CLI error below.
        }
    }
    let limit = if authorized && check.is_some() {
        3600
    } else {
        30
    };
    let status = job
        .0
        .wait_timeout(Duration::from_secs(limit))?
        .context("Docker copy timed out")?;
    let message = diagnostics.join().unwrap_or_default();
    ensure!(
        status.success() && authorized,
        "Docker copy failed ({status}). {}",
        message.trim()
    );
    Ok(())
}

fn same_source(name: &str, original: &Value) -> Result<()> {
    let mounted = docker::inspect("volume", name)?;
    ensure!(
        ["Name", "Driver", "CreatedAt", "Labels", "Options"]
            .iter()
            .all(|&k| original[k] == mounted[k]),
        "The source volume changed before the copy started."
    );
    Ok(())
}

pub fn export(name: &str, path: &Path) -> Result<()> {
    let mut cmd = helper(name, None)?;
    let source = docker::inspect("volume", name)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .context("Choose a new, writable archive path")?;
    let result = (|| -> Result<()> {
        cmd.stdout(file.try_clone()?);
        execute(&mut cmd, Some(&|| same_source(name, &source)))?;
        file.sync_all()?;
        let len = file.metadata()?.len();
        ensure!(
            len >= 1024 && len % 512 == 0,
            "Docker returned an incomplete tar archive."
        );
        Ok(())
    })();
    if result.is_err()
        && let (Ok(opened), Ok(current)) = (file.metadata(), path.symlink_metadata())
        && (opened.dev(), opened.ino()) == (current.dev(), current.ino())
    {
        fs::remove_file(path)
            .context("Export failed and the incomplete archive could not be removed")?;
    }
    result
}

pub fn clone_volume(name: &str, new_name: &str) -> Result<()> {
    let mut cmd = helper(name, Some(new_name))?;
    let source = docker::inspect("volume", name)?;
    match docker::inspect("volume", new_name) {
        Ok(_) => bail!("A volume named {new_name} already exists."),
        Err(e) if e.to_string().to_lowercase().contains("no such volume") => {}
        Err(e) => return Err(e),
    }

    // Docker volume create is idempotent. A successful return alone does not
    // establish that this request created the destination.
    let mut nonce = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut nonce)?;
    let token = format!("{:032x}", u128::from_le_bytes(nonce));
    execute(
        Command::new("docker")
            .args([
                "volume",
                "create",
                "--label",
                &format!("{OWNER}={token}"),
                "--",
                new_name,
            ])
            .stdout(Stdio::null()),
        None,
    )?;
    let owned = || {
        let v = docker::inspect("volume", new_name)?;
        ensure!(
            v["Labels"][OWNER] == token,
            "The destination belongs to another operation."
        );
        Ok(())
    };
    owned()?;
    execute(
        &mut cmd,
        Some(&|| {
            same_source(name, &source)?;
            owned()
        }),
    )
    .map_err(|e| anyhow!("Clone failed. Check {new_name} for a partial copy. {e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helper_never_mounts_host_paths_or_interpolates_names() {
        let cmd = helper("data_src", Some("data_copy")).unwrap();
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert!(args.contains(&"--rm"));
        assert!(args.windows(2).any(|p| p == ["--network", "none"]));
        assert!(args.contains(&"type=volume,src=data_src,dst=/source,readonly,volume-nocopy"));
        assert!(args.contains(&"type=volume,src=data_copy,dst=/target,volume-nocopy"));
        assert!(!COPY.contains("data_src") && !COPY.contains("data_copy"));
        assert!(!args.iter().any(|s| s.contains("type=bind")));
        let export = helper("data_src", None).unwrap();
        assert_eq!(export.get_args().filter(|s| *s == "--mount").count(), 1);
    }

    #[test]
    fn rejects_self_copy_flags_and_mount_options() {
        assert!(helper("source", Some("source")).is_err());
        for bad in ["", "--help", "/home", "vol,src=/tmp", "a$(whoami)", "a b"] {
            assert!(helper(bad, None).is_err());
            assert!(helper("source", Some(bad)).is_err());
        }
    }

    #[test]
    fn start_signal_requires_positive_verification() {
        let mut mock = Command::new("/bin/sh");
        mock.args([
            "-c",
            "echo viewer-ready >&2; read -r token && [ \"$token\" = start ]",
        ]);
        execute(&mut mock, Some(&|| Ok(()))).unwrap();
        let error = execute(&mut mock, Some(&|| bail!("lost ownership"))).unwrap_err();
        assert_eq!(error.to_string(), "lost ownership");
        assert!(execute(&mut Command::new("/bin/true"), Some(&|| Ok(()))).is_err());
    }
}
