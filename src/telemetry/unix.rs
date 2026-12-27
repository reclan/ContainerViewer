use super::{HostProvider, Ticks};
use crate::docker;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader},
};

pub(super) struct System;

impl HostProvider for System {
    fn is_local(&self, info: &docker::Info) -> bool {
        fs::read_to_string("/proc/sys/kernel/hostname")
            .is_ok_and(|hostname| is_local(info, &hostname))
    }

    fn memory(&self) -> Option<(u64, u64)> {
        memory(&fs::read_to_string("/proc/meminfo").ok()?)
    }

    fn cpu_ticks(&self) -> Option<Ticks> {
        let mut line = String::new();
        BufReader::new(File::open("/proc/stat").ok()?)
            .read_line(&mut line)
            .ok()?;
        Ticks::parse(&line)
    }
}

impl Ticks {
    fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split_ascii_whitespace();
        if fields.next()? != "cpu" {
            return None;
        }
        // user, nice, system, idle, iowait, irq, softirq, steal. Guest times
        // are already included in user and nice and must not be counted twice.
        let mut values = [0u64; 8];
        for value in &mut values {
            *value = fields.next()?.parse().ok()?;
        }
        let total = values.into_iter().try_fold(0u64, u64::checked_add)?;
        let idle = values[3] + values[4];
        Some(Self {
            busy: total - idle,
            idle,
        })
    }
}

fn memory(data: &str) -> Option<(u64, u64)> {
    let field = |name| {
        let mut value = data
            .lines()
            .find_map(|line| line.strip_prefix(name))?
            .split_ascii_whitespace();
        let kib = value.next()?.parse::<u64>().ok()?;
        if value.next()? != "kB" {
            return None;
        }
        kib.checked_mul(1024)
    };
    let total = field("MemTotal:")?;
    let used = total.checked_sub(field("MemAvailable:")?)?;
    (total != 0).then_some((used, total))
}

fn is_local(info: &docker::Info, hostname: &str) -> bool {
    // A Unix socket can also proxy a VM's daemon (e.g. Docker Desktop).
    info.endpoint.starts_with("unix:///")
        && !info.name.is_empty()
        && info.name == hostname.trim_end()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_intervals_once_across_all_cpus() {
        let a = Ticks::parse("cpu  10 1 5 100 2 3 4 0 8 0").unwrap();
        let b = Ticks::parse("cpu  12 1 6 111 3 3 5 0 10 0").unwrap();
        assert_eq!(b.percent_since(a), Some(25.0));
        assert_eq!(a.percent_since(a), None);
        assert_eq!(a.percent_since(b), None);
        assert!(Ticks::parse("cpu0 1 2 3 4 5 6 7 8").is_none());
    }

    #[test]
    fn memory_excludes_available_pages_and_requires_good_units() {
        assert_eq!(
            memory("MemTotal: 1000 kB\nMemFree: 20 kB\nMemAvailable: 400 kB"),
            Some((614400, 1024000))
        );
        assert_eq!(memory("MemTotal: 1000 kB\nMemAvailable: 1500 kB"), None);
        assert_eq!(memory("MemTotal: 1000 kB\nMemFree: 50 kB"), None);
        assert_eq!(memory("MemTotal: 1000 MB\nMemAvailable: 50 kB"), None);
    }

    #[test]
    fn suppress_local_metrics_for_remote_targets_and_vm_proxies() {
        let mut info = docker::Info {
            endpoint: "unix:///run/docker.sock".into(),
            name: "host".into(),
            ..Default::default()
        };
        assert!(is_local(&info, "host\n"));
        assert!(!is_local(&info, "other"));
        info.endpoint = "Context production".into();
        assert!(!is_local(&info, "host"));
    }
}
