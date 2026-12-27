use super::*;
use serde_json::json;

#[test]
fn units_and_timestamps() {
    assert_eq!(bytes("1.5GB (23%)"), 1_500_000_000);
    assert_eq!(bytes("45.5MiB"), 47_710_208);
    assert_eq!(bytes(" 84B "), 84);
    assert_eq!(bytes("N/A"), 0);
    assert_eq!(iso("0001-01-01T00:00:00Z"), "");
    assert_eq!(
        iso("2025-06-23 17:00:00.123456789 +0300 MSK"),
        "2025-06-23T14:00:00.123456789Z"
    );
    assert_eq!(iso("2025-06-23 17:00:00 +0300 MSK"), "2025-06-23T14:00:00Z");
}

#[test]
fn container_metadata_and_bindings() {
    let row = json!({
        "Id": "a12", "Name": "/app", "Image": "sha256:abc",
        "Config": {"Image":"app:latest", "Labels": {"com.docker.compose.project":"test", "com.docker.compose.service":"app"}},
        "State": {"Status":"running", "Health":{"Status":"healthy"}},
        "Mounts": [{"Type":"volume","Name":"cache","Destination":"/data","RW":true}],
        "NetworkSettings": {"Ports":{
            "8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"5000"},{"HostIp":"::1","HostPort":"5000"}],
            "3000/tcp": null
        }},
        "HostConfig": {"PortBindings":{"777/udp":[{"HostIp":"","HostPort":"777"}]}}
    });
    let app = container(&row, "Up 1 hour");
    assert_eq!(app.name, "app");
    assert_eq!(app.project, "test");
    assert_eq!(app.health, "healthy");
    assert!(app.mounts[0].rw);
    assert_eq!(app.ports.len(), 3);
    assert_eq!(app.ports[0].private, 8080);
    assert_eq!(app.ports[1].public, 5000);
    assert_eq!(app.ports[0].label(), "127.0.0.1:5000:8080");
    assert_eq!(app.ports[1].label(), "[::1]:5000:8080");
    assert_eq!(app.ports[2].label(), "3000/tcp");
    let mut stopped = row;
    stopped["State"]["Status"] = json!("exited");
    stopped["NetworkSettings"]["Ports"] = json!({});
    let configured = container_ports(&stopped);
    assert_eq!(configured[0].protocol, "udp");
    assert_eq!(configured[0].host, "0.0.0.0");
    assert_eq!(configured[0].label(), "777:777/udp");
}

#[test]
fn only_explicit_none_disables_container_logging() {
    for (driver, disabled) in [("none", true), ("local", false), ("loki", false)] {
        let row = json!({"HostConfig": {"LogConfig": {"Type": driver}}});
        let app = container(&row, "Up");
        assert_eq!(app.log_driver, driver);
        assert_eq!(app.logging_disabled(), disabled, "{driver}");
    }
    let app = container(&json!({}), "Up");
    assert!(app.log_driver.is_empty());
    assert!(!app.logging_disabled());
}

#[test]
fn exposed_ports_are_not_host_bindings() {
    let c = container(
        &json!({
            "State":{"Status":"running"},
            "Config":{"ExposedPorts":{"4317/tcp":{},"4318/tcp":{},"8125/udp":{}}},
            "NetworkSettings":{"Ports":{"4317/tcp":null,"8125/udp":[{"HostIp":"127.0.0.1","HostPort":"8125"}]}},
            "HostConfig":{"PortBindings":{"4317/tcp":[{"HostIp":"0.0.0.0","HostPort":"4317"}]}}
        }),
        "Up 2 hours",
    );
    assert!(c.published_tcp().is_none());
    assert!(
        c.ports
            .iter()
            .map(Port::label)
            .eq(["127.0.0.1:8125/udp", "4317/tcp", "4318/tcp"])
    );
    assert_eq!(c.ports[1].binding(), "4317/tcp");
}

#[test]
fn published_tcp_is_first_and_displays_the_correct_host() {
    let c = container(
        &json!({
            "State":{"Status":"running"},
            "Config":{"ExposedPorts":{"5432/tcp":{},"8080/tcp":{}}},
            "NetworkSettings":{"Ports":{
                "22/tcp":null,
                "5432/tcp":[{"HostIp":"127.0.0.1","HostPort":"5432"}],
                "8080/tcp":[{"HostIp":"0.0.0.0","HostPort":"8080"},{"HostIp":"::","HostPort":"8080"}],
                "8443/tcp":[{"HostIp":"::","HostPort":"443"}]
            }}
        }),
        "Up 1 hour",
    );
    let target = c.published_tcp().unwrap();
    assert_eq!(target.label(), "127.0.0.1:5432");
    assert_eq!(target.binding(), "127.0.0.1:5432:5432/tcp");
    assert_eq!(c.ports[1].label(), "8080:8080");
    assert_eq!(c.ports[2].label(), "8080:8080");
    assert_eq!(c.ports[2].binding(), "[::]:8080:8080/tcp");
    assert_eq!(c.ports[3].label(), "443:8443");
    assert_eq!(c.ports[4].label(), "22/tcp");
}

