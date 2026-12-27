//! Black-box CLI contract tests. The child test process sees only a fake Docker
//! executable. No test mutates the parent environment or contacts a daemon.
#![cfg(unix)]

use container_viewer::docker::{self, RunOptions, RunPort, RunVolume};
use std::{
    env, fs,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::PathBuf,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

// Only shell builtins and /bin/sleep. Record NUL-delimited arguments so
// whitespace, empty arguments, and flag-like values can be checked byte for byte.
const FAKE: &str = r#"#!/bin/sh
set -eu
printf '%s\000' "$@" >> argv
case "$1" in
    buildx|builder) [ "$BUILDX_BUILDER" = "${DOCKER_CONTEXT:-default}" ] || exit 10 ;;
esac
if [ "$CONTAINER_VIEWER_CLI_TEST" = "switch_is_local_transactional_and_preserves_old_jobs" ]; then
    if [ -n "${DOCKER_CONTEXT:-}" ]; then
        [ -z "${DOCKER_HOST+x}" ] || exit 7
        engine=$DOCKER_CONTEXT
    else
        [ "$DOCKER_HOST" = "unix://$HOME/disabled.sock" ] || exit 8
        engine=host
    fi
    case "$1 $2" in
        'context ls') printf '%s\n' \
            '{"Name":"default","DockerEndpoint":"unix:///run/default.sock"}' \
            '{"Name":"other","DockerEndpoint":"ssh://user:secret@docker.example:22/private?token=hidden"}' \
            '{"Name":"offline","DockerEndpoint":"tcp://10.0.0.2:2376?token=hidden"}' \
            '{"Name":"--help","DockerEndpoint":"unix:///invalid"}' \
            '{"Name":"bad/name"}' '{"Name":""}' \
            '{"Name":"other","DockerEndpoint":"unix:///duplicate.sock"}' ;;
        'context inspect') printf '"unix:///run/%s.sock"\n' "$engine" ;;
        'info --format')
            if [ "$engine" = offline ]; then printf 'Disconnected\n' >&2; exit 1; fi
            printf '{"ServerVersion":"28","Name":"%s"}\n' "$engine" ;;
        'volume ls') printf 'a\n'; if [ "$engine" = other ]; then printf 'b\n'; fi ;;
        'buildx history') printf '{"ref":"%s/node/job"}\n' "$BUILDX_BUILDER" ;;
        *) exit 9 ;;
    esac
    exit 0
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "confirmation_stays_on_original_context" ]; then
    if [ "$1 $2" = "context show" ]; then
        if [ -f switched ]; then printf 'second\n'; else printf 'first\n'; fi
        exit 0
    fi
    [ "$DOCKER_CONTEXT" = "first" ] || exit 3
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "image_usage_counts_stopped_containers_by_full_id" ]; then
    case "$1 $2" in
        'image ls') printf '%s\n' \
            '{"ID":"sha256:abcdef0123451111","Repository":"app","Tag":"old","Containers":"N/A"}' \
            '{"ID":"sha256:abcdef0123451111","Repository":"mirror","Tag":"v1","Containers":"N/A"}' \
            '{"ID":"sha256:abcdef0123452222","Repository":"app","Tag":"latest","Containers":"N/A"}' \
            '{"ID":"sha256:abcdef0123453333","Containers":"3"}' ;;
        'container ls') printf 'abc Up\ndef Exited (0)\nghi Up\n' ;;
        'container inspect') printf '%s\n' '[
            {"Id":"abc","Image":"abcdef0123451111","State":{"Status":"running"}},
            {"Id":"def","Image":"sha256:abcdef0123451111","State":{"Status":"exited"},"Config":{"Image":"app:latest"}},
            {"Id":"ghi","Image":"sha256:abcdef0123453333","State":{"Status":"running"}}
        ]' ;;
        *) exit 9 ;;
    esac
    exit 0
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "image_usage_reuses_reported_counts_across_tags" ]; then
    [ "$1 $2" = "image ls" ] || exit 9
    printf '%s\n' '{"ID":"sha256:abc","Tag":"one","Containers":"N/A"}' \
        '{"ID":"sha256:abc","Tag":"two","Containers":2}' \
        '{"ID":"sha256:def","Containers":0}'
    exit 0
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "replacing_inventory_stops_pending_mount_lookup" ] && [ "$1 $2" = "container inspect" ]; then
    : > inspecting
    exec /bin/sleep 8
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "volume_preview_precedes_mounts_and_supersedes_pending_count" ]; then
    wait_for_preview() {
        attempts=0
        while [ ! -f preview ]; do
            [ "$attempts" -lt 150 ] || exit 9
            /bin/sleep 0.02
            attempts=$((attempts + 1))
        done
    }
    case "$1 $2" in
        'info --format') printf '{"ServerVersion":"28"}\n' ;;
        'volume ls')
            if [ ! -f counting ]; then
                : > counting
                wait_for_preview
                printf 'gone\n'
            fi
            printf 'db\n' ;;
        'volume inspect') printf '%s\n' '[{"Name":"db","Driver":"local","CreatedAt":"2026-01-02T03:04:05Z","Mountpoint":"/db","Scope":"local","Labels":{"com.docker.compose.project":"app"}}]' ;;
        'container ls') printf 'abc Exited (0)\n' ;;
        'container inspect')
            wait_for_preview
            printf '%s\n' '[{"Id":"abc","Name":"/worker","Mounts":[{"Type":"volume","Name":"db"}]}]' ;;
        *) exit 9 ;;
    esac
    exit 0
