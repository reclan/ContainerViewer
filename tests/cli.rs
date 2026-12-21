//! Black-box CLI contract tests. The child test process sees only a fake Docker
//! executable. No test mutates the parent environment or contacts a daemon.
#![cfg(unix)]

use container_viewer::docker::{self, RunOptions, RunPort, RunVolume};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

// Shell builtins only. Record NUL-delimited arguments so whitespace, empty
// arguments, and values that look like flags can be checked byte for byte.
const FAKE: &str = r#"#!/bin/sh
set -eu
printf '%s\000' "$@" >> argv
case "$1 $2" in
    'buildx history')
        case "$3" in
            ls) printf '%s\n' '{"ref":"default/node/abc123","name":"app","status":"Completed","total_steps":4,"cached_steps":2}' ;;
            inspect) printf '%s\n' '{"Ref":"abc123","Status":"completed"}' ;;
            logs) printf '\033[32mfinished\033[0m\n' >&2 ;;
            rm) printf 'done\n' ;;
            *) exit 2 ;;
        esac ;;
    'volume rm')
        if [ "$4" = busy ]; then
            printf '\033[31mVolume in use\033[0m\n' >&2
            exit 1
        fi
        printf 'done\n' ;;
    *) printf 'done\n' ;;
esac
"#;

