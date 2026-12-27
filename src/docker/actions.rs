use super::{
    RunOptions,
    cli::{build_id, identifier, image_ref, run, run_with_stdin},
};
use crate::platform::storage::{EnvFile, EnvFileProvider};
use anyhow::{Result, bail, ensure};
use regex::Regex;
use std::{fs::File, sync::LazyLock};

fn change(args: &[&str], timeout: u64) -> Result<String> {
    let output = run(args, timeout)?;
    let message = if output.stdout.is_empty() {
        output.stderr
    } else {
        output.stdout
    };
    Ok(message.trim().to_owned())
}

pub fn container_action(id: &str, action: &str) -> Result<String> {
    let command = match action {
        "start" | "stop" | "restart" | "pause" | "unpause" => action,
        "delete" => "rm", // The daemon refuses to remove a running container.
        _ => bail!("Unknown container action."),
    };
    change(
        &["container", command, "--", identifier(id, "container")?],
        120,
    )
}

pub fn pull_image(image: &str) -> Result<String> {
    change(&["image", "pull", "--quiet", "--", image_ref(image)?], 1800)
}

pub fn remove_image(image: &str) -> Result<String> {
    change(&["image", "rm", "--", image_ref(image)?], 120)
}

pub fn tag_image(image: &str, tag: &str) -> Result<String> {
    change(
        &["image", "tag", "--", image_ref(image)?, image_ref(tag)?],
        120,
    )
}

pub fn create_volume(name: &str) -> Result<String> {
    change(
        &["volume", "create", "--", identifier(name, "volume")?],
        120,
    )
}

pub fn remove_volume(name: &str) -> Result<String> {
    change(&["volume", "rm", "--", identifier(name, "volume")?], 120)
}

// A different client may reuse a name while earlier removals are running.
pub fn remove_checked_volume(expected: &super::Volume) -> Result<String> {
    ensure!(
        expected.links == Some(0),
        "Volume usage is unknown or the volume is in use."
    );
    let row = super::inspect("volume", &expected.name)?;
    ensure!(
        expected.same_volume(&super::disk::volume_metadata(&row)),
        "Volume metadata changed. Refresh the list and review the selection."
    );
    remove_volume(&expected.name)
}

pub fn remove_build(ref_id: &str) -> Result<String> {
    change(&["buildx", "history", "rm", "--", build_id(ref_id)?], 120)
}

pub(super) fn run_args(options: &RunOptions, env_path: &str) -> Result<Vec<String>> {
    static ENV: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[a-zA-Z_][0-9a-zA-Z_]*=").unwrap());
    let mut args: Vec<String> = ["container", "run", "--detach", "--pull=never"]
        .map(str::to_owned)
        .to_vec();
    if !options.name.is_empty() {
        args.extend([
            "--name".into(),
            identifier(&options.name, "container")?.into(),
        ]);
    }
    for port in &options.ports {
        ensure!(
            port.container > 0,
            "Provide a container port from 1 to 65535."
        );
        let protocol = match port.protocol.as_str() {
            "" => "tcp",
            value @ ("tcp" | "udp" | "sctp") => value,
            _ => bail!("Invalid port protocol."),
        };
        let host = if port.host == 0 {
            String::new()
        } else {
            port.host.to_string()
        };
        args.extend([
            "--publish".into(),
            format!("127.0.0.1:{host}:{}/{protocol}", port.container),
        ]);
    }
    for entry in &options.env {
        // A bare key would inherit the desktop process's environment.
        ensure!(
            ENV.is_match(entry) && !entry.contains(['\0', '\n', '\r']),
            "Environment entries must use KEY=value."
        );
    }
    if !options.env.is_empty() {
        args.extend(["--env-file".into(), env_path.into()]);
    }
    for volume in &options.volumes {
        let name = identifier(&volume.name, "volume")?;
        let path = &volume.destination;
        ensure!(
            path.starts_with('/') && path.len() > 1 && !path.contains([',', '"', '\0', '\r', '\n']),
            "Provide an absolute container directory for the volume."
        );
        let mode = if volume.read_only {
            ",readonly,volume-nocopy"
        } else {
            ""
        };
        args.extend([
            "--mount".into(),
            format!("type=volume,src={name},dst={path}{mode}"),
        ]);
    }
    // The image and container argv must never be interpreted as Docker options.
    args.extend(["--".into(), image_ref(&options.image)?.into()]);
    ensure!(
        !options.command.iter().any(|s| s.contains('\0')),
        "Invalid container command."
    );
    args.extend_from_slice(&options.command);
    Ok(args)
}

// Keep values out of argv and do not inject them into the CLI environment
// (DOCKER_HOST could change the target). Validate before writing any values.
pub(super) fn with_env_file(
    options: &RunOptions,
    provider: &dyn EnvFileProvider,
    run: impl FnOnce(&[&str], Option<File>) -> Result<String>,
) -> Result<(String, bool)> {
    let file = (!options.env.is_empty())
        .then(|| provider.create())
        .transpose()?;
    let path = file
        .as_ref()
        .map(EnvFile::path)
        .transpose()?
        .unwrap_or_default();
    let args = run_args(options, path)?;
    let argv = args.iter().map(String::as_str).collect::<Vec<_>>();
    match file {
        Some(file) => file.with_input(&options.env, |stdin| run(&argv, stdin)),
        None => run(&argv, None).map(|id| (id, false)),
    }
}

pub fn run_image(options: &RunOptions) -> Result<String> {
    Ok(run_image_with_warning(options)?.0)
}

pub fn run_image_with_warning(options: &RunOptions) -> Result<(String, Option<&'static str>)> {
    let (id, cleanup_failed) = with_env_file(
        options,
        super::context::provider().env_file(),
        |argv, stdin| match stdin {
            Some(input) => Ok(run_with_stdin(argv, 120, input)?.stdout.trim().to_owned()),
            None => change(argv, 120),
        },
    )?;
    Ok((
        id,
        cleanup_failed.then_some("Do not run again. Temporary environment file cleanup failed."),
    ))
}

pub(super) fn prune_args(kind: &str) -> Result<&'static [&'static str]> {
    Ok(match kind {
        "containers" => &["container", "prune", "--force"],
        "images" => &["image", "prune", "--all", "--force"],
        "dangling" => &["image", "prune", "--force"],
        "volumes" => &["volume", "prune", "--all", "--force"],
        "cache" => &["builder", "prune", "--all", "--force"],
        _ => bail!("Unknown cleanup category."),
    })
}

pub fn prune(kind: &str) -> Result<String> {
    change(prune_args(kind)?, 900)
}

/// Build only from an explicitly selected local directory. Pass no SSH forwarding,
/// credentials or additional build secrets to the builder.
pub fn build_image(directory: &str, tag: &str) -> Result<String> {
    let context = std::path::Path::new(directory);
    ensure!(
        context.is_absolute() && context.is_dir(),
        "The build context must be a local directory."
    );
    ensure!(
        context.join("Dockerfile").is_file() || context.join("dockerfile").is_file(),
        "No Dockerfile was found in this directory."
    );
    let mut args = vec!["buildx", "build", "--load", "--progress=plain"];
    if !tag.is_empty() {
        args.extend(["--tag", image_ref(tag)?]);
    }
    let directory = super::context::provider().build_path(directory)?;
    args.extend(["--", &directory]);
    change(&args, 7200)
}
