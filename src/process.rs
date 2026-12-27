//! Supervise one Docker CLI process and both pipes on the caller's worker thread.
mod provider;

use anyhow::{Result, ensure};
use provider::{Native, ProcessProvider, provider};
use std::{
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
    provider: Native,
    first: usize,
    deadline: Instant,
}

impl Job {
    pub fn spawn(command: &mut Command, timeout: Duration) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        let mut provider = provider();
        let child = provider.spawn(command)?;
        let mut job = Self {
            child: Some(child),
            provider,
            first: 0,
            deadline,
        };
        job.provider.attach(job.child.as_mut().unwrap())?;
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
                if let Some(n) = self.provider.try_read(i, buf)? {
                    self.first = 1 - i;
                    return Ok(Some(if i == 0 {
                        Chunk::Stdout(&buf[..n])
                    } else {
                        Chunk::Stderr(&buf[..n])
                    }));
                }
            }
            if !self.provider.wait_for_data(wait)? {
                return Ok(None);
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
            drop(child.stdin.take());
            self.provider.terminate(child);
            let _ = child.wait();
        }
    }
}