struct Sandbox(PathBuf);

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolated(test: &str, check: impl FnOnce()) {
    if env::var_os("CONTAINER_VIEWER_CLI_TEST").is_some() {
        let cwd = env::current_dir().unwrap();
        assert_eq!(env::var("CONTAINER_VIEWER_CLI_TEST").unwrap(), test);
        assert_eq!(
            env::var_os("PATH").unwrap(),
            env::join_paths([&cwd]).unwrap()
        );
        assert_eq!(fs::read_to_string("docker").unwrap(), FAKE);
        check();
        assert!(!cwd.join("argv").exists(), "unexpected Docker invocation");
        fs::write("passed", test).unwrap();
        return;
    }

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = env::temp_dir().join(format!("viewer-{test}-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir).unwrap();
    let sandbox = Sandbox(dir.canonicalize().unwrap());
    let dir = &sandbox.0;
    let executable = dir.join("docker");
    fs::write(&executable, FAKE).unwrap();
    fs::set_permissions(executable, fs::Permissions::from_mode(0o700)).unwrap();

    let result = Command::new(env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .current_dir(dir)
        .env_clear()
        .env("CONTAINER_VIEWER_CLI_TEST", test)
        .env("HOME", dir)
        .env("PATH", env::join_paths([dir]).unwrap())
        .env(
            "DOCKER_HOST",
            format!("unix://{}/disabled.sock", dir.display()),
        )
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    // A typo in --exact would otherwise silently run zero tests.
    assert_eq!(fs::read_to_string(dir.join("passed")).unwrap(), test);
}

fn invocation(expected: &[&str]) {
    let actual = fs::read_to_string("argv").unwrap();
    assert_eq!(actual.split_terminator('\0').collect::<Vec<_>>(), expected);
    fs::remove_file("argv").unwrap();
}

fn changed(result: anyhow::Result<String>, expected: &[&str]) {
    assert_eq!(result.unwrap(), "done");
    invocation(expected);
}

#[test]
fn container_lifecycle() {
    isolated("container_lifecycle", || {
        for action in ["start", "stop", "restart", "pause", "unpause"] {
            changed(
                docker::container_action("web-1", action),
                &["container", action, "--", "web-1"],
            );
        }
        changed(
            docker::container_action("web-1", "delete"),
            &["container", "rm", "--", "web-1"],
        );
    });
}

#[test]
fn image_and_volume_changes() {
    isolated("image_and_volume_changes", || {
        let image = "registry.example:5000/app:latest";
        changed(
            docker::pull_image(image),
            &["image", "pull", "--quiet", "--", image],
        );
        changed(
            docker::tag_image(image, "local:v1"),
            &["image", "tag", "--", image, "local:v1"],
        );
        changed(
            docker::remove_image("local:v1"),
            &["image", "rm", "--", "local:v1"],
        );
        changed(
            docker::create_volume("web_data"),
            &["volume", "create", "--", "web_data"],
        );
        changed(
            docker::remove_volume("web_data"),
            &["volume", "rm", "--", "web_data"],
        );
        let error = docker::remove_volume("busy").unwrap_err();
        assert_eq!(error.to_string(), "Volume in use");
        invocation(&["volume", "rm", "--", "busy"]);
    });
}

#[test]
fn run_keeps_arguments_after_image_literal() {
    isolated("run_keeps_arguments_after_image_literal", || {
        let options = RunOptions {
            image: "app:latest".into(),
            name: "demo".into(),
            ports: vec![RunPort {
                host: 8080,
                container: 80,
                protocol: "tcp".into(),
            }],
            env: vec!["TEXT=--network=host\n$HOME".into()],
            volumes: vec![RunVolume {
                name: "cache".into(),
                destination: "/some path".into(),
                read_only: true,
            }],
            command: vec![
                "--privileged".into(),
                "".into(),
                "$(echo hello)".into(),
                "--".into(),
            ],
        };
        changed(
            docker::run_image(&options),
            &[
                "container",
                "run",
                "--detach",
                "--pull=never",
                "--name",
                "demo",
                "--publish",
                "127.0.0.1:8080:80/tcp",
                "--env",
                "TEXT=--network=host\n$HOME",
                "--mount",
                "type=volume,src=cache,dst=/some path,readonly",
                "--",
                "app:latest",
                "--privileged",
                "",
                "$(echo hello)",
                "--",
            ],
        );
    });
}

#[test]
fn scoped_prune() {
    isolated("scoped_prune", || {
        changed(
            docker::prune("containers"),
            &["container", "prune", "--force"],
        );
        changed(
            docker::prune("images"),
            &["image", "prune", "--all", "--force"],
        );
        changed(docker::prune("dangling"), &["image", "prune", "--force"]);
        changed(
            docker::prune("volumes"),
            &["volume", "prune", "--all", "--force"],
        );
        changed(
            docker::prune("cache"),
            &["builder", "prune", "--all", "--force"],
        );
    });
}

#[test]
fn buildx_history_commands() {
    isolated("buildx_history_commands", || {
        let records = docker::builds().unwrap();
        invocation(&["buildx", "history", "ls", "--format", "json", "--no-trunc"]);
        let record = &records[0];
        assert_eq!((record.total_steps, record.cached_steps), (4, 2));
        let reference = &record.ref_id;
        assert_eq!(reference, "default/node/abc123");
        assert_eq!(
            docker::inspect("build", reference).unwrap()["Status"],
            "completed"
        );
        invocation(&[
            "buildx", "history", "inspect", "--format", "json", "--", "abc123",
        ]);
        assert_eq!(docker::build_logs(reference).unwrap(), "finished\n");
        invocation(&[
            "buildx",
            "history",
            "logs",
            "--progress",
            "plain",
            "--",
            "abc123",
        ]);
        changed(
            docker::remove_build(reference),
            &["buildx", "history", "rm", "--", "abc123"],
        );
    });
}

#[test]
fn invalid_targets_never_reach_cli() {
    isolated("invalid_targets_never_reach_cli", || {
        assert!(docker::container_action("--all", "delete").is_err());
        assert!(docker::container_action("web", "prune").is_err());
        assert!(docker::remove_image("--force").is_err());
        assert!(docker::pull_image("-a").is_err());
        assert!(docker::tag_image("app:latest", "--help").is_err());
        assert!(docker::create_volume("--driver=other").is_err());
        assert!(docker::remove_volume("-f").is_err());
        assert!(docker::prune("system").is_err());
        assert!(docker::remove_build("default/node/--all").is_err());
        assert!(
            docker::run_image(&RunOptions {
                image: "--privileged".into(),
                ..Default::default()
            })
            .is_err()
        );
    });
}

#[test]
fn build_requires_a_local_dockerfile() {
    isolated("build_requires_a_local_dockerfile", || {
        let dir = env::current_dir().unwrap();
        let path = dir.to_str().unwrap();
        assert!(docker::build_image(path, "app:latest").is_err());
        fs::write("Dockerfile", "FROM scratch\n").unwrap();
        assert!(docker::build_image(path, "--push").is_err());
        changed(
            docker::build_image(path, "app:latest"),
            &[
                "buildx",
                "build",
                "--load",
                "--progress=plain",
                "--tag",
                "app:latest",
                "--",
                path,
            ],
        );
    });
}