fi
if [ "$CONTAINER_VIEWER_CLI_TEST" = "volume_usage_checks_unknown_links_against_stopped_containers" ]; then
    case "$1 $2" in
        'volume ls') printf 'db\ndb_backup\n' ;;
        'system df')
            IFS= read -r fields < fields
            printf '{"Volumes":[{"Name":"db"%s},{"Name":"db_backup","Size":"2MB"%s}]}\n' "$fields" "$fields" ;;
        'volume inspect') printf '%s\n' '[{"Name":"db"},{"Name":"db_backup"}]' ;;
        'container ls') printf 'abc Exited (0)\n' ;;
        'container inspect')
            if [ -f denied ]; then printf 'Inspection denied\n' >&2; exit 1; fi
            printf '%s\n' '[{"Id":"abc","Name":"/old","State":{"Status":"exited"},"Mounts":[{"Type":"volume","Name":"db_backup"}]}]' ;;
        *) exit 9 ;;
    esac
    exit 0
fi
case "$1 $2" in
    'volume ls') printf 'external\n' ;;
    'system df') exit 1 ;;
    'volume inspect') printf '%s\n' '[{"Name":"external","Driver":"plugin"}]' ;;
    'container ls') printf 'abc Up\n' ;;
    'container inspect') printf '%s\n' '[{"Id":"abc","Mounts":[{"Name":"external","Type":"volume"},{"Name":"external","Type":"volume"}]}]' ;;
    'container run')
        while IFS= read -r entry; do printf '%s\n' "$entry" >> stdin; done
        printf 'done\n' ;;
    'buildx history')
        case "$3" in
            ls) printf '%s\n' '{"ref":"default/node/abc123","name":"app","status":"Completed","total_steps":4,"cached_steps":2}' ;;
            inspect) printf '%s\n' '{"Ref":"abc123","Status":"completed"}' ;;
            logs)
                if [ "$5" = rawjson ]; then
                    printf '%s\n' '{"vertexes":[{"digest":"v","name":"[build 1/1] RUN test","cached":true}]}' >&2
                else
                    printf '\033[32mfinished\033[0m\n' >&2
                fi ;;
            export) exit 2 ;;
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
        // On macOS an unusable executable would trigger Finder's CLI fallbacks.
        rustix::fs::access(cwd.join("docker"), rustix::fs::Access::EXEC_OK)
            .expect("the fake Docker CLI must be executable");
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
        .env("BUILDX_BUILDER", "unrelated-remote-builder")
        .env("HOME", dir)
        .env("PATH", env::join_paths([dir]).unwrap())
        .env(
            "DOCKER_HOST",
            if test == "confirmation_stays_on_original_context" {
                String::new()
            } else {
                format!("unix://{}/disabled.sock", dir.display())
            },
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
fn confirmation_stays_on_original_context() {
    isolated("confirmation_stays_on_original_context", || {
        assert!(docker::switch_context("").is_err());
        let volume = docker::inspect("volume", "external").unwrap();
        assert_eq!(volume["Name"], "external");
        invocation(&["context", "show", "volume", "inspect", "--", "external"]);
        fs::write("switched", "second").unwrap();
        changed(
            docker::remove_volume("external"),
            &["volume", "rm", "--", "external"],
        );
        changed(
            docker::prune("volumes"),
            &["volume", "prune", "--all", "--force"],
        );
    });
}

#[test]
fn switch_is_local_transactional_and_preserves_old_jobs() {
    isolated(
        "switch_is_local_transactional_and_preserves_old_jobs",
        || {
            assert!(docker::switch_context("--help").is_err());
            assert!(docker::switch_context("../secret").is_err());
            let contexts = docker::contexts().unwrap();
            assert_eq!(
                contexts,
                [
                    (String::new(), env::var("DOCKER_HOST").unwrap()),
                    ("default".into(), "unix:///run/default.sock".into()),
                    ("offline".into(), "tcp://10.0.0.2".into()),
                    ("other".into(), "ssh://docker.example".into())
                ]
            );
            invocation(&["context", "ls", "--format", "{{json .}}"]);
            let original = docker::info().unwrap();
            assert_eq!(original.context, docker::DIRECT_HOST_LABEL);
            assert_eq!(original.volume_count, Some(1));
            let build_ref = || docker::builds().unwrap().remove(0).ref_id;
            assert_eq!(build_ref(), "default/node/job");
            let pinned = docker::snapshot();
            let changed = pinned.run(|| docker::switch_context("other")).unwrap();
            assert_eq!(changed.name, "other");
            assert_eq!(changed.endpoint, "unix:///run/other.sock");
            assert_eq!(changed.volume_count, Some(2));
            assert!(docker::switch_context("offline").is_err());
            assert_eq!(docker::info().unwrap().name, "other");
            assert_eq!(build_ref(), "other/node/job");
            assert_eq!(pinned.run(build_ref), "default/node/job");
            let old = std::thread::spawn(move || pinned.run(docker::info))
                .join()
                .unwrap()
                .unwrap();
            assert_eq!(old.name, "host");
            assert_eq!(old.endpoint, original.endpoint);
            assert_eq!(old.volume_count, Some(1));
            let default = docker::switch_context("default").unwrap();
            assert_eq!(default.name, "default");
            assert_eq!(default.endpoint, "unix:///run/default.sock");
            assert_eq!(build_ref(), "default/node/job");
            let restored = docker::switch_context("").unwrap();
            assert_eq!(restored.endpoint, original.endpoint);
            assert_eq!(restored.name, "host");
            assert_eq!(env::var("DOCKER_HOST").unwrap(), original.endpoint);
            assert_eq!(
                env::var("BUILDX_BUILDER").unwrap(),
                "unrelated-remote-builder"
            );
            assert!(env::var_os("DOCKER_CONTEXT").is_none());
            let calls = fs::read_to_string("argv").unwrap();
            assert!(!calls.contains("context\0use\0"));
            fs::remove_file("argv").unwrap();
        },
    );
}

#[test]
fn checked_volume_removal_reinspects_before_deleting_by_name() {
    isolated(
        "checked_volume_removal_reinspects_before_deleting_by_name",
        || {
            let mut expected = docker::Volume {
                name: "external".into(),
                driver: "local".into(),
                links: Some(0),
                ..Default::default()
            };
            assert!(docker::remove_checked_volume(&expected).is_err());
            invocation(&["volume", "inspect", "--", "external"]);
            expected.driver = "plugin".into();
            changed(
                docker::remove_checked_volume(&expected),
                &[
                    "volume", "inspect", "--", "external", "volume", "rm", "--", "external",
                ],
            );
        },
    );
}

#[test]
fn volume_inventory_survives_unavailable_disk_usage() {
    isolated("volume_inventory_survives_unavailable_disk_usage", || {
        let volumes = docker::volumes().unwrap();
        assert_eq!(volumes.len(), 1);
        assert_eq!(volumes[0].name, "external");
        assert_eq!(volumes[0].links, Some(1));
        assert_eq!(volumes[0].size, None);
        invocation(&[
            "volume",
            "ls",
            "--quiet",
            "system",
            "df",
            "--verbose",
            "--format",
            "{{json .}}",
            "volume",
            "inspect",
            "--",
            "external",
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--format",
            "{{.ID}} {{.Status}}",
            "container",
            "inspect",
            "--",
            "abc",
        ]);
    });
}

#[test]
fn replacing_inventory_stops_pending_mount_lookup() {
    isolated("replacing_inventory_stops_pending_mount_lookup", || {
        let mut slot = docker::ReadSlot::default();
        let first = slot.replace();
        let started = Instant::now();
        let result = first.run(|| {
            docker::volume_inventory_with_preview(|_| {
                while !std::path::Path::new("inspecting").exists() {
                    assert!(started.elapsed() < Duration::from_secs(3));
                    std::thread::sleep(Duration::from_millis(10));
                }
                slot.replace();
            })
        });
        assert!(result.unwrap_err().to_string().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(5));
        let calls = fs::read_to_string("argv").unwrap();
        assert_eq!(calls.matches("container\0inspect\0").count(), 1);
        fs::remove_file("argv").unwrap();

        // Reuse this thread and Docker session after the cancelled request.
        assert_eq!(docker::builds().unwrap().len(), 1);
        invocation(&["buildx", "history", "ls", "--format", "json", "--no-trunc"]);
    });
}

#[test]
fn volume_preview_precedes_mounts_and_supersedes_pending_count() {
    isolated(
        "volume_preview_precedes_mounts_and_supersedes_pending_count",
        || {
            let sidebar = std::thread::spawn(docker::info);
            let started = Instant::now();
            while !std::path::Path::new("counting").exists() {
                assert!(started.elapsed() < Duration::from_secs(3));
                std::thread::sleep(Duration::from_millis(10));
            }
            let mut expected = docker::Volume {
                name: "db".into(),
                driver: "local".into(),
                created: "2026-01-02T03:04:05Z".into(),
                mountpoint: "/db".into(),
                scope: "local".into(),
                project: "app".into(),
                ..Default::default()
            };
            let inventory = docker::volume_inventory_with_preview(|preview| {
                assert_eq!(preview, std::slice::from_ref(&expected));
                assert!(!preview[0].batch_removable());
                fs::write("preview", "").unwrap();
            })
            .unwrap();
            expected.links = Some(1);
            expected.mounted_by = "worker".into();
            assert_eq!(inventory, [expected]);
            assert_eq!(sidebar.join().unwrap().unwrap().volume_count, Some(1));
            assert_eq!(docker::info().unwrap().volume_count, Some(1));
            let calls = fs::read_to_string("argv").unwrap();
            assert_eq!(calls.matches("volume\0ls\0").count(), 2);
            assert_eq!(calls.matches("volume\0inspect\0").count(), 1);
            assert_eq!(calls.matches("container\0ls\0").count(), 1);
            assert_eq!(calls.matches("container\0inspect\0").count(), 1);
            assert!(!calls.contains("system\0df\0"));
            fs::remove_file("argv").unwrap();
        },
    );
}

#[test]
fn volume_usage_checks_unknown_links_against_stopped_containers() {
    isolated(
        "volume_usage_checks_unknown_links_against_stopped_containers",
        || {
            let mut inventory = docker::volume_inventory().unwrap();
            assert_eq!(inventory[0].links, Some(0));
            assert_eq!(inventory[1].links, Some(1));
            assert_eq!(inventory[1].mounted_by, "old");
            assert!(inventory.iter().all(|v| v.size.is_none()));
            let calls = fs::read_to_string("argv").unwrap();
            assert!(!calls.contains("system\0df\0"));
            fs::remove_file("argv").unwrap();

            fs::write("fields", ",\"Links\":0\n").unwrap();
            docker::volume_usage().unwrap().apply(&mut inventory);
            assert_eq!(inventory[1].links, Some(1));
            assert_eq!(inventory[1].size, Some(2_000_000));
            invocation(&["system", "df", "--verbose", "--format", "{{json .}}"]);

            let args = [
                "volume",
                "ls",
                "--quiet",
                "system",
                "df",
                "--verbose",
                "--format",
                "{{json .}}",
                "volume",
                "inspect",
                "--",
                "db",
                "db_backup",
                "container",
                "ls",
                "--all",
                "--no-trunc",
                "--format",
                "{{.ID}} {{.Status}}",
                "container",
                "inspect",
                "--",
                "abc",
            ];
            for fields in [
                "",
                r#","Links":"N/A""#,
                r#","Links":null"#,
                r#","Links":-1"#,
                r#","Links":"-1""#,
            ] {
                fs::write("fields", format!("{fields}\n")).unwrap();
                let volumes = docker::volumes().unwrap();
                assert_eq!(volumes[0].links, Some(0));
                assert_eq!(volumes[1].links, Some(1));
                assert_eq!(volumes[1].mounted_by, "old");
                assert_eq!(volumes[1].size, Some(2_000_000));
                invocation(&args);
            }

            fs::write("denied", "").unwrap();
            let volumes = docker::volumes().unwrap();
            assert!(
                volumes
                    .iter()
                    .all(|v| v.links.is_none() && !v.batch_removable())
            );
            invocation(&args);
        },
    );
}

#[test]
fn image_usage_counts_stopped_containers_by_full_id() {
    isolated("image_usage_counts_stopped_containers_by_full_id", || {
        let images = docker::images().unwrap();
        assert_eq!(
            images.iter().map(|i| i.containers).collect::<Vec<_>>(),
            [2, 2, 0, 3]
        );
        invocation(&[
            "image",
            "ls",
            "--digests",
            "--no-trunc",
            "--format",
            "{{json .}}",
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--format",
            "{{.ID}} {{.Status}}",
            "container",
            "inspect",
            "--",
            "abc",
            "def",
            "ghi",
        ]);
    });
}

#[test]
fn image_usage_reuses_reported_counts_across_tags() {
    isolated("image_usage_reuses_reported_counts_across_tags", || {
        let images = docker::images().unwrap();
        assert_eq!(
            images.iter().map(|i| i.containers).collect::<Vec<_>>(),
            [2, 2, 0]
        );
        invocation(&[
            "image",
            "ls",
            "--digests",
            "--no-trunc",
            "--format",
            "{{json .}}",
        ]);
    });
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
            env: vec!["TEXT=--network=host $HOME".into(), "OTHER= a=b ".into()],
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
                "--env-file",
                "/dev/stdin",
                "--mount",
                "type=volume,src=cache,dst=/some path,readonly,volume-nocopy",
                "--",
                "app:latest",
                "--privileged",
                "",
                "$(echo hello)",
                "--",
            ],
        );
        assert_eq!(
            fs::read_to_string("stdin").unwrap(),
            "TEXT=--network=host $HOME\nOTHER= a=b \n"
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
        let steps = docker::build_steps::read(
            record,
            false,
            true,
            || false,
            |_| panic!("no live snapshots"),
        )
        .unwrap();
        assert_eq!(steps.cached, 1);
        invocation(&[
            "buildx",
            "history",
            "logs",
            "--progress",
            "rawjson",
            "--",
            "abc123",
        ]);
        // Older builders may allow inspect but not history export.
        let details = docker::build_details::build_details(reference, "", || false).unwrap();
        assert_eq!(details.meta.status, "completed");
        assert!(details.source.is_none() && !details.warning.is_empty());
        invocation(&[
            "buildx", "history", "inspect", "--format", "json", "--", "abc123", "buildx",
            "history", "export", "--", "abc123",
        ]);
        assert!(docker::build_logs_cancellable(reference, || true).is_err());
        assert!(!std::path::Path::new("argv").exists());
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
