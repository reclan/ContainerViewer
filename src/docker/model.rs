//! Native UI data. Timestamps are RFC 3339 (empty when unknown), sizes are bytes.

#[derive(Debug, Clone, Default)]
pub struct Info {
    pub version: String,
    pub context: String,
    pub endpoint: String,
    pub storage_root: String,
    pub driver: String,
    pub cgroup_version: String,
    pub name: String,
    pub os: String,
    pub os_type: String,
    pub arch: String,
    pub cpus: usize,
    pub memory: u64,
    pub running: usize,
    pub paused: usize,
    pub stopped: usize,
    pub images: usize,
    pub volume_count: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Container {
    pub id: String,
    pub name: String,
    pub image: String,
    pub image_id: String,
    pub state: String,
    pub exit_code: Option<i64>,
    pub status: String,
    pub health: String,
    pub log_driver: String,
    pub created: String,
    pub started: String,
    pub project: String,
    pub service: String,
    pub ports: Vec<Port>,
    pub mounts: Vec<Mount>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Port {
    pub host: String,
    /// Zero denotes a container-only port without a host binding.
    pub public: u16,
    pub private: u16,
    pub protocol: String,
}

impl Container {
    pub fn logging_disabled(&self) -> bool {
        self.log_driver == "none"
    }

    pub fn published_tcp(&self) -> Option<&Port> {
        self.ports
            .iter()
            .find(|p| p.public != 0 && p.protocol == "tcp")
    }
}

impl Port {
    fn host_literal(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        }
    }

    /// Include the actual interface and protocol in the searchable tooltip.
    pub fn binding(&self) -> String {
        if self.public == 0 {
            format!("{}/{}", self.private, self.protocol)
        } else {
            format!(
                "{}:{}:{}/{}",
                self.host_literal(),
                self.public,
                self.private,
                self.protocol
            )
        }
    }

    pub fn label(&self) -> String {
        if self.public == 0 {
            return self.binding();
        }
        let mut label = match self.host.as_str() {
            "0.0.0.0" | "::" => format!("{}:{}", self.public, self.private),
            _ if self.public == self.private => format!("{}:{}", self.host_literal(), self.public),
            _ => format!("{}:{}:{}", self.host_literal(), self.public, self.private),
        };
        if self.protocol != "tcp" {
            label.push('/');
            label.push_str(&self.protocol);
        }
        label
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Mount {
    pub name: String,
    pub source: String,
    pub destination: String,
    pub r#type: String,
    pub rw: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Stats {
    pub id: String,
    pub cpu: f64,
    pub memory: u64,
    pub limit: u64,
    pub memory_percent: f64,
    pub net_in: u64,
    pub net_out: u64,
    pub block_in: u64,
    pub block_out: u64,
    pub pids: usize,
}

#[derive(Debug, Clone, Default)]
pub struct LogLine {
    pub timestamp: String,
    pub stream: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Image {
    pub id: String,
    pub repository: String,
    pub tag: String,
    pub digest: String,
    pub created: String,
    pub size: u64,
    pub containers: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Layer {
    pub id: String,
    pub created: String,
    pub created_by: String,
    pub size: u64,
    pub comment: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Volume {
    pub name: String,
    pub driver: String,
    pub mountpoint: String,
    pub created: String,
    pub size: Option<u64>,
    pub links: Option<usize>,
    pub mounted_by: String,
    pub scope: String,
    pub project: String,
}

impl Volume {
    pub fn batch_removable(&self) -> bool {
        self.links == Some(0) && !self.created.is_empty()
    }

    // Docker addresses volumes by reusable names. Size and attachments can
    // change normally, but a different creation time or driver means a new volume.
    pub fn same_volume(&self, other: &Self) -> bool {
        self.name == other.name
            && self.created == other.created
            && self.driver == other.driver
            && self.mountpoint == other.mountpoint
            && self.scope == other.scope
            && self.project == other.project
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Build {
    pub ref_id: String,
    pub name: String,
    pub status: String,
    pub created: String,
    pub completed: String,
    pub total_steps: usize,
    pub cached_steps: usize,
    pub completed_steps: usize,
}

#[derive(Debug, Clone, Default)]
pub struct DiskCategory {
    pub kind: String,
    pub total: usize,
    pub active: usize,
    pub size: u64,
    pub reclaimable: u64,
    pub items: Vec<DiskItem>,
}

#[derive(Debug, Clone, Default)]
pub struct DiskItem {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub active: bool,
    pub created: String,
    pub last_used: String,
    pub shared_size: u64,
    pub unique_size: u64,
}

#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    pub image: String,
    pub name: String,
    pub ports: Vec<RunPort>,
    pub env: Vec<String>,
    pub command: Vec<String>,
    pub volumes: Vec<RunVolume>,
}

#[derive(Debug, Clone, Default)]
pub struct RunPort {
    /// Zero lets Docker choose an available host port.
    pub host: u16,
    pub container: u16,
    pub protocol: String,
}

#[derive(Debug, Clone, Default)]
pub struct RunVolume {
    pub name: String,
    pub destination: String,
    pub read_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mode: String,
}
