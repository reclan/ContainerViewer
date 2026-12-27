//! Keep host filesystem policy separate from the Docker CLI's input format.
//! A Windows client can run a native CLI or a Linux CLI inside WSL.
use anyhow::Result;
use std::{
    fs::File,
    io::{self, Seek, Write},
    path::Path,
};
use tempfile::TempPath;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as host;
#[cfg(windows)]
use windows as host;

/// Create new files atomically. Never overwrite an existing file or follow a
/// symlink in the final path component. Discard only the archive we created.
pub trait StorageProvider: Send + Sync {
    fn create_log(&self, path: &Path) -> io::Result<File>;
    fn create_archive(&self, path: &Path) -> io::Result<File>;
    fn discard_archive(&self, file: &File, path: &Path) -> io::Result<()>;
    /// Reclaim named inputs after an interrupted CLI invocation.
    fn cleanup_env(&self) -> io::Result<()> {
        Ok(())
    }
}

pub fn provider() -> &'static dyn StorageProvider {
    &host::Storage
}

/// Choose the --env-file transport for the *CLI*, independent of the daemon.
pub trait EnvFileProvider: Send + Sync {
    fn create(&self) -> Result<EnvFile>;
}

pub fn native_env() -> &'static dyn EnvFileProvider {
    host::native_env()
}

pub fn stdin_env() -> &'static dyn EnvFileProvider {
    &StdinEnv
}

struct StdinEnv;

impl EnvFileProvider for StdinEnv {
    fn create(&self) -> Result<EnvFile> {
        Ok(EnvFile {
            file: tempfile::tempfile()?,
            path: None,
            _directory: None,
        })
    }
}

/// The handle must drop before the name on unwind. Windows prevents removing
/// or replacing the file while the writer is still open.
pub struct EnvFile {
    file: File,
    path: Option<TempPath>,
    // Keep the directory pinned while using and removing a named file.
    _directory: Option<File>,
}

/// Cleanup happens *after* a mutating command. Preserve success so the
/// caller can close the confirmation dialog rather than offer a second run.
fn completed<T>(result: Result<T>, cleanup: io::Result<()>) -> Result<(T, bool)> {
    match result {
        Ok(value) => Ok((value, cleanup.is_err())),
        Err(error) if cleanup.is_err() => {
            Err(error.context("Environment file cleanup also failed"))
        }
        Err(error) => Err(error),
    }
}

impl EnvFile {
    pub fn path(&self) -> Result<&str> {
        use anyhow::Context;
        match &self.path {
            Some(path) => path.to_str().context("Invalid environment file path"),
            None => Ok("/dev/stdin"),
        }
    }

    /// Only write validated entries. Keep a named file alive for the entire CLI
    /// invocation and remove it immediately afterwards, including on CLI error.
    /// The second return value indicates whether cleanup failed.
    pub fn with_input<T>(
        mut self,
        entries: &[String],
        run: impl FnOnce(Option<File>) -> Result<T>,
    ) -> Result<(T, bool)> {
        for entry in entries {
            writeln!(self.file, "{entry}")?;
        }
        let Some(path) = self.path else {
            self.file.rewind()?;
            return run(Some(self.file)).map(|value| (value, false));
        };
        let handle = self.file; // Drop before path on unwind as well.
        let result = run(None);
        // An unrelated reader could temporarily prevent deletion.
        let _ = handle.set_len(0);
        drop(handle);
        completed(result, path.close())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn stdin_is_rewound_and_literal() -> Result<()> {
        let file = stdin_env().create()?;
        assert_eq!(file.path()?, "/dev/stdin");
        let (_, cleanup_failed) = file.with_input(&["KEY= a=$HOME ".into()], |input| {
            let mut text = String::new();
            input.unwrap().read_to_string(&mut text)?;
            assert_eq!(text, "KEY= a=$HOME \n");
            Ok(())
        })?;
        assert!(!cleanup_failed);
        Ok(())
    }

    #[test]
    fn cleanup_errors_do_not_reverse_success_or_expose_the_file_name() {
        let failure = || io::Error::other("sensitive path");
        assert_eq!(completed(Ok("id"), Err(failure())).unwrap(), ("id", true));
        let error = completed::<()>(Err(anyhow::anyhow!("CLI error")), Err(failure())).unwrap_err();
        let detail = format!("{error:#}");
        assert!(detail.contains("CLI error") && detail.contains("cleanup"));
        assert!(!detail.contains("sensitive path"));
    }

    #[test]
    fn named_input_lives_only_through_the_cli_call() -> Result<()> {
        for fail in [false, true] {
            let (file, path) = tempfile::NamedTempFile::new()?.into_parts();
            let name = path.to_path_buf();
            let env = EnvFile {
                file,
                path: Some(path),
                _directory: None,
            };
            assert_eq!(Path::new(env.path()?), name);
            let result = env.with_input(&["KEY= value ".into()], |stdin| {
                assert!(stdin.is_none());
                assert_eq!(std::fs::read_to_string(&name)?, "KEY= value \n");
                anyhow::ensure!(!fail, "CLI failed");
                Ok(())
            });
            assert_eq!(result.is_err(), fail);
            assert!(!name.try_exists()?);
        }
        Ok(())
    }

    #[test]
    fn archive_never_overwrites_and_can_discard_incomplete_data() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("data.tar");
        let storage = provider();
        let mut file = storage.create_archive(&path)?;
        file.write_all(b"partial")?;
        assert_eq!(file.metadata()?.len(), 7);
        assert!(storage.create_archive(&path).is_err());
        storage.discard_archive(&file, &path)?;
        drop(file);
        assert!(!path.try_exists()?);
        std::fs::write(&path, b"existing")?;
        assert!(storage.create_archive(&path).is_err());
        assert_eq!(std::fs::read(&path)?, b"existing");
        Ok(())
    }
}