#[test]
fn missing_or_invalid_bindings_never_make_clickable_ports() {
    let c = container(
        &json!({
            "State":{"Status":"running"},
            "NetworkSettings":{"Ports":{
                "20/tcp":[{"HostPort":"0"}],
                "21/tcp":[{"HostPort":""}],
                "22/tcp":[{"HostIp":"badhost/path","HostPort":"22"}],
                "23/tcp":[{"HostPort":"99999"}],
                "0/tcp":null, "65536/udp":null, "bogus":null
            }}
        }),
        "Up",
    );
    assert!(c.published_tcp().is_none());
    assert!(
        c.ports
            .iter()
            .map(Port::label)
            .eq(["20/tcp", "21/tcp", "22/tcp", "23/tcp"])
    );
}

#[test]
fn exited_container_preserves_reported_exit_code_including_zero() {
    let mut row = json!({"State":{"Status":"exited"}});
    assert_eq!(container(&row, "Exited").exit_code, None);
    for code in [0, 1, 137] {
        row["State"]["ExitCode"] = json!(code);
        assert_eq!(container(&row, "Exited").exit_code, Some(code));
    }
}

#[test]
fn stats_preserve_cpu_and_binary_memory() {
    let stats = parse_stats(&json!({
        "ID":"8487", "CPUPerc":"133.85%", "MemUsage":"512MiB / 1GiB", "MemPerc":"50%",
        "NetIO":"100kB / 200B", "BlockIO":"1.25GB / 0B", "PIDs":"32"
    }));
    assert_eq!(stats.cpu, 133.85);
    assert_eq!((stats.memory, stats.limit), (512 << 20, 1 << 30));
    assert_eq!((stats.net_in, stats.net_out), (100_000, 200));
    assert_eq!((stats.block_in, stats.block_out), (1_250_000_000, 0));
    assert_eq!(stats.pids, 32);
}

#[test]
fn logs_merge_streams_without_losing_nanosecond_precision() {
    let lines = merge_logs(
        "2025-01-01T10:10:10.432100000Z one\n2025-01-01T10:10:10.432100002Z three\n",
        "2025-01-01T10:10:10.432100001Z   \x1b[31mtwo\x1b[0m\n",
    );
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[1].stream, "stderr");
    assert_eq!(lines[1].message, "  two");
    assert_eq!(lines[2].message, "three");
}

#[test]
fn disk_uses_engine_totals_and_deduplicates_image_layers() {
    let result = disk::categories(
        &[
            json!({"Type":"Images","Active":"1","TotalCount":"1","Size":"1GB","Reclaimable":"0B (0%)"}),
            json!({"Type":"Local Volumes","Active":"0","TotalCount":"0","Size":"0B","Reclaimable":"0B"}),
            json!({"Type":"Build Cache","Active":"0","TotalCount":"1","Size":"2GB","Reclaimable":"1GB (50%)"}),
        ],
        &json!({
            "Images":[
                {"ID":"abc","Repository":"app","Tag":"one","Containers":"1","Size":"1GB","SharedSize":"500MB"},
                {"ID":"abc","Repository":"app","Tag":"two","Containers":"1","Size":"1GB","SharedSize":"500MB"}
            ],
            "Volumes":null,
            "BuildCache":[{"ID":"def","InUse":"false","Size":"2GB","CacheType":"source.local"}]
        }),
    );
    assert_eq!(result[0].items.len(), 1);
    assert_eq!(result[0].items[0].name, "app:one, app:two");
    assert!(result[0].items[0].active);
    assert_eq!(result[0].items[0].shared_size, 500_000_000);
    assert!(result[1].items.is_empty());
    assert_eq!(result[2].reclaimable, 1_000_000_000);
    assert_eq!(result[2].items[0].name, "source.local");
}

#[test]
fn run_command_keeps_values_as_literal_arguments() {
    let options = RunOptions {
        image: "registry.local:3000/app:test".into(),
        name: "example".into(),
        ports: vec![
            RunPort {
                host: 8080,
                container: 80,
                protocol: "tcp".into(),
            },
            RunPort {
                host: 0,
                container: 53,
                protocol: "udp".into(),
            },
        ],
        env: vec!["GREETING=Hello, $HOME".into()],
        volumes: vec![RunVolume {
            name: "data".into(),
            destination: "/my data".into(),
            read_only: true,
        }],
        command: vec!["echo".into(), "hello && stop".into(), "--privileged".into()],
    };
    let args = actions::run_args(&options, "container.env").unwrap();
    assert_eq!(
        args,
        [
            "container",
            "run",
            "--detach",
            "--pull=never",
            "--name",
            "example",
            "--publish",
            "127.0.0.1:8080:80/tcp",
            "--publish",
            "127.0.0.1::53/udp",
            "--env-file",
            "container.env",
            "--mount",
            "type=volume,src=data,dst=/my data,readonly,volume-nocopy",
            "--",
            "registry.local:3000/app:test",
            "echo",
            "hello && stop",
            "--privileged",
        ]
    );
}

