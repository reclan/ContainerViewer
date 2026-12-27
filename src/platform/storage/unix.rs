use super::{EnvFileProvider, StorageProvider, stdin_env};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};

pub(super) struct Storage;

fn create_private(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

impl StorageProvider for Storage {
    fn create_log(&self, path: &Path) -> io::Result<File> {
        create_private(path)
    }

    fn create_archive(&self, path: &Path) -> io::Result<File> {
        create_private(path)
    }

    fn discard_archive(&self, file: &File, path: &Path) -> io::Result<()> {
        if let (Ok(opened), Ok(current)) = (file.metadata(), path.symlink_metadata())
            && (opened.dev(), opened.ino()) == (current.dev(), current.ino())
        {
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

pub(super) fn native_env() -> &'static dyn EnvFileProvider {
    stdin_env()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn private_files_reject_symlinks_and_leave_replacements_alone() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("file");
        let link = dir.path().join("link");
        let file = Storage.create_log(&path)?;
        assert_eq!(file.metadata()?.permissions().mode() & 0o777, 0o600);
        symlink(&path, &link)?;
        assert_eq!(
            Storage.create_log(&link).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        fs::remove_file(&path)?;
        assert_eq!(
            Storage.create_log(&link).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(!path.exists());
        let archive = Storage.create_archive(&path)?;
        assert_eq!(archive.metadata()?.permissions().mode() & 0o777, 0o600);
        fs::remove_file(&path)?;
        fs::write(&path, b"replacement")?;
        Storage.discard_archive(&archive, &path)?;
        assert_eq!(fs::read(path)?, b"replacement");
        Ok(())
    }
}
