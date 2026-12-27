//! Pin the CLI target selected when the session first connects. Another terminal
//! may change the user's default context at any time, even during confirmation.
use super::cli::{self, Fields};
use super::provider::{self as providers, DockerProvider};
use anyhow::{Context, Result, ensure};
use regex::Regex;
use std::{
    cell::RefCell,
    env,
    ffi::OsString,
    process::Command,
    sync::{Arc, LazyLock, Mutex, Weak},
    time::{Duration, Instant},
};

// Distinguish a direct host from a named context literally called DOCKER_HOST.
pub const DIRECT_HOST_LABEL: &str = "DOCKER_HOST (env)";

#[derive(Clone)]
struct Target {
    context: Option<OsString>,
    host: Option<OsString>,
}

struct Session {
    provider: Arc<dyn DockerProvider>,
    target: Mutex<Option<Target>>,
    endpoint: Mutex<Endpoint>,
    volume_count: super::disk::VolumeCount,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            provider: providers::native(),
            target: Mutex::default(),
            endpoint: Mutex::default(),
            volume_count: Default::default(),
        }
    }
}

pub(super) fn provider() -> Arc<dyn DockerProvider> {
    snapshot().session.provider.clone()
}

/// A UI owner keeps the sole strong reference to the latest read. Superseding
/// it or dropping the owner only signals cancellation, never waits on a worker.
#[derive(Default)]
pub struct ReadSlot(Option<Arc<()>>);

impl ReadSlot {
    pub fn replace(&mut self) -> ReadTicket {
        ReadTicket(Arc::downgrade(self.0.insert(Arc::new(()))))
    }

    pub fn cancel(&mut self) {
        self.0 = None;
    }
}

#[derive(Clone)]
pub struct ReadTicket(Weak<()>);

impl ReadTicket {
    pub fn cancelled(&self) -> bool {
        self.0.strong_count() == 0
    }

    /// Scope the ticket to a copy of the worker's pinned snapshot. Nested
    /// reads (including mount-owner inspection) inherit it, siblings don't.
    pub fn run<T>(&self, task: impl FnOnce() -> Result<T>) -> Result<T> {
        ensure!(!self.cancelled(), "Docker request cancelled");
        let mut active = snapshot();
        active.read = Some(self.clone());
        let result = active.run(task);
        ensure!(!self.cancelled(), "Docker request cancelled");
        result
    }
}

pub(super) fn read_cancelled() -> bool {
    ACTIVE.with_borrow(|active| {
        active
            .as_ref()
            .and_then(|s| s.read.as_ref())
            .is_some_and(ReadTicket::cancelled)
    })
}

/// Capture before spawning a worker so all its commands stay on the same engine.
#[derive(Clone)]
pub struct Snapshot {
    session: Arc<Session>,
    read: Option<ReadTicket>,
}

static CURRENT: LazyLock<Mutex<Snapshot>> =
    LazyLock::new(|| Mutex::new(Snapshot::from_session(Session::default())));
static INITIAL_HOST: LazyLock<Option<OsString>> =
    LazyLock::new(|| env::var_os("DOCKER_HOST").filter(|s| !s.is_empty()));
thread_local! {
    static ACTIVE: RefCell<Option<Snapshot>> = const { RefCell::new(None) };
}

pub fn snapshot() -> Snapshot {
    ACTIVE
        .with_borrow(Clone::clone)
        .unwrap_or_else(|| CURRENT.lock().unwrap_or_else(|e| e.into_inner()).clone())
}

impl Snapshot {
    fn from_session(session: Session) -> Self {
        Self {
            session: Arc::new(session),
            read: None,
        }
    }

    fn new(target: Target) -> Self {
        Self::from_session(Session {
            target: Mutex::new(Some(target)),
            ..Default::default()
        })
    }

    pub(super) fn volume_count(&self) -> &super::disk::VolumeCount {
        &self.session.volume_count
    }

