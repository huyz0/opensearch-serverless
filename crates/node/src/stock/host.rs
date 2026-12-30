//! What a member reads of its own process and host for the nodes-level
//! answers: the operating system, the process, the disk it runs from and
//! its transport traffic, in stock's wire shapes. A reading that cannot be
//! made is zero or absent, never a refusal: a monitoring answer is drawn
//! with what there is.

use std::path::PathBuf;
use std::sync::Arc;

use oss_stock_wire::nodes::{
    Build, FsInfo, FsPath, OsInfo, OsStats, ProcessInfo, ProcessStats, TransportStats,
};
use oss_transport::traffic::Traffic;

use crate::nodes_route::io::fs;
use crate::proc_stats::{Sampler, read_small};

/// How often stock refreshes its OS and process figures; a member reads
/// them on each request, and reports stock's default.
const REFRESH_MILLIS: i64 = 1000;

/// What the readings need, kept for the member's life.
pub(crate) struct Host {
    sampler: Sampler,
    traffic: Arc<Traffic>,
    /// The directory reported as the member's one path: where it runs
    /// from, or where it keeps stock copies.
    dir: PathBuf,
    /// When the member started, in epoch milliseconds.
    pub(crate) started: i64,
    /// What the OS is, read once: it does not change while the node runs.
    os: OsInfo,
}

/// Milliseconds since the epoch now.
pub(crate) fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// A count as a stock long, saturating.
fn long(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// A percent, 0 to 100, as a stock short.
fn percent(value: u64) -> i16 {
    i16::try_from(value.min(100)).unwrap_or(100)
}

impl Host {
    /// Readings of this process, its traffic counted in `traffic`.
    pub(crate) fn new(traffic: Arc<Traffic>) -> Self {
        let sampler = Sampler::default();
        // The first sample sets the CPU counters later percents run from.
        let _ = sampler.sample();
        Self {
            sampler,
            traffic,
            dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            started: now_millis(),
            os: read_os_info(),
        }
    }

    /// Reports the volume under `dir` in place of the working directory's.
    pub(crate) fn set_dir(&mut self, dir: PathBuf) {
        self.dir = dir;
    }

    /// The build this node reports: the stock version it speaks, and this
    /// binary's own version as the hash, as its REST root does.
    pub(crate) fn build() -> Build {
        Build {
            distribution: "opensearch".into(),
            kind: "tar".into(),
            hash: format!(
                "{}{}",
                crate::read_forward::BUILD_PREFIX,
                env!("CARGO_PKG_VERSION")
            ),
            date: "1970-01-01T00:00:00Z".into(),
            snapshot: false,
            version: crate::info_route::STOCK_VERSION.into(),
        }
    }

    /// `OsInfo`, as read at start.
    pub(crate) fn os_info(&self) -> OsInfo {
        // ALLOC: a few short strings per info request.
        self.os.clone()
    }

    /// `ProcessInfo`.
    pub(crate) fn process_info() -> ProcessInfo {
        ProcessInfo {
            refresh_interval: REFRESH_MILLIS,
            id: i64::from(std::process::id()),
            mlockall: false,
        }
    }

    /// `OsStats` and `ProcessStats` from one sample. The CPU percents cover
    /// the time since the previous request's sample.
    pub(crate) fn os_and_process(&self) -> (OsStats, ProcessStats) {
        let now = now_millis();
        // ALLOC: one sample's /proc reads, under SAMPLE_SCRATCH_BYTES (about
        // 1.5 MiB), freed before the answer is written; one at a time per
        // transport worker.
        let s = self.sampler.sample();
        let os = OsStats {
            timestamp: now,
            cpu_percent: percent(s.os_cpu_percent),
            load_average: Some(s.load),
            mem: (long(s.mem_total), long(s.mem_available)),
            swap: (long(s.swap_total), long(s.swap_free)),
        };
        let process = ProcessStats {
            timestamp: now,
            open_file_descriptors: long(s.open_fds),
            max_file_descriptors: long(s.max_fds),
            cpu: Some((percent(s.cpu_percent), long(s.cpu_millis))),
            total_virtual: Some(long(s.virtual_bytes)),
        };
        (os, process)
    }

    /// `FsInfo` of the directory reported: where the member runs from, or
    /// where it keeps stock copies.
    pub(crate) fn fs(&self) -> FsInfo {
        // ALLOC: the mount table and one volume, a few KiB.
        let reading = fs::read(std::slice::from_ref(&self.dir));
        FsInfo {
            timestamp: now_millis(),
            paths: reading
                .volumes
                .into_iter()
                .map(|v| FsPath {
                    path: v.path,
                    mount: v.mount,
                    kind: v.fs_type,
                    total: long(v.total),
                    free: long(v.free),
                    available: long(v.available),
                })
                .collect(),
        }
    }

    /// `TransportStats` from the transport's counters.
    pub(crate) fn transport(&self) -> TransportStats {
        let c = self.traffic.counts();
        TransportStats {
            server_open: long(c.server_open as u64),
            total_outbound_connections: long(c.outbound as u64),
            rx_count: long(c.rx_count),
            rx_size: long(c.rx_bytes),
            tx_count: long(c.tx_count),
            tx_size: long(c.tx_bytes),
        }
    }
}

/// `OsInfo`: processors, the kernel, and the distribution's name.
fn read_os_info() -> OsInfo {
    let processors = std::thread::available_parallelism()
        .map_or(1, |n| i32::try_from(n.get()).unwrap_or(i32::MAX));
    let release = read_small("/etc/os-release");
    let pretty = release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))
        .map(|name| name.trim_matches('"').to_owned());
    let kernel = read_small("/proc/sys/kernel/osrelease");
    let kernel = kernel.trim();
    OsInfo {
        refresh_interval: REFRESH_MILLIS,
        available_processors: processors,
        allocated_processors: processors,
        name: Some(os_name().into()),
        pretty_name: pretty,
        arch: Some(java_arch(std::env::consts::ARCH).into()),
        version: (!kernel.is_empty()).then(|| kernel.to_owned()),
    }
}

/// The OS name as the JVM's `os.name` gives it.
fn os_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "Mac OS X",
        "windows" => "Windows",
        other => other,
    }
}

/// The architecture as the JVM's `os.arch` names it.
fn java_arch(rust: &str) -> &str {
    match rust {
        "x86_64" => "amd64",
        "x86" => "x86",
        other => other,
    }
}
