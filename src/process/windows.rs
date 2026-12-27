//! Keep the CLI and any credential/Buildx helpers in one private Windows job.
use super::ProcessProvider;
use anyhow::{Context, Result};
use std::{
    io::{self, Read},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::{ChildExt, CommandExt},
    },
    process::{Child, ChildStderr, ChildStdout, Command},
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Pipes::PeekNamedPipe,
        Threading::{CREATE_NO_WINDOW, CREATE_SUSPENDED, ResumeThread},
    },
};

fn process_group() -> io::Result<OwnedHandle> {
    // SAFETY: null parameters request a private unnamed, non-inheritable job.
    let handle = unsafe { CreateJobObjectW(null(), null()) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a successful CreateJobObjectW grants one owned handle.
    let group = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: the information class, pointer and size refer to the same live struct.
    let ok = unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(group)
}

#[derive(Default)]
pub(in crate::process) struct Windows {
    group: Option<OwnedHandle>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl ProcessProvider for Windows {
    fn spawn(&mut self, command: &mut Command) -> Result<Child> {
        self.group = Some(process_group().context("Cannot create a Windows job for Docker")?);
        // Do not let the CLI spawn helpers before it is assigned to the job.
        command
            .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
            .spawn()
            .context("Cannot start Docker CLI. Check that Docker or WSL is available")
    }

    #[clippy::msrv = "1.100.0"]
    fn attach(&mut self, child: &mut Child) -> Result<()> {
        let process = child.as_raw_handle();
        let thread = child.main_thread_handle().as_raw_handle();
        let handle = self.group.as_ref().unwrap().as_raw_handle();
        // SAFETY: both handles remain owned by this adapter and the live child.
        if unsafe { AssignProcessToJobObject(handle, process) } == 0 {
            return Err(io::Error::last_os_error()).context("Cannot supervise Docker CLI");
        }
        // SAFETY: CREATE_SUSPENDED left this child's main thread suspended.
        if unsafe { ResumeThread(thread) } == u32::MAX {
            return Err(io::Error::last_os_error()).context("Cannot resume Docker CLI");
        }
        self.stdout = child.stdout.take();
        self.stderr = child.stderr.take();
        Ok(())
    }

    fn try_read(&mut self, i: usize, buf: &mut [u8]) -> Result<Option<usize>> {
        if i == 0 {
            read_available(&mut self.stdout, buf)
        } else {
            read_available(&mut self.stderr, buf)
        }
    }

    fn wait_for_data(&self, wait: Duration) -> Result<bool> {
        if self.stdout.is_none() && self.stderr.is_none() {
            return Ok(false);
        }
        // Only back off if both pipes were idle, including when an exited CLI
        // has left a pipe open in one of its helpers.
        std::thread::sleep(wait.min(Duration::from_millis(5)));
        Ok(true)
    }

    fn terminate(&mut self, child: &mut Child) {
        // Closing the private job stops all Windows descendants. The direct
        // kill also covers failure to assign the suspended process to the job.
        drop(self.group.take());
        let _ = child.kill();
    }
}

fn read_available(
    pipe: &mut Option<impl Read + AsRawHandle>,
    buf: &mut [u8],
) -> Result<Option<usize>> {
    let Some(stream) = pipe else { return Ok(None) };
    let mut available = 0;
    // SAFETY: the stream owns this pipe's read handle. Only the byte count is
    // requested, so PeekNamedPipe writes exclusively to the provided DWORD.
    let ok = unsafe {
        PeekNamedPipe(
            stream.as_raw_handle(),
            null_mut(),
            0,
            null_mut(),
            &mut available,
            null_mut(),
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        match err.raw_os_error().map(|code| code as u32) {
            Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED) => *pipe = None,
            _ => return Err(err.into()),
        }
    } else if available > 0 {
        // There is no other reader. Consume at most the reported amount to
        // avoid blocking on a quiet pipe while the other stream fills.
        let count = buf.len().min(available as usize);
        let n = stream.read(&mut buf[..count])?;
        if n != 0 {
            return Ok(Some(n));
        }
        *pipe = None;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::Chunk;
    use crate::process::Job;
    use std::time::Instant;
    use std::{
        env,
        fs::{File, OpenOptions},
        io::Write,
        os::windows::fs::OpenOptionsExt,
        process::Stdio,
    };

    fn helper(mode: &str) -> Command {
        let mut cmd = Command::new(env::current_exe().unwrap());
        cmd.args([
            "--ignored",
            "--exact",
            "process::provider::windows::tests::child_fixture",
            "--nocapture",
        ])
        .env("CV_JOB_TEST", mode)
        .stdin(Stdio::null());
        cmd
    }

    #[test]
    #[ignore = "child process used by the Windows job tests"]
    fn child_fixture() {
        match env::var("CV_JOB_TEST").as_deref() {
            Ok("flood") => {
                io::stderr().write_all(&[b'x'; 131072]).unwrap();
                io::stdout().write_all(&[0xFF; 131072]).unwrap();
            }
            Ok("fork") => {
                // Intentionally exit with a helper holding the inherited pipe.
                let _child = helper("hold").spawn().unwrap();
                std::process::exit(0);
            }
            Ok("hold") => {
                let _lock = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .share_mode(0)
                    .open(env::var_os("CV_JOB_LOCK").unwrap())
                    .unwrap();
                io::stderr().write_all(b"!").unwrap();
                std::thread::sleep(Duration::from_secs(20));
            }
            _ => {}
        }
    }

    #[test]
    fn drains_both_pipes_without_decoding_binary_output() {
        let mut job = Job::spawn(
            helper("flood")
                .stdout(Stdio::piped())
                .stderr(Stdio::piped()),
            Duration::from_secs(10),
        )
        .unwrap();
        let (mut stdout, mut stderr) = (0, 0);
        let mut buf = [0; 4096];
        while let Some(chunk) = job.read(&mut buf, || false).unwrap() {
            match chunk {
                Chunk::Stdout(bytes) => stdout += bytes.iter().filter(|&&b| b == 0xff).count(),
                Chunk::Stderr(bytes) => stderr += bytes.len(),
            }
        }
        assert!(job.wait(|| false).unwrap().success());
        assert_eq!((stdout, stderr), (131072, 131072));
    }

    #[test]
    fn timeout_and_cancel_stop_helpers_after_leader_exits() {
        for cancel in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let lock = dir.path().join("helper.lock");
            let mut job = Job::spawn(
                helper("fork")
                    .env("CV_JOB_LOCK", &lock)
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped()),
                Duration::from_secs(10),
            )
            .unwrap();
            let mut buf = [0; 64];
            assert!(matches!(
                job.read(&mut buf, || false).unwrap(),
                Some(Chunk::Stderr(b"!"))
            ));
            assert!(File::open(&lock).is_err());
            job.set_timeout(Duration::from_millis(200));
            let err = job.read(&mut buf, || cancel).err().unwrap();
            assert!(
                err.to_string()
                    .contains(if cancel { "cancelled" } else { "timed out" })
            );
            drop(job);
            let until = Instant::now() + Duration::from_secs(3);
            while File::open(&lock).is_err() {
                assert!(
                    Instant::now() < until,
                    "orphaned helper still holds the lock"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
