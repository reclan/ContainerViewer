//! Exported logs, archives and CLI inputs can all contain secrets. Attach a
//! protected per-user DACL at creation, before a byte of data can be written.
use std::{
    fs::File,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::{Component, Path},
    ptr::null_mut,
};
use windows_sys::Win32::{
    Foundation::{INVALID_HANDLE_VALUE, LocalFree},
    Security::{
        ACCESS_ALLOWED_ACE, ACL, ACL_REVISION, AddAccessAllowedAce,
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetSecurityDescriptorControl,
        GetTokenInformation, InitializeAcl, InitializeSecurityDescriptor, PSID, SE_DACL_PROTECTED,
        SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR, SECURITY_MAX_SID_SIZE,
        SetSecurityDescriptorControl, SetSecurityDescriptorDacl, SetSecurityDescriptorOwner,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateDirectoryW, CreateFileW, DELETE, FILE_ALL_ACCESS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES,
    },
    System::{
        SystemServices::{ACCESS_ALLOWED_ACE_TYPE, SECURITY_DESCRIPTOR_REVISION},
        Threading::{GetCurrentProcess, OpenProcessToken},
    },
};

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn wide(path: &Path) -> io::Result<Vec<u16>> {
    // An alternate data stream would inherit an existing file's permissions.
    if path
        .components()
        .any(|c| matches!(c, Component::Normal(s) if s.as_encoded_bytes().contains(&b':')))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose a regular file",
        ));
    }
    let mut name: Vec<_> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    name.push(0);
    Ok(name)
}

// Keep the SID, ACL, and absolute descriptor in place through the creation call.
// The attributes deliberately leave bInheritHandle false.
fn with_acl<T>(
    access: u32,
    create: impl FnOnce(&SECURITY_ATTRIBUTES, PSID) -> io::Result<T>,
) -> io::Result<T> {
    #[repr(C)]
    struct User(TOKEN_USER, [u8; SECURITY_MAX_SID_SIZE as usize]);
    let mut user = User(TOKEN_USER::default(), [0; SECURITY_MAX_SID_SIZE as usize]);
    let mut token = null_mut();
    let mut returned = 0;
    let mut descriptor = SECURITY_DESCRIPTOR::default();
    let sd = (&raw mut descriptor).cast();
    // One DWORD-aligned allow ACE with space for the longest Windows SID.
    let mut buffer = [0u32;
        (size_of::<ACL>() + size_of::<ACCESS_ALLOWED_ACE>() + SECURITY_MAX_SID_SIZE as usize)
            .div_ceil(4)];
    let acl = buffer.as_mut_ptr().cast();
    // SAFETY: Win32 writes the token and its variable-length SID into owned
    // storage. All sizes are in bytes. None of the referenced buffers escape.
    unsafe {
        check(OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY,
            &mut token,
        ))?;
        let token = OwnedHandle::from_raw_handle(token);
        check(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            (&raw mut user).cast(),
            size_of_val(&user) as u32,
            &mut returned,
        ))?;
        check(InitializeAcl(
            acl,
            size_of_val(&buffer) as u32,
            ACL_REVISION,
        ))?;
        check(AddAccessAllowedAce(
            acl,
            ACL_REVISION,
            access,
            user.0.User.Sid,
        ))?;
        check(InitializeSecurityDescriptor(
            sd,
            SECURITY_DESCRIPTOR_REVISION,
        ))?;
        check(SetSecurityDescriptorOwner(sd, user.0.User.Sid, 0))?;
        check(SetSecurityDescriptorDacl(sd, 1, acl, 0))?;
        check(SetSecurityDescriptorControl(
            sd,
            SE_DACL_PROTECTED,
            SE_DACL_PROTECTED,
        ))?;
    }
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    create(&attributes, user.0.User.Sid)
}

