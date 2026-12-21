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
const HELPER: &str = "io.container-viewer.copy-id";
const COPY_TIMEOUT: Duration = Duration::from_secs(3600);

fn nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:032x}", u128::from_le_bytes(bytes)))
}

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

fn helper(mut cmd: Command, name: &str, target: Option<&str>, token: &str) -> Result<Command> {
    valid(name)?;
    cmd.args([
        "run",
        "--rm",
        "--name",
        &format!("container-viewer-copy-{token}"),
        "--label",
        &format!("{HELPER}={token}"),
        // The tar archive is the attached stdout stream. It must never be
        // duplicated into the daemon's log files or an external log collector.
        "--log-driver=none",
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

fn execute(
    cmd: &mut Command,
    check: Option<&dyn Fn() -> Result<()>>,
    timeout: Duration,
) -> Result<()> {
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
        timeout
    } else {
        Duration::from_secs(30)
    };
    let status = job
        .0
        .wait_timeout(limit)?
        .context("Docker copy timed out")?;
    let message = diagnostics.join().unwrap_or_default();
    ensure!(
        status.success() && authorized,
        "Docker copy failed ({status}). {}",
        message.trim()
    );
    Ok(())
}

fn owned_helper_id<'a>(container: &'a Value, token: &str) -> Result<&'a str> {
    let id = container["Id"].as_str().unwrap_or_default();
    ensure!(
        container["Config"]["Labels"][HELPER] == token
            && container["Name"] == format!("/container-viewer-copy-{token}")
            && id.len() == 64
            && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "Cannot verify copy container ownership. No stop command was sent."
    );
    Ok(id)
}

// Killing a Docker CLI does not necessarily stop its daemon-side process.
// The unique name is only a lookup key. Stop by verified full ID to avoid
// accidentally stopping a different container that has since reused the name.
fn stop_helper(token: &str) -> Result<()> {
    let name = format!("container-viewer-copy-{token}");
    let absent = |e: &anyhow::Error| e.to_string().to_lowercase().contains("no such container");
    let container = match docker::inspect("container", &name) {
        Ok(v) => v,
        Err(e) if absent(&e) => return Ok(()),
        Err(e) => return Err(e),
    };
    let id = owned_helper_id(&container, token)?;
    match docker::container_action(id, "stop") {
        Ok(_) => Ok(()),
        Err(e) if absent(&e) => Ok(()), // --rm raced the stop
        Err(e) => Err(e),
    }
}

fn transfer(
    cmd: &mut Command,
    check: &dyn Fn() -> Result<()>,
    timeout: Duration,
    cleanup: impl FnOnce() -> Result<()>,
) -> Result<()> {
    if let Err(error) = execute(cmd, Some(check), timeout) {
        if let Err(stop) = cleanup() {
            bail!("{error:#}. Could not confirm the copy container stopped. {stop:#}");
        }
        return Err(error);
    }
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
    let token = nonce()?;
    let mut cmd = helper(docker::command()?, name, None, &token)?;
    let source = docker::inspect("volume", name)?;
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .context("Choose a new, writable archive path")?;
    let result = (|| -> Result<()> {
        cmd.stdout(file.try_clone()?);
        transfer(
            &mut cmd,
            &|| same_source(name, &source),
            COPY_TIMEOUT,
            || stop_helper(&token),
        )?;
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
    let helper_token = nonce()?;
    let mut cmd = helper(docker::command()?, name, Some(new_name), &helper_token)?;
    let source = docker::inspect("volume", name)?;
    match docker::inspect("volume", new_name) {
        Ok(_) => bail!("A volume named {new_name} already exists."),
        Err(e) if e.to_string().to_lowercase().contains("no such volume") => {}
        Err(e) => return Err(e),
    }

    // Docker volume create is idempotent. A successful return alone does not
    // establish that this request created the destination.
    let token = nonce()?;
    execute(
        docker::command()?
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
        Duration::from_secs(30),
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
    transfer(
        &mut cmd,
        &|| {
            same_source(name, &source)?;
            owned()
        },
        COPY_TIMEOUT,
        || stop_helper(&helper_token),
    )
    .map_err(|e| anyhow!("Clone failed. Check {new_name} for a partial copy. {e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn helper(name: &str, target: Option<&str>) -> Result<Command> {
        super::helper(Command::new("docker"), name, target, "test-id")
    }

    #[test]
    fn helper_never_mounts_host_paths_or_interpolates_names() {
        let cmd = helper("data_src", Some("data_copy")).unwrap();
        let args: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert!(args.contains(&"--rm"));
        assert!(args.contains(&"--log-driver=none"));
        assert!(
            args.windows(2)
                .any(|p| p == ["--name", "container-viewer-copy-test-id"])
        );
        assert!(
            args.windows(2)
                .any(|p| p == ["--label", "io.container-viewer.copy-id=test-id"])
        );
        assert!(args.windows(2).any(|p| p == ["--network", "none"]));
        assert!(args.contains(&"type=volume,src=data_src,dst=/source,readonly,volume-nocopy"));
        assert!(args.contains(&"type=volume,src=data_copy,dst=/target,volume-nocopy"));
        assert!(!COPY.contains("data_src") && !COPY.contains("data_copy"));
        assert!(!args.iter().any(|s| s.contains("type=bind")));
        let export = helper("data_src", None).unwrap();
        assert!(export.get_args().any(|s| s == "--log-driver=none"));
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
        execute(&mut mock, Some(&|| Ok(())), COPY_TIMEOUT).unwrap();
        let error =
            execute(&mut mock, Some(&|| bail!("lost ownership")), COPY_TIMEOUT).unwrap_err();
        assert_eq!(error.to_string(), "lost ownership");
        assert!(
            execute(
                &mut Command::new("/bin/true"),
                Some(&|| Ok(())),
                COPY_TIMEOUT
            )
            .is_err()
        );
    }

    #[test]
    fn stop_requires_a_verified_full_helper_id() {
        let id = "a".repeat(64);
        let mut container = serde_json::json!({
            "Id": id, "Name": "/container-viewer-copy-one",
            "Config": {"Labels": {"io.container-viewer.copy-id": "one"}}
        });
        assert_eq!(owned_helper_id(&container, "one").unwrap(), id);
        assert!(owned_helper_id(&container, "other").is_err());
        container["Config"]["Labels"][HELPER] = "other".into();
        assert!(owned_helper_id(&container, "one").is_err());
        container["Config"]["Labels"][HELPER] = "one".into();
        container["Id"] = "abc".into();
        assert!(owned_helper_id(&container, "one").is_err());
    }

    #[test]
    fn timed_out_copy_invokes_daemon_cleanup() {
        let mut mock = Command::new("/bin/sh");
        mock.args([
            "-c",
            "echo viewer-ready >&2; read -r answer; while :; do :; done",
        ]);
        let mut cleaned = false;
        let error = transfer(&mut mock, &|| Ok(()), Duration::from_millis(30), || {
            cleaned = true;
            Ok(())
        })
        .unwrap_err();
        assert!(error.to_string().contains("timed out"));
        assert!(cleaned);
    }
}
