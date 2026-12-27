//! Host desktop integration. The selected Docker context is a separate concern.
use anyhow::Result;
use std::{
    io,
    path::PathBuf,
    process::{Command, ExitStatus},
};

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as host;
#[cfg(windows)]
use windows as host;

pub trait DesktopProvider: Send + Sync {
    fn choose_build_directory(&self) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title("Choose the folder containing your Dockerfile")
            .pick_folder()
    }
    fn choose_output_file(&self, title: &str, filename: &str) -> Option<PathBuf> {
        rfd::FileDialog::new()
            .set_title(title)
            .set_file_name(filename)
            .save_file()
    }
    fn register(&self) -> Result<()>;
    fn config_dir(&self) -> Option<PathBuf>;
    fn probe_command(&self) -> io::Result<Command>;
    fn open_port(&self, url: &str) -> bool;
    fn run_docker_in_terminal(&self, args: &[&str]) -> Result<ExitStatus>;
}

pub fn provider() -> &'static dyn DesktopProvider {
    &host::Desktop
}

#[cfg(test)]
mod tests {
    #[test]
    fn probe_uses_the_running_executable_without_a_shell_or_path_lookup() {
        let cmd = super::provider().probe_command().unwrap();
        let exe = std::path::Path::new(cmd.get_program());
        assert!(exe.is_absolute());
        assert_eq!(
            exe.canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap()
        );
        assert!(cmd.get_args().next().is_none());
    }
}
