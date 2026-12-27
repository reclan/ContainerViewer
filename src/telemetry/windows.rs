use super::{HostProvider, Ticks};
use crate::docker;
use windows_sys::Win32::{
    Foundation::FILETIME,
    System::{
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{GetActiveProcessorGroupCount, GetSystemTimes},
    },
};

pub(super) struct System;

impl HostProvider for System {
    fn is_local(&self, info: &docker::Info) -> bool {
        std::env::var("COMPUTERNAME").is_ok_and(|name| is_local(info, &name))
    }

    fn memory(&self) -> Option<(u64, u64)> {
        let mut counters = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: This is a writable structure initialized with its required length.
        if unsafe { GlobalMemoryStatusEx(&mut counters) } == 0 || counters.ullTotalPhys == 0 {
            return None;
        }
        let used = counters.ullTotalPhys.checked_sub(counters.ullAvailPhys)?;
        Some((used, counters.ullTotalPhys))
    }

    fn cpu_ticks(&self) -> Option<Ticks> {
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        // SAFETY: All three output pointers are distinct and writable. GetSystemTimes
        // covers just the caller's processor group, so skip partial host readings.
        unsafe {
            if GetActiveProcessorGroupCount() != 1
                || GetSystemTimes(&mut idle, &mut kernel, &mut user) == 0
            {
                return None;
            }
        }
        ticks(idle, kernel, user)
    }
}

fn is_local(info: &docker::Info, computer_name: &str) -> bool {
    // A local pipe can proxy the Linux VM used by Docker Desktop.
    !computer_name.is_empty()
        && info.os_type.eq_ignore_ascii_case("windows")
        && info.name.eq_ignore_ascii_case(computer_name)
        && info.endpoint.starts_with("npipe:")
        && docker::local_endpoint(&info.endpoint)
}

fn ticks(idle: FILETIME, kernel: FILETIME, user: FILETIME) -> Option<Ticks> {
    let count = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    let idle = count(idle);
    // Windows kernel time includes the time spent idle.
    let busy = count(kernel).checked_sub(idle)?.checked_add(count(user))?;
    Some(Ticks { busy, idle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_local_windows_daemon_uses_windows_metrics() {
        let mut info = docker::Info {
            endpoint: "npipe:////./pipe/docker_engine".into(),
            name: "workstation".into(),
            os_type: "windows".into(),
            ..Default::default()
        };
        assert!(is_local(&info, "WORKSTATION"));
        assert!(!is_local(&info, "other"));
        info.os_type = "linux".into();
        assert!(!is_local(&info, "workstation"));
        info.os_type = "windows".into();
        for endpoint in [
            "npipe:////other/pipe/docker_engine",
            "unix:///run/docker.sock",
            "ssh://remote",
        ] {
            info.endpoint = endpoint.into();
            assert!(!is_local(&info, "workstation"));
        }
    }

    #[test]
    fn kernel_count_includes_idle_and_uses_both_words() {
        let time = |high, low| FILETIME {
            dwHighDateTime: high,
            dwLowDateTime: low,
        };
        let a = ticks(time(1, 100), time(1, 110), time(0, 20)).unwrap();
        let b = ticks(time(1, 115), time(1, 127), time(0, 23)).unwrap();
        assert_eq!(a.idle, (1 << 32) + 100);
        assert_eq!(a.busy, 30);
        assert_eq!(b.percent_since(a), Some(25.0));
        assert!(ticks(time(1, 0), time(0, 100), time(0, 10)).is_none());
    }
}
