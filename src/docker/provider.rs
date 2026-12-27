//! One CLI provider per session. Shell commands, input files and build paths
//! must all refer to the same side of the Windows/WSL boundary.
use super::context::ContextList;
use crate::platform::storage::{self, EnvFileProvider};
use anyhow::Result;
use std::{process::Command, sync::Arc};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as host;
#[cfg(windows)]
use windows as host;

pub(super) trait DockerProvider: Send + Sync {
    fn command(&self) -> Result<Command>;
    fn label(&self) -> Option<&str> {
        None
    }
    fn env_file(&self) -> &'static dyn EnvFileProvider {
        storage::native_env()
    }
    fn build_path(&self, path: &str) -> Result<String> {
        Ok(path.to_owned())
    }
}

pub(super) fn native() -> Arc<dyn DockerProvider> {
    Arc::new(host::Native)
}

pub(super) fn contexts(native: Result<Vec<(String, String)>>) -> Result<ContextList> {
    host::contexts(native)
}

pub(super) fn alternative(name: &str) -> Result<Option<Arc<dyn DockerProvider>>> {
    host::alternative(name)
}