#[test]
fn native_env_file_is_literal_and_removed_on_success_and_error() {
    let options = RunOptions {
        image: "app".into(),
        env: vec!["DOCKER_HOST=secret".into(), "TEXT= a=b $HOME ☃ ".into()],
        command: vec!["--env-file".into(), "untouched".into()],
        ..Default::default()
    };
    for fail in [false, true] {
        let mut named_file = None;
        let mut called = false;
        let result = actions::with_env_file(
            &options,
            crate::platform::storage::native_env(),
            |args, stdin| {
                called = true;
                let index = args.iter().position(|s| *s == "--env-file").unwrap();
                let path = std::path::Path::new(args[index + 1]);
                assert!(!args.iter().any(|s| s.contains("DOCKER_HOST=secret")));
                assert!(args.ends_with(&["--", "app", "--env-file", "untouched"]));
                let contents = match stdin {
                    Some(input) => std::io::read_to_string(input)?,
                    None => {
                        assert!(path.is_absolute());
                        assert!(std::fs::OpenOptions::new().write(true).open(path).is_err());
                        assert!(std::fs::remove_file(path).is_err());
                        named_file = Some(path.to_owned());
                        std::fs::read_to_string(path)?
                    }
                };
                assert_eq!(contents, "DOCKER_HOST=secret\nTEXT= a=b $HOME ☃ \n");
                if fail {
                    anyhow::bail!("Mock CLI error")
                }
                Ok("container".into())
            },
        );
        assert!(called);
        assert_eq!(result.is_err(), fail);
        if let Some(path) = named_file {
            assert!(!path.try_exists().unwrap());
        }
    }
}

#[test]
fn refuse_flags_and_host_mounts() {
    assert!(identifier("--help", "container").is_err());
    assert!(image_ref("--privileged").is_err());
    assert!(image_ref("alpine; echo x").is_err());
    assert!(build_id("default/default/--all").is_err());
    assert_eq!(build_id("default/default/ref").unwrap(), "ref");
    let mut options = RunOptions {
        image: "app".into(),
        env: vec!["HOME".into()],
        ..Default::default()
    };
    assert!(actions::run_args(&options, "container.env").is_err());
    options.env = vec!["VAR=x\nHOME".into()];
    assert!(actions::run_args(&options, "container.env").is_err());
    options.env.clear();
    options.volumes.push(RunVolume {
        name: "/tmp".into(),
        destination: "/data".into(),
        read_only: true,
    });
    assert!(actions::run_args(&options, "container.env").is_err());
    options.volumes[0].name = "cache".into();
    options.volumes[0].destination = "/data,type=bind".into();
    assert!(actions::run_args(&options, "container.env").is_err());
}

#[test]
fn cleanup_commands_only_target_the_selected_category() {
    use actions::prune_args;
    assert_eq!(
        prune_args("containers").unwrap(),
        ["container", "prune", "--force"]
    );
    assert_eq!(
        prune_args("images").unwrap(),
        ["image", "prune", "--all", "--force"]
    );
    assert_eq!(
        prune_args("dangling").unwrap(),
        ["image", "prune", "--force"]
    );
    assert_eq!(
        prune_args("volumes").unwrap(),
        ["volume", "prune", "--all", "--force"]
    );
    assert_eq!(
        prune_args("cache").unwrap(),
        ["builder", "prune", "--all", "--force"]
    );
    assert!(prune_args("system").is_err());
}

#[test]
fn file_listing_keeps_linux_names_and_modes_on_every_host() {
    let files = files::parse_files(concat!(
        "-rw-r--r-- 7\0./.odd ' \" $(echo test)\nfilename\0",
        "drwxr-xr-x 512\0./folder\0",
        "lrwxrwxrwx 15\0./pointer\0",
    ))
    .unwrap();
    assert_eq!(files.len(), 3);
    assert!(files[0].is_dir);
    assert_eq!(files[0].name, "folder");
    assert_eq!(files[1].name, ".odd ' \" $(echo test)\nfilename");
    assert_eq!(files[1].size, 7);
    assert_eq!(files[2].mode, "lrwxrwxrwx");
    assert!(!files[2].is_dir);
}

#[test]
fn file_preview_limits_text_at_a_character_boundary() {
    let preview = files::preview("я".repeat(600_000)).unwrap();
    assert!(preview.len() <= 1024 * 1024);
    assert!(preview.ends_with("[Preview limited to 1 MiB]"));
    assert!(files::preview("binary\0file".into()).is_err());
    assert!(files::parse_files("").unwrap().is_empty());
}
