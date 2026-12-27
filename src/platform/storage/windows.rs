mod private;

use super::{EnvFile, EnvFileProvider, StorageProvider};
use anyhow::Result;
use std::{
    fs::{self, File},
    io,
    os::windows::{fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use windows_sys::Win32::{
    Foundation::ERROR_SHARING_VIOLATION,
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_TEMPORARY, FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FileDispositionInfo, GetFileInformationByHandle,
        SetFileInformationByHandle,
    },
};

pub(super) struct Storage;

impl StorageProvider for Storage {
    fn create_log(&self, path: &Path) -> io::Result<File> {
        // A failed ACL check must be able to discard the empty file by handle.
        private::file(path, DELETE, 0, 0)
    }

    fn create_archive(&self, path: &Path) -> io::Result<File> {
        // DELETE lets us discard the exact file we created on failure.
        private::file(path, DELETE, 0, 0)
    }

    fn discard_archive(&self, file: &File, _path: &Path) -> io::Result<()> {
        delete_on_close(file)
    }

    fn cleanup_env(&self) -> io::Result<()> {
        cleanup_in(&env_dir()?)
    }
}

fn delete_on_close(file: &File) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: the borrowed handle and the matching disposition structure
    // remain valid for this synchronous call. Removal occurs on last close.
    let ok = unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfo,
            std::ptr::from_ref(&info).cast(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) fn native_env() -> &'static dyn EnvFileProvider {
    &NamedEnv
}

struct NamedEnv;

impl EnvFileProvider for NamedEnv {
    fn create(&self) -> Result<EnvFile> {
        create_in(&env_dir()?)
    }
}

// One directly pinned child of the user's profile. Never scan TEMP or the
// parent itself, even if the app previously exited before removing a secret.
fn env_dir() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|root| root.join("ContainerViewer-Environment"))
        .ok_or_else(|| io::Error::other("Local user profile unavailable"))
}

const PREFIX: &str = "run-";
const SUFFIX: &str = ".env";
const TOKEN_LEN: usize = 24;

fn create_in(dir: &Path) -> Result<EnvFile> {
    let directory = private::directory(dir, true)?;
    // docker.exe opens the path for reading. Deny removal/replacement and
    // writes until it exits, including by another running viewer.
    let (file, path) = tempfile::Builder::new()
        .prefix(PREFIX)
        .suffix(SUFFIX)
        .rand_bytes(TOKEN_LEN)
        .make_in(dir, |path| {
            private::file(path, 0, FILE_SHARE_READ, FILE_ATTRIBUTE_TEMPORARY)
        })?
        .into_parts();
    Ok(EnvFile {
        file,
        path: Some(path),
        _directory: Some(directory),
    })
}

fn cleanup_in(dir: &Path) -> io::Result<()> {
    let _pin = match private::directory(dir, false) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    let mut errors = Ok(());
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(token) = name
            .to_str()
            .and_then(|s| s.strip_prefix(PREFIX)?.strip_suffix(SUFFIX))
        else {
            continue;
        };
        if token.len() != TOKEN_LEN || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        if let Err(e) = discard_if_idle(&entry.path()) {
            errors = Err(e);
        }
    }
    errors
}

fn discard_if_idle(path: &Path) -> io::Result<()> {
    // Request exclusive access *without* following reparse points. Never
    // truncate by name. A live writer blocks this open for its whole lifetime.
    let file = match File::options()
        .access_mode(DELETE | FILE_READ_ATTRIBUTES)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
    {
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                || e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) =>
        {
            return Ok(());
        }
        other => other?,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: this handle and the matching output struct remain live throughout.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    if info.nNumberOfLinks == 1
        && info.dwFileAttributes
            & (FILE_ATTRIBUTE_DIRECTORY | FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_TEMPORARY)
            == FILE_ATTRIBUTE_TEMPORARY
    {
        delete_on_close(&file)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn cleanup_only_reclaims_abandoned_private_inputs() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("scratch");
        cleanup_in(&dir)?;
        assert!(!dir.try_exists()?);
        let live = create_in(&dir)?;
        let mut abandoned = create_in(&dir)?;
        abandoned.file.write_all(b"orphan")?;
        let mut orphan = abandoned.path.take().unwrap();
        // Simulate a dead process without changing its temporary-file attributes.
        orphan.disable_cleanup(true);
        drop(abandoned);
        let unrelated = dir.join("run-abcd.env");
        let ordinary = dir.join(format!("run-{}.env", "x".repeat(TOKEN_LEN)));
        fs::write(&unrelated, b"unrelated")?;
        fs::write(&ordinary, b"ordinary")?;
        cleanup_in(&dir)?;
        assert!(!orphan.try_exists()?);
        assert!(Path::new(live.path()?).try_exists()?);
        assert_eq!(fs::read(unrelated)?, b"unrelated");
        assert_eq!(fs::read(ordinary)?, b"ordinary");
        Ok(())
    }
}