    /// Nested calls restore the enclosing job, even on a worker-pool unwind.
    pub fn run<R>(&self, task: impl FnOnce() -> R) -> R {
        struct Restore(Option<Snapshot>);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE.set(self.0.take());
            }
        }
        let _restore = Restore(ACTIVE.replace(Some(self.clone())));
        task()
    }
}

fn socket_uri(uri: &str) -> Option<&str> {
    let path = uri.split(['?', '#']).next()?;
    (path.starts_with("unix:///") && !path.chars().any(char::is_control)).then_some(path)
}

fn local_pipe(uri: &str) -> bool {
    uri.strip_prefix("npipe:////./pipe/").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
    })
}

pub fn local_endpoint(uri: &str) -> bool {
    socket_uri(uri).is_some() || local_pipe(uri)
}

fn endpoint_label(uri: &str) -> String {
    if local_pipe(uri) {
        return uri.to_owned();
    }
    if let Some(socket) = socket_uri(uri) {
        return socket.to_owned();
    }
    // Extract only a recognizable hostname. Never display user info, paths,
    // query strings, or arbitrary text from an unfamiliar transport.
    static REMOTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(ssh|tcp)://(?:[^@/?#\s]+@)?([a-zA-Z0-9._-]+|\[[a-fA-F0-9:.]+\])(?::[0-9]+)?(?:[/?#][^@\r\n]*)?$").unwrap()
    });
    if let Some(parts) = REMOTE.captures(uri) {
        return format!("{}://{}", &parts[1], &parts[2]);
    }
    match uri.split_once("://").map(|(scheme, _)| scheme) {
        Some("ssh") => "SSH endpoint",
        Some("tcp") => "TCP endpoint",
        Some("unix") => "Unix socket",
        _ => "Endpoint unavailable",
    }
    .to_owned()
}

pub struct ContextList {
    /// The empty key represents the original DOCKER_HOST when explicitly configured.
    pub entries: Vec<(String, String)>,
    /// A provider failed, but the remaining entries are usable.
    pub warning: Option<&'static str>,
}

/// Discover available connections independently of the current daemon's availability.
pub fn discover_contexts() -> Result<ContextList> {
    providers::contexts(native_contexts())
}

pub fn contexts() -> Result<Vec<(String, String)>> {
    Ok(discover_contexts()?.entries)
}

fn native_contexts() -> Result<Vec<(String, String)>> {
    let lookup = Snapshot::new(Target {
        context: Some("default".into()),
        host: None,
    });
    let list = lookup.run(|| cli::rows(&["context", "ls", "--format", cli::JSON], 10))?;
    let mut names: Vec<_> = list
        .iter()
        .filter(|row| cli::identifier(row.s("Name"), "context").is_ok())
        .map(|row| (row.text("Name"), endpoint_label(row.s("DockerEndpoint"))))
        .collect();
    names.sort_by(|a, b| a.0.cmp(&b.0));
    names.dedup_by(|a, b| a.0 == b.0);
    if let Some(host) = INITIAL_HOST.as_ref() {
        names.insert(
            0,
            (
                String::new(),
                endpoint_label(host.to_str().unwrap_or_default()),
            ),
        );
    }
    Ok(names)
}

/// Probe privately, publishing the new session only after a successful connection.
/// Existing workers keep the old session, including its own metadata caches.
pub fn switch_context(name: &str) -> Result<super::Info> {
    if let Some(provider) = providers::alternative(name)? {
        return connect(Snapshot::from_session(Session {
            provider,
            target: Mutex::new(Some(Target {
                context: Some("default".into()),
                host: None,
            })),
            ..Session::default()
        }));
    }
    let target = if name.is_empty() {
        Target {
            context: None,
            host: Some(
                INITIAL_HOST
                    .clone()
                    .context("No initial DOCKER_HOST was configured.")?,
            ),
        }
    } else {
        Target {
            context: Some(super::cli::identifier(name, "context")?.into()),
            host: None,
        }
    };
    connect(Snapshot::new(target))
}

