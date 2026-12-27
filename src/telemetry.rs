//! Only show host metrics for an engine verified to run on the current machine.
use crate::docker;
use std::sync::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(all(unix, not(target_os = "macos")))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use macos as host;
#[cfg(all(unix, not(target_os = "macos")))]
use unix as host;
#[cfg(windows)]
use windows as host;

trait HostProvider: Send + Sync {
    fn is_local(&self, info: &docker::Info) -> bool;
    /// Physical memory in bytes, used and total.
    fn memory(&self) -> Option<(u64, u64)>;
    fn cpu_ticks(&self) -> Option<Ticks>;
}

fn provider() -> &'static dyn HostProvider {
    &host::System
}

#[derive(Debug, Clone, Copy)]
pub struct Host {
    /// Percentage across all CPUs. The first reading only establishes a baseline.
    pub cpu: Option<f64>,
    pub memory_used: u64,
    pub memory_total: u64,
}

#[derive(Clone, Copy)]
struct Ticks {
    busy: u64,
    idle: u64,
}

impl Ticks {
    fn percent_since(self, previous: Self) -> Option<f64> {
        let busy = self.busy.checked_sub(previous.busy)?;
        let idle = self.idle.checked_sub(previous.idle)?;
        let total = busy.checked_add(idle)?;
        (total > 0).then(|| 100.0 * busy as f64 / total as f64)
    }
}

pub fn sample(info: &docker::Info) -> Option<Host> {
    static PREVIOUS: Mutex<Option<Ticks>> = Mutex::new(None);
    let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
    let baseline = previous.take();
    let system = provider();
    if !system.is_local(info) {
        return None;
    }
    let (memory_used, memory_total) = system.memory()?;
    let now = system.cpu_ticks();
    *previous = now;
    let cpu = now.and_then(|ticks| ticks.percent_since(baseline?));
    Some(Host {
        cpu,
        memory_used,
        memory_total,
    })
}
