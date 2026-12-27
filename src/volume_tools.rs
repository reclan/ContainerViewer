//! Explicitly confirmed copies through a temporary, network-disabled helper.
//! The destination archive is opened by this process, never mounted into Docker.
use crate::docker;
use anyhow::{Context, Result, anyhow, bail, ensure};
use container_viewer::{
    platform::storage,
    process::{Chunk, Job},
};
use serde_json::Value;
use std::{
    io::Write,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

const IMAGE: &str = "docker.io/library/alpine:3.22";
const OWNER: &str = "io.container-viewer.clone-id";
const HELPER: &str = "io.container-viewer.copy-id";
const COPY_TIMEOUT: Duration = Duration::from_secs(3600);

fn nonce() -> Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)?;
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

#[derive(Default)]
struct Diagnostics {
    message: Vec<u8>,
    line: Vec<u8>,
}

impl Diagnostics {
    const LIMIT: usize = 4096;

    // The helper's signal may straddle reads or follow a long image pull.
    // Keep scanning for whole lines even after the diagnostic buffer fills.
    fn push(&mut self, bytes: &[u8]) -> bool {
        let mut ready = false;
        for part in bytes.split_inclusive(|&b| b == b'\n') {
            let take = part.len().min(Self::LIMIT - self.line.len());
            self.line.extend_from_slice(&part[..take]);
            if part.ends_with(b"\n") {
                if matches!(
                    self.line.as_slice(),
                    b"viewer-ready\n" | b"viewer-ready\r\n"
                ) {
                    ready = true;
                } else {
                    self.flush_line();
                }
                self.line.clear();
            }
        }
        ready
    }

    fn flush_line(&mut self) {
        let take = self.line.len().min(Self::LIMIT - self.message.len());
        self.message.extend_from_slice(&self.line[..take]);
    }
}

fn execute(
    cmd: &mut Command,
    mut check: Option<&dyn Fn() -> Result<()>>,
    timeout: Duration,
) -> Result<()> {
    let startup = if check.is_some() {
        cmd.stdin(Stdio::piped());
        Duration::from_secs(600)
    } else {
        cmd.stdin(Stdio::null());
        timeout
    };
    let mut job = Job::spawn(cmd.stderr(Stdio::piped()), startup)?;
    let mut diagnostics = Diagnostics::default();
    let mut buffer = [0; 8192];
    while let Some(chunk) = job.read(&mut buffer, || false)? {
        match chunk {
            Chunk::Stderr(bytes) => {
                if diagnostics.push(bytes)
                    && let Some(check) = check.take()
                {
                    check()?;
                    job.take_stdin()
                        .context("Missing copy input")?
                        .write_all(b"start\n")?;
                    job.set_timeout(timeout);
                }
            }
            Chunk::Stdout(_) => bail!("Unexpected piped copy output"),
        }
    }
    diagnostics.flush_line();
    // With stderr closed, the helper can no longer signal readiness.
    ensure!(
        check.is_none(),
        "Docker copy failed before startup. {}",
        String::from_utf8_lossy(&diagnostics.message).trim()
    );
    let status = job.wait(|| false)?;
    ensure!(
        status.success(),
        "Docker copy failed ({status}). {}",
        String::from_utf8_lossy(&diagnostics.message).trim()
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
    let storage = storage::provider();
    let file = storage
        .create_archive(path)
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
    if result.is_err() {
        storage
            .discard_archive(&file, path)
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
        const CHILD: &str = "CONTAINER_VIEWER_COPY_TEST";
        if std::env::var_os(CHILD).is_some() {
            eprintln!("viewer-ready");
            let mut token = String::new();
            std::io::stdin().read_line(&mut token).unwrap();
            assert_eq!(token, "start\n");
            return;
        }
        let mut mock = Command::new(std::env::current_exe().unwrap());
        mock.args([
            "--exact",
            "volume_tools::tests::start_signal_requires_positive_verification",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .stdout(Stdio::null());
        execute(&mut mock, Some(&|| Ok(())), COPY_TIMEOUT).unwrap();
        let error =
            execute(&mut mock, Some(&|| bail!("lost ownership")), COPY_TIMEOUT).unwrap_err();
        assert_eq!(error.to_string(), "lost ownership");
        // A successful exit without the readiness signal is still an error.
        assert!(execute(mock.arg("--list"), Some(&|| Ok(())), COPY_TIMEOUT).is_err());
    }

    #[test]
    fn readiness_requires_a_complete_line_even_after_large_diagnostics() {
        let mut diagnostics = Diagnostics::default();
        assert!(!diagnostics.push(&[b'x'; Diagnostics::LIMIT * 3]));
        assert_eq!(diagnostics.line.len(), Diagnostics::LIMIT);
        assert!(!diagnostics.push(b"viewer-ready\nnot-viewer-ready\nviewer-"));
        assert!(!diagnostics.push(b"ready\r"));
        assert!(diagnostics.push(b"\nnew message\n"));
        assert_eq!(diagnostics.message.len(), Diagnostics::LIMIT);
    }

    #[test]
    #[cfg(unix)]
    fn closed_startup_pipe_fails_without_authorizing_the_copy() {
        let mut mock = Command::new("/bin/sh");
        mock.args(["-c", "echo failed >&2; exec 2>&-; exec sleep 5"]);
        let start = std::time::Instant::now();
        let error = execute(
            &mut mock,
            Some(&|| panic!("unexpected start")),
            COPY_TIMEOUT,
        )
        .unwrap_err();
        assert!(error.to_string().contains("before startup. failed"));
        assert!(start.elapsed() < Duration::from_secs(3));
    }

    #[test]
    #[cfg(unix)]
    fn inherited_stderr_cannot_keep_copy_open_past_deadline() {
        let mut mock = Command::new("/bin/sh");
        mock.args([
            "-c",
            r#"echo viewer-ready >&2; read -r token && [ "$token" = start ] || exit 1; sleep 2 &"#,
        ]);
        let error = execute(&mut mock, Some(&|| Ok(())), Duration::from_millis(100)).unwrap_err();
        assert!(error.to_string().contains("timed out"));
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
    #[cfg(unix)]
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
