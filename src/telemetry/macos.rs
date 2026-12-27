//! A local Unix socket on macOS proxies a Docker VM or another machine.
//! Sampling the Mac would report the wrong host. Container stats come from Docker.
use super::{HostProvider, Ticks};
use crate::docker;

pub(super) struct System;

impl HostProvider for System {
    fn is_local(&self, _: &docker::Info) -> bool {
        false
    }

    fn memory(&self) -> Option<(u64, u64)> {
        None
    }

    fn cpu_ticks(&self) -> Option<Ticks> {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn local_vm_sockets_never_report_mac_usage() {
        for endpoint in [
            "unix:///var/run/docker.sock",
            "unix:///Users/demo/.colima/default/docker.sock",
            "ssh://build.example.org",
        ] {
            let info = crate::docker::Info {
                endpoint: endpoint.into(),
                os_type: "linux".into(),
                ..Default::default()
            };
            assert!(crate::telemetry::sample(&info).is_none());
        }
    }
}
