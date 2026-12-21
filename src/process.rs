//! Supervise one Docker CLI process and both pipes on the caller's worker thread.
use anyhow::{Context, Result, ensure};
use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, read},
    process::{Pid, Signal, kill_process_group},
};
use std::{
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, ChildStdin, Command, ExitStatus},
    time::{Duration, Instant},
};
use wait_timeout::ChildExt;

pub enum Chunk<'a> {
    Stdout(&'a [u8]),
    Stderr(&'a [u8]),
}

pub struct Job {
    child: Option<Child>,
    pipes: [Option<OwnedFd>; 2],
    first: usize,
    deadline: Instant,
}

impl Job {
    pub fn spawn(command: &mut Command, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        let mut child = command
            .process_group(0)
            .spawn()
            .context("Cannot start Docker CLI. Check that docker is in PATH")?;
        let job = Self {
            pipes: [
                child.stdout.take().map(Into::into),
                child.stderr.take().map(Into::into),
            ],
            child: Some(child),
            first: 0,
            deadline,
        };
        for pipe in job.pipes.iter().flatten() {
            fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
        }
        Ok(job)
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.as_mut()?.stdin.take()
    }

    pub fn set_timeout(&mut self, timeout: Duration) {
        self.deadline = Instant::now() + timeout;
    }

    fn wait_slice(&self, cancelled: &impl Fn() -> bool) -> Result<Duration> {
        ensure!(!cancelled(), "Docker request cancelled");
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        ensure!(
            !remaining.is_zero(),
            "Docker timed out. Refresh the current state before retrying."
        );
        Ok(remaining.min(Duration::from_millis(50)))
    }

    /// Drain both streams before reaping the child. A helper can still hold
    /// either pipe after the CLI exits, so EOF also has to respect the deadline.
    pub fn read<'a>(
        &mut self,
        buf: &'a mut [u8],
        cancelled: impl Fn() -> bool,
    ) -> Result<Option<Chunk<'a>>> {
        ensure!(!buf.is_empty(), "Empty Docker read buffer");
        loop {
            let wait = self.wait_slice(&cancelled)?;

            // Alternate after each chunk so a busy stdout cannot starve stderr.
            for i in [self.first, 1 - self.first] {
                let Some(pipe) = &self.pipes[i] else { continue };
                match read(pipe, &mut *buf) {
                    Ok(0) => self.pipes[i] = None,
                    Ok(n) => {
                        self.first = 1 - i;
                        return Ok(Some(if i == 0 {
                            Chunk::Stdout(&buf[..n])
                        } else {
                            Chunk::Stderr(&buf[..n])
                        }));
                    }
                    Err(Errno::AGAIN | Errno::INTR) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            let timeout = wait.try_into()?;
            let ready = match &self.pipes {
                [None, None] => return Ok(None),
                [Some(a), Some(b)] => poll(
                    &mut [PollFd::new(a, PollFlags::IN), PollFd::new(b, PollFlags::IN)],
                    Some(&timeout),
                ),
                [Some(fd), None] | [None, Some(fd)] => {
                    poll(&mut [PollFd::new(fd, PollFlags::IN)], Some(&timeout))
                }
            };
            if let Err(e) = ready
                && e != Errno::INTR
            {
                return Err(e.into());
            }
        }
    }

    /// Pipes can close before the command exits. Keep checking cancellation
    /// and the same deadline even while waiting for the exit status.
    pub fn wait(mut self, cancelled: impl Fn() -> bool) -> Result<ExitStatus> {
        loop {
            let wait = self.wait_slice(&cancelled)?;
            let child = self.child.as_mut().unwrap();
            if let Some(status) = child.wait_timeout(wait)? {
                self.child = None;
                return Ok(status);
            }
        }
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            // The unreaped leader pins this private process group. Never signal
            // a numeric group ID after a successful wait could have freed it.
            drop(child.stdin.take());
            if kill_process_group(Pid::from_child(child), Signal::KILL).is_err() {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}
