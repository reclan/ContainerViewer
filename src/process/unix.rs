use super::ProcessProvider;
use anyhow::{Context, Result};
use rustix::{
    event::{PollFd, PollFlags, poll},
    fs::{OFlags, fcntl_getfl, fcntl_setfl},
    io::{Errno, read},
    process::{Pid, Signal, kill_process_group},
};
use std::{
    os::{fd::OwnedFd, unix::process::CommandExt},
    process::{Child, Command},
    time::Duration,
};

#[derive(Default)]
pub(in crate::process) struct Unix {
    pipes: [Option<OwnedFd>; 2],
}

impl ProcessProvider for Unix {
    fn spawn(&mut self, command: &mut Command) -> Result<Child> {
        command
            .process_group(0)
            .spawn()
            .context("Cannot start Docker CLI. Check that docker is in PATH")
    }

    fn attach(&mut self, child: &mut Child) -> Result<()> {
        self.pipes = [
            child.stdout.take().map(Into::into),
            child.stderr.take().map(Into::into),
        ];
        for pipe in self.pipes.iter().flatten() {
            fcntl_setfl(pipe, fcntl_getfl(pipe)? | OFlags::NONBLOCK)?;
        }
        Ok(())
    }

    fn try_read(&mut self, i: usize, buf: &mut [u8]) -> Result<Option<usize>> {
        let Some(pipe) = &self.pipes[i] else {
            return Ok(None);
        };
        match read(pipe, buf) {
            Ok(0) => self.pipes[i] = None,
            Ok(n) => return Ok(Some(n)),
            Err(Errno::AGAIN | Errno::INTR) => {}
            Err(e) => return Err(e.into()),
        }
        Ok(None)
    }

    fn wait_for_data(&self, wait: Duration) -> Result<bool> {
        let timeout = wait.try_into()?;
        let ready = match &self.pipes {
            [None, None] => return Ok(false),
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
        Ok(true)
    }

    fn terminate(&mut self, child: &mut Child) {
        // The unreaped leader pins this private process group. Never signal
        // a numeric group ID after a successful wait could have freed it.
        if kill_process_group(Pid::from_child(child), Signal::KILL).is_err() {
            let _ = child.kill();
        }
    }
}
