//! The native adapter owns one command's process group and output handles.
use anyhow::Result;
use std::{
    process::{Child, Command},
    time::Duration,
};

#[cfg(unix)]
#[path = "unix.rs"]
mod unix;
#[cfg(unix)]
pub(super) use unix::Unix as Native;

#[cfg(windows)]
#[path = "windows.rs"]
mod windows;
#[cfg(windows)]
pub(super) use windows::Windows as Native;

pub(super) fn provider() -> Native {
    Native::default()
}

pub(super) trait ProcessProvider {
    fn spawn(&mut self, command: &mut Command) -> Result<Child>;

    /// Called after the owner's drop guard is armed. A failed setup must
    /// terminate the child even if it is still suspended or only partly bound.
    fn attach(&mut self, child: &mut Child) -> Result<()>;

    /// Read one available chunk without blocking. Stream 0 is stdout, 1 stderr.
    fn try_read(&mut self, stream: usize, buf: &mut [u8]) -> Result<Option<usize>>;

    /// Wait at most this long. Return false only after both pipes have closed.
    fn wait_for_data(&self, wait: Duration) -> Result<bool>;

    fn terminate(&mut self, child: &mut Child);
}
