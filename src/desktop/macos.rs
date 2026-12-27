use super::DesktopProvider;
use crate::docker;
use anyhow::{Context, Result, ensure};
use std::{
    env, io,
    path::PathBuf,
    process::{Command, ExitStatus, Stdio},
    time::Duration,
};
use wait_timeout::ChildExt;

pub(super) struct Desktop;

impl DesktopProvider for Desktop {
    fn register(&self) -> Result<()> {
        // The bundle's Info.plist supplies the application identity and icon.
        Ok(())
    }

    fn config_dir(&self) -> Option<PathBuf> {
        env::home_dir()
            .filter(|home| home.is_absolute())
            .map(|home| home.join("Library/Application Support"))
    }

    fn native_window_controls(&self) -> bool {
        true
    }

    fn window_backend(&self) -> slint::BackendSelector {
        use slint::winit_030::winit::platform::macos::WindowAttributesExtMacOS;
        // Keep AppKit's close/minimize/full-screen buttons over our toolbar.
        slint::BackendSelector::new().with_winit_window_attributes_hook(|attrs| {
            attrs
                .with_fullsize_content_view(true)
                .with_titlebar_transparent(true)
                .with_title_hidden(true)
        })
    }

    fn probe_command(&self) -> io::Result<Command> {
        Ok(Command::new(env::current_exe()?))
    }

    fn probe_backend(&self) -> slint::BackendSelector {
        use slint::winit_030::winit::{
            event_loop::EventLoop,
            platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS},
        };
        // The probe is a short-lived helper, not a second application in the Dock.
        let mut builder = EventLoop::with_user_event();
        builder
            .with_activation_policy(ActivationPolicy::Accessory)
            .with_activate_ignoring_other_apps(false)
            .with_default_menu(false);
        slint::BackendSelector::new()
            .with_winit_event_loop_builder(builder)
            .with_winit_window_attributes_hook(|attrs| attrs.with_active(false))
    }

    fn open_port(&self, url: &str) -> bool {
        Command::new("/usr/bin/open")
            .arg(url)
            .status()
            .is_ok_and(|s| s.success())
    }

    fn run_docker_in_terminal(&self, args: &[&str]) -> Result<ExitStatus> {
        let mut child = terminal(&docker::terminal_command()?, args)?
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .context("Cannot start Terminal")?;
        // Wait only for the Apple event, never for the interactive shell.
        let result = child.wait_timeout(Duration::from_secs(60));
        if !matches!(result, Ok(Some(_))) {
            let _ = child.kill();
            let _ = child.wait();
        }
        let status =
            result?.context("Timed out opening Terminal. Check Automation in System Settings.")?;
        ensure!(
            status.success(),
            "Cannot open Terminal. Check System Settings → Privacy & Security → Automation."
        );
        Ok(status)
    }
}

// Keep AppleScript source constant. Terminal starts a fresh shell. Quote each
// word separately and never pass a command to an existing tab or its running app.
const OPEN_TERMINAL: &str = r#"
on run argv
    set commandLine to ""
    repeat with wordArg in argv
        set commandLine to commandLine & " " & quoted form of (wordArg as text)
    end repeat
    tell application id "com.apple.Terminal"
        do script commandLine
        activate
    end tell
end run
"#;

fn terminal(docker: &Command, args: &[&str]) -> Result<Command> {
    let mut cmd = Command::new("/usr/bin/osascript");
    cmd.args([
        "-e",
        OPEN_TERMINAL,
        "/usr/bin/env",
        "-u",
        "DOCKER_HOST",
        "-u",
        "DOCKER_CONTEXT",
    ]);
    // The pinned --context or --host comes from terminal_command. Forward
    // only configuration paths and TLS options, never other host credentials.
    let config = [
        "DOCKER_CONFIG",
        "DOCKER_CERT_PATH",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_API_VERSION",
    ];
    for key in config {
        cmd.args(["-u", key]);
    }
    let path = docker
        .get_envs()
        .find(|(key, _)| *key == "PATH")
        .and_then(|(_, value)| value)
        .context("Missing Docker search path")?;
    let mut search = std::ffi::OsString::from("PATH=");
    search.push(path);
    cmd.arg(search);
    for key in config.into_iter().chain(["HOME"]) {
        if let Some(mut value) = env::var_os(key) {
            // A new Terminal window may start in a different directory.
            if matches!(key, "DOCKER_CONFIG" | "DOCKER_CERT_PATH" | "HOME") && !value.is_empty() {
                value = std::path::absolute(value)?.into_os_string();
            }
            let mut pair = std::ffi::OsString::from(key);
            pair.push("=");
            pair.push(value);
            cmd.arg(pair);
        }
    }
    cmd.arg(docker.get_program())
        .args(docker.get_args())
        .args(args);
    // Terminal interprets control characters as keystrokes, even in quotes.
    ensure!(
        cmd.get_args().skip(2).all(|word| word
            .to_str()
            .is_some_and(|s| !s.chars().any(char::is_control))),
        "Terminal requires UTF-8 arguments without control characters."
    );
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_uses_fixed_script_and_only_the_selected_target() {
        let mut docker = Command::new("/Custom Docker/bin/docker");
        docker
            .env("PATH", "/Custom Docker/bin:/usr/bin")
            .env("DOCKER_HOST", "ssh://secret@ignored")
            .args(["--context", "prod'$(echo test)"]);
        let cmd = terminal(&docker, &["exec", "-it", "--", "abc", "sh"]).unwrap();
        assert_eq!(cmd.get_program(), "/usr/bin/osascript");
        let words: Vec<_> = cmd.get_args().map(|s| s.to_str().unwrap()).collect();
        assert_eq!(&words[..3], &["-e", OPEN_TERMINAL, "/usr/bin/env"]);
        assert!(words.contains(&"PATH=/Custom Docker/bin:/usr/bin"));
        assert!(!words.iter().any(|s| s.contains("secret@ignored")));
        assert!(words.ends_with(&[
            "/Custom Docker/bin/docker",
            "--context",
            "prod'$(echo test)",
            "exec",
            "-it",
            "--",
            "abc",
            "sh"
        ]));
        assert!(terminal(&docker, &["abc\nwhoami"]).is_err());
    }
}
