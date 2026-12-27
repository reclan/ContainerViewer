use super::{Arc, Command, ContextList, DockerProvider, Result};

pub(super) struct Native;
impl DockerProvider for Native {
    #[cfg(not(target_os = "macos"))]
    fn command(&self) -> Result<Command> {
        Ok(Command::new("docker"))
    }

    #[cfg(target_os = "macos")]
    fn command(&self) -> Result<Command> {
        super::macos::command()
    }
}

pub(super) fn contexts(native: Result<Vec<(String, String)>>) -> Result<ContextList> {
    Ok(ContextList {
        entries: native?,
        warning: None,
    })
}

pub(super) fn alternative(_: &str) -> Result<Option<Arc<dyn DockerProvider>>> {
    Ok(None)
}