// Some volumes cannot enforce discretionary access control. Refuse to write
// secrets there, and never reuse an app directory writable by other users.
fn verify(file: &File, user: PSID) -> io::Result<()> {
    let mut descriptor = null_mut();
    let mut acl = null_mut();
    let mut ace = null_mut();
    let mut control = 0;
    let mut revision = 0;
    // SAFETY: GetSecurityInfo returns a self-contained descriptor allocated by
    // LocalAlloc. The DACL and ACE are borrowed only until LocalFree below.
    unsafe {
        let error = GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut acl,
            null_mut(),
            &mut descriptor,
        );
        if error != 0 {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        let ok = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision) != 0
            && control & SE_DACL_PROTECTED != 0
            && !acl.is_null()
            && (*acl).AceCount == 1
            && GetAce(acl, 0, &mut ace) != 0
            && (*ace.cast::<ACCESS_ALLOWED_ACE>()).Header.AceType == ACCESS_ALLOWED_ACE_TYPE as u8
            && EqualSid(
                user,
                (&raw mut (*ace.cast::<ACCESS_ALLOWED_ACE>()).SidStart).cast(),
            ) != 0;
        LocalFree(descriptor);
        if !ok {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "A private Windows ACL is required at this location",
            ));
        }
    }
    Ok(())
}

pub(super) fn file(path: &Path, extra_access: u32, sharing: u32, flags: u32) -> io::Result<File> {
    let name = wide(path)?;
    with_acl(
        FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE,
        |attributes, user| {
            // SAFETY: the terminated path and security attributes are live throughout
            // CreateFileW. On success this function owns exactly one file handle.
            let file = unsafe {
                let handle = CreateFileW(
                    name.as_ptr(),
                    FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | extra_access,
                    sharing,
                    attributes,
                    CREATE_NEW,
                    flags | FILE_FLAG_OPEN_REPARSE_POINT,
                    null_mut(),
                );
                if handle == INVALID_HANDLE_VALUE {
                    return Err(io::Error::last_os_error());
                }
                File::from_raw_handle(handle)
            };
            let result = verify(&file, user);
            checked_file(file, result)
        },
    )
}

fn checked_file(file: File, verification: io::Result<()>) -> io::Result<File> {
    if let Err(error) = verification {
        // A name-based retry could delete a replacement after the handle closes.
        if let Err(cleanup) = super::delete_on_close(&file) {
            return Err(io::Error::new(
                error.kind(),
                format!(
                    "{error}. Could not remove the empty file ({cleanup}). Remove it before retrying."
                ),
            ));
        }
        return Err(error);
    }
    Ok(file)
}

pub(super) fn directory(path: &Path, create: bool) -> io::Result<File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    let name = wide(path)?;
    with_acl(FILE_ALL_ACCESS, |attributes, user| {
        if create {
            // SAFETY: both inputs remain valid for this synchronous call.
            if let Err(error) = check(unsafe { CreateDirectoryW(name.as_ptr(), attributes) })
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                return Err(error);
            }
        }
        // Do not traverse or permit replacement of this directory while it is in use.
        let file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Unsafe environment directory",
            ));
        }
        verify(&file, user)?;
        Ok(file)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::storage::provider;

    #[test]
    fn failed_export_check_removes_only_the_new_file_and_allows_retry() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        for archive in [false, true] {
            let path = dir
                .path()
                .join(if archive { "archive.tar" } else { "test.log" });
            let create = || {
                if archive {
                    provider().create_archive(&path)
                } else {
                    provider().create_log(&path)
                }
            };
            let denied = io::Error::from(io::ErrorKind::PermissionDenied);
            let error = checked_file(create()?, Err(denied)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            assert!(!path.try_exists()?);
            drop(create()?);
            std::fs::write(&path, b"keep")?;
            assert!(create().is_err());
            assert_eq!(std::fs::read(&path)?, b"keep");
        }
        Ok(())
    }

    #[test]
    fn failed_check_without_delete_access_reports_the_empty_file() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.log");
        let denied = io::Error::from(io::ErrorKind::PermissionDenied);
        let error = checked_file(file(&path, 0, 0, 0)?, Err(denied)).unwrap_err();
        assert!(error.to_string().contains("empty file"));
        assert_eq!(path.metadata()?.len(), 0);
        Ok(())
    }
}