fn connect(candidate: Snapshot) -> Result<super::Info> {
    let info = candidate.run(super::info)?;
    ensure!(
        !info.version.trim().is_empty(),
        "The selected Docker Engine did not report a version."
    );
    *CURRENT.lock().unwrap_or_else(|e| e.into_inner()) = candidate;
    Ok(info)
}

impl Target {
    fn resolve(
        context: Option<OsString>,
        host: Option<OsString>,
        discover: impl FnOnce() -> Result<String>,
    ) -> Result<Self> {
        let mut context = context.filter(|s| !s.is_empty());
        let host = host.filter(|s| !s.is_empty());
        if context.is_none() && host.is_none() {
            // The window displays the outer error. Preserve the provider's
            // recovery instructions when its CLI is missing.
            let raw = discover()?;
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
        // Use the selected engine's built-in builder even if Buildx has a global override.
        command.env(
            "BUILDX_BUILDER",
            self.context.as_deref().unwrap_or("default".as_ref()),
        );
        command
    }

    fn direct_host(&self) -> Option<&std::ffi::OsStr> {
        self.host
            .as_deref()
            .filter(|_| self.context.as_deref().is_none_or(|name| name == "default"))
    }

    fn name<'a>(&'a self, reported: &'a str) -> &'a str {
        if self.direct_host().is_some() {
            return DIRECT_HOST_LABEL;
        }
        self.context
            .as_deref()
            .and_then(|name| name.to_str())
            .unwrap_or(reported)
    }

    fn terminal(&self, cmd: Command) -> Result<Command> {
        // Some emulators delegate to an existing desktop process. Pass the target
        // directly to its Docker invocation as well as to the emulator's environment.
        let mut command = self.apply(cmd);
        if let Some(host) = self.direct_host() {
            // Terminal and docker argv are visible to other processes. Falling
            // back to an emulator's inherited environment could target a different host.
            ensure!(
                host.to_str().is_some_and(|uri| !cli::sensitive_uri(uri)),
                "Cannot safely pass this DOCKER_HOST to a terminal. Select a named Docker context to open a shell."
            );
            command.arg("--host").arg(host);
        } else if let Some(name) = &self.context {
            command.arg("--context").arg(name);
        }
        Ok(command)
    }

    fn endpoint(&self, inspect: impl FnOnce() -> Option<String>) -> Option<String> {
        // Named contexts take precedence over DOCKER_HOST, except for Docker's
        // special default context, which is itself configured by DOCKER_HOST.
        let host = if let Some(host) = self.direct_host() {
            host.to_str().map(str::to_owned)
        } else {
            inspect()
        };
        // Remote URIs can include usernames, credentials or query parameters.
        host.as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(endpoint_label)
    }
}

// Only a successful lookup is permanent. A failed inspect may take several
// seconds itself, so start the retry delay after it finishes.
#[derive(Default)]
enum Endpoint {
    #[default]
    Unknown,
    Retry {
        at: Instant,
        delay: Duration,
    },
    Resolved(String),
}

impl Endpoint {
    fn display(
        &mut self,
        context: &str,
        now: impl Fn() -> Instant,
        resolve: impl FnOnce() -> Option<String>,
    ) -> String {
        let delay = match self {
            Self::Resolved(label) => return label.clone(),
            Self::Retry { at, .. } if now() < *at => return format!("Context {context}"),
            Self::Retry { delay, .. } => (*delay * 2).min(Duration::from_secs(60)),
            Self::Unknown => Duration::from_secs(5),
        };
        if let Some(label) = resolve() {
            *self = Self::Resolved(label.clone());
            return label;
        }
        *self = Self::Retry {
            at: now() + delay,
            delay,
        };
        format!("Context {context}")
    }
}

fn session() -> Result<Target> {
    let selected_session = snapshot();
    let mut target = selected_session
        .session
        .target
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if let Some(target) = &*target {
        return Ok(target.clone());
    }
    // Cache only successful discovery. A failed lookup never falls back to
    // default, and a subsequent refresh can retry if the CLI becomes available.
    let selected = Target::resolve(
        env::var_os("DOCKER_CONTEXT"),
        INITIAL_HOST.clone(),
        super::cli::active_context,
    )?;
    *target = Some(selected.clone());
    Ok(selected)
}

pub(super) fn unbound_command() -> Result<Command> {
    providers::native().command()
}

pub fn command() -> Result<Command> {
    let snap = snapshot();
    snap.run(|| Ok(session()?.apply(snap.session.provider.command()?)))
}

pub fn terminal_command() -> Result<Command> {
    let active = snapshot();
    active.run(|| session()?.terminal(active.session.provider.command()?))
}

/// Resolve the selected CLI context without contacting the Docker Engine.
pub fn context_name() -> Result<String> {
    let active = provider();
    Ok(active
        .label()
        .unwrap_or(session()?.name("default"))
        .to_owned())
}

pub(super) fn description(reported: &str) -> Result<(String, String)> {
    let target = session()?;
    let name = target.name(reported);
    let session = snapshot().session;
    let inspect = || {
        cli::json(
            &[
                "context",
                "inspect",
                "--format",
                "{{json .Endpoints.docker.Host}}",
                "--",
                name,
            ],
            5,
        )
        .ok()?
        .as_str()
        .map(str::to_owned)
    };
    let endpoint = session
        .endpoint
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .display(name, Instant::now, || target.endpoint(inspect));
    Ok((
        session.provider.label().unwrap_or(name).to_owned(),
        endpoint,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn only_the_current_read_can_start() {
        let mut slot = ReadSlot::default();
        let old = slot.replace();
        let current = slot.replace();
        assert!(old.run::<()>(|| panic!("obsolete task started")).is_err());
        assert_eq!(current.run(|| Ok(7)).unwrap(), 7);
        drop(slot);
        assert!(current.cancelled());
    }

    #[test]
    fn read_ticket_follows_the_pinned_job_and_never_leaks_to_the_next_task() {
        let session = Snapshot::new(Target {
            context: Some("test".into()),
            host: None,
        });
        let mut slot = ReadSlot::default();
        session.run(|| {
            let result = slot.replace().run(|| {
                let child = snapshot();
                assert!(Arc::ptr_eq(&session.session, &child.session));
                slot.cancel();
                assert!(read_cancelled());
                assert!(child.run(read_cancelled));
                assert!(!session.run(read_cancelled));
                assert!(read_cancelled());
                Ok(())
            });
            assert!(result.is_err());
            assert!(!read_cancelled());
            assert!(Arc::ptr_eq(&snapshot().session, &session.session));
        });
        assert!(!read_cancelled());
    }

    #[test]
    fn endpoint_labels_never_echo_unrecognized_urls_or_credentials() {
        let local = "npipe:////./pipe/dockerDesktopLinuxEngine";
        assert_eq!(endpoint_label(local), local);
        assert!(!local_endpoint("npipe:////other/pipe/docker_engine"));
        assert!(!endpoint_label("npipe:////./pipe/foo?token=secret").contains("secret"));
        assert_eq!(
            endpoint_label("unix:///run/docker.sock?token=secret"),
            "unix:///run/docker.sock"
        );
        assert_eq!(endpoint_label("ssh://user:secret@[::1]:22"), "ssh://[::1]");
        assert_eq!(endpoint_label("ssh://user@bad@host"), "SSH endpoint");
        assert_eq!(endpoint_label("tcp://user:secret@"), "TCP endpoint");
        assert_eq!(endpoint_label("other://secret"), "Endpoint unavailable");
    }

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
        let terminal = target.terminal(Command::new("docker")).unwrap();
        assert!(terminal.get_args().eq(["--context", "session-a"]));
    }

    #[test]
    fn explicit_overrides_skip_discovery() {
        let host = OsString::from("unix:///tmp/engine.sock");
        let direct = Target::resolve(None, Some(host.clone()), || panic!()).unwrap();
        let terminal = direct.terminal(Command::new("docker")).unwrap();
        assert!(
            terminal
                .get_args()
                .eq(["--host", "unix:///tmp/engine.sock"])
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
        let hint = "CLI unavailable. Select another connection.";
        let error = Target::resolve(None, None, || anyhow::bail!(hint))
            .err()
            .unwrap();
        assert_eq!(error.to_string(), hint);
        for bad in ["", "   ", "a\nb"] {
            assert!(Target::resolve(None, None, || Ok(bad.into())).is_err());
        }
    }

    #[test]
    fn terminal_rejects_sensitive_hosts_without_exposing_them() {
        for host in [
            "ssh://alice:secret@example",
            "ssh://alice@example",
            "tcp://example:2376?token=secret",
            "tcp://example:2376#secret",
        ] {
            for context in [None, Some("default".into())] {
                let direct = Target::resolve(context, Some(host.into()), || panic!()).unwrap();
                let error = direct
                    .terminal(Command::new("docker"))
                    .unwrap_err()
                    .to_string();
                assert!(!error.contains("secret") && !error.contains("alice"));
                assert_eq!(
                    Snapshot::new(direct).run(context_name).unwrap(),
                    DIRECT_HOST_LABEL
                );
            }
        }
        let named = Target::resolve(
            Some("work".into()),
            Some("ssh://alice@example".into()),
            || panic!(),
        )
        .unwrap();
        let terminal = named.terminal(Command::new("docker")).unwrap();
        assert!(terminal.get_args().eq(["--context", "work"]));
        assert_eq!(Snapshot::new(named).run(context_name).unwrap(), "work");
    }

    #[test]
    fn endpoints_follow_context_precedence_and_omit_remote_credentials() {
        let local = "unix:///run/user/1000/docker.sock";
        let remote = "ssh://someone:secret@example.com";
        let direct = Target::resolve(None, Some(local.into()), || panic!()).unwrap();
        assert_eq!(direct.endpoint(|| panic!()).as_deref(), Some(local));
        let named =
            Target::resolve(Some("remote".into()), Some(local.into()), || panic!()).unwrap();
        assert_eq!(
            named.endpoint(|| Some(remote.to_owned())).as_deref(),
            Some("ssh://example.com")
        );
        let default =
            Target::resolve(Some("default".into()), Some(remote.into()), || panic!()).unwrap();
        assert_eq!(
            default.endpoint(|| panic!()).as_deref(),
            Some("ssh://example.com")
        );
        let missing = Target::resolve(Some("work".into()), None, || panic!()).unwrap();
        assert!(missing.endpoint(|| None).is_none());
        assert!(missing.endpoint(|| Some(" ".into())).is_none());
    }

    #[test]
    fn endpoint_retries_back_off_then_keep_the_recovered_label() {
        let target = Target::resolve(Some("work".into()), None, || panic!()).unwrap();
        let mut cache = Endpoint::default();
        let now = std::cell::Cell::new(Instant::now());
        for seconds in [5, 10, 20, 40, 60, 60] {
            let finished = now.get() + Duration::from_secs(5);
            let label = cache.display(
                "work",
                || now.get(),
                || {
                    now.set(finished);
                    target.endpoint(|| None)
                },
            );
            assert_eq!(now.get(), finished, "skipped a scheduled retry");
            assert_eq!(label, "Context work");
            now.set(now.get() + Duration::from_secs(seconds - 1));
            assert_eq!(
                cache.display("work", || now.get(), || panic!("retried too soon")),
                "Context work"
            );
            now.set(now.get() + Duration::from_secs(1));
        }
        let label = cache.display(
            "work",
            || now.get(),
            || target.endpoint(|| Some("ssh://user:secret@work.example".into())),
        );
        assert_eq!(label, "ssh://work.example");
        now.set(now.get() + Duration::from_secs(3600));
        assert_eq!(
            cache.display("work", || now.get(), || panic!("lost cache")),
            label
        );
    }
}
