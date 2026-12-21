//! Pin the CLI target selected when the session first connects. Another terminal
//! may change the user's default context at any time, even during confirmation.
use anyhow::{Context, Result, ensure};
use std::{env, ffi::OsString, process::Command, sync::Mutex};

#[derive(Clone)]
struct Target {
    context: Option<OsString>,
    host: Option<OsString>,
}

static SESSION: Mutex<Option<Target>> = Mutex::new(None);

impl Target {
    fn resolve(
        context: Option<OsString>,
        host: Option<OsString>,
        discover: impl FnOnce() -> Result<String>,
    ) -> Result<Self> {
        let mut context = context.filter(|s| !s.is_empty());
        let host = host.filter(|s| !s.is_empty());
        if context.is_none() && host.is_none() {
            let raw = discover().context("Cannot determine the active Docker context")?;
            let name = raw.trim_end_matches(['\r', '\n']);
            ensure!(
                !name.trim().is_empty() && !name.contains(['\0', '\n', '\r', '\u{fffd}']),
                "Docker did not return a valid context name"
            );
            context = Some(name.into());
        }
        Ok(Self { context, host })
    }

    fn apply(&self, mut command: Command) -> Command {
        // Preserve Docker's normal precedence when both were explicitly supplied.
        for (key, value) in [
            ("DOCKER_CONTEXT", &self.context),
            ("DOCKER_HOST", &self.host),
        ] {
            if let Some(value) = value {
                command.env(key, value);
            } else {
                command.env_remove(key);
            }
        }
        command
    }

    fn terminal(&self, terminal: &str, separator: &str) -> Command {
        // Some emulators delegate to an existing desktop process. Pass the target
        // directly to its Docker invocation as well as to the emulator's environment.
        let mut command = self.apply(Command::new(terminal));
        command.args([separator, "docker"]);
        if let Some(name) = &self.context {
            command.arg("--context").arg(name);
        } else if let Some(host) = &self.host {
            command.arg("--host").arg(host);
        }
        command
    }
}

fn session() -> Result<Target> {
    let mut target = SESSION.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(target) = &*target {
        return Ok(target.clone());
    }
    // Cache only successful discovery. A failed lookup never falls back to
    // default, and a subsequent refresh can retry if the CLI becomes available.
    let selected = Target::resolve(
        env::var_os("DOCKER_CONTEXT"),
        env::var_os("DOCKER_HOST"),
        super::cli::active_context,
    )?;
    *target = Some(selected.clone());
    Ok(selected)
}

pub fn command() -> Result<Command> {
    Ok(session()?.apply(Command::new("docker")))
}

pub fn terminal_command(terminal: &str, separator: &str) -> Result<Command> {
    Ok(session()?.terminal(terminal, separator))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    fn env_of<'a>(cmd: &'a Command, key: &str) -> Option<&'a OsStr> {
        cmd.get_envs().find(|(k, _)| *k == key).unwrap().1
    }

    #[test]
    fn context_does_not_follow_external_switches() {
        let target = Target::resolve(None, None, || Ok("session-a\n".into())).unwrap();
        let mut docker = Command::new("docker");
        docker.env("DOCKER_CONTEXT", "session-b");
        let docker = target.apply(docker);
        assert_eq!(
            env_of(&docker, "DOCKER_CONTEXT"),
            Some(OsStr::new("session-a"))
        );
        assert_eq!(env_of(&docker, "DOCKER_HOST"), None);
        let terminal = target.terminal("terminal", "--");
        assert!(
            terminal
                .get_args()
                .eq(["--", "docker", "--context", "session-a"])
        );
    }

    #[test]
    fn explicit_overrides_skip_discovery() {
        let host = OsString::from("unix:///tmp/engine.sock");
        let direct = Target::resolve(None, Some(host.clone()), || panic!()).unwrap();
        let terminal = direct.terminal("terminal", "-e");
        assert!(
            terminal
                .get_args()
                .eq(["-e", "docker", "--host", "unix:///tmp/engine.sock"])
        );
        let named =
            Target::resolve(Some("explicit".into()), Some(host.clone()), || panic!()).unwrap();
        let docker = named.apply(Command::new("docker"));
        assert_eq!(env_of(&docker, "DOCKER_HOST"), Some(host.as_os_str()));
        assert_eq!(
            env_of(&docker, "DOCKER_CONTEXT"),
            Some(OsStr::new("explicit"))
        );
    }

    #[test]
    fn fail_closed_on_discovery_error() {
        assert!(Target::resolve(None, None, || anyhow::bail!("CLI unavailable")).is_err());
        for bad in ["", "   ", "a\nb"] {
            assert!(Target::resolve(None, None, || Ok(bad.into())).is_err());
        }
    }
}
