//! What this process and its host measure, read from Linux's `/proc` for the
//! stock `_nodes/stats` and `_cluster/stats` answers (docs/specs/node-stats).
//! Each reader answers zero when its file cannot be read or parsed, as it
//! cannot elsewhere than Linux: a monitoring answer is drawn with what there
//! is, never refused for a gauge.

use std::sync::Mutex;

/// Clock ticks a second in `/proc`'s CPU times, Linux's `USER_HZ` on every
/// architecture it ships for.
const TICKS_PER_SECOND: u64 = 100;

/// One reading of this process and its host.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Sample {
    /// The process's open file descriptors.
    pub(crate) open_fds: u64,
    /// The most it may open (the soft limit).
    pub(crate) max_fds: u64,
    /// CPU time the process has used, user and system, in milliseconds.
    pub(crate) cpu_millis: u64,
    /// The process's share of one CPU since the previous reading, 0 to 100.
    pub(crate) cpu_percent: u64,
    /// The host's busy share since the previous reading, 0 to 100.
    pub(crate) os_cpu_percent: u64,
    /// The process's resident and virtual memory, in bytes.
    pub(crate) resident: u64,
    pub(crate) virtual_bytes: u64,
    /// The host's load averages over 1, 5 and 15 minutes.
    pub(crate) load: [f64; 3],
    /// The host's memory and swap, in bytes.
    pub(crate) mem_total: u64,
    pub(crate) mem_available: u64,
    pub(crate) swap_total: u64,
    pub(crate) swap_free: u64,
    /// The process's threads.
    pub(crate) threads: u64,
}

/// The CPU counters a percent is taken between.
#[derive(Clone, Copy, Default)]
struct Ticks {
    /// The host's busy and total ticks, from `/proc/stat`.
    busy: u64,
    total: u64,
    /// The process's ticks, from `/proc/self/stat`.
    process: u64,
}

/// Reads samples, keeping the last CPU counters so each percent covers the
/// time since the previous reading.
#[derive(Default)]
pub(crate) struct Sampler {
    last: Mutex<Option<Ticks>>,
}

impl Sampler {
    /// A reading now.
    pub(crate) fn sample(&self) -> Sample {
        let status = read_small("/proc/self/status");
        let meminfo = read_small("/proc/meminfo");
        let (busy, total) = host_ticks(&read_small("/proc/stat"));
        let process = process_ticks(&read_small("/proc/self/stat"));
        let now = Ticks {
            busy,
            total,
            process,
        };
        let before = {
            let mut last = self
                .last
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            last.replace(now)
        };
        let (cpu_percent, os_cpu_percent) = before.map_or((0, 0), |b| percents(b, now));
        Sample {
            open_fds: open_fds(),
            max_fds: max_fds(&read_small("/proc/self/limits")),
            cpu_millis: process.saturating_mul(1_000) / TICKS_PER_SECOND,
            cpu_percent,
            os_cpu_percent,
            resident: kib_field(&status, "VmRSS:"),
            virtual_bytes: kib_field(&status, "VmSize:"),
            load: load_average(&read_small("/proc/loadavg")),
            mem_total: kib_field(&meminfo, "MemTotal:"),
            mem_available: kib_field(&meminfo, "MemAvailable:"),
            swap_total: kib_field(&meminfo, "SwapTotal:"),
            swap_free: kib_field(&meminfo, "SwapFree:"),
            threads: count_field(&status, "Threads:"),
        }
    }
}

/// The most of one `/proc` file read: its status files are a few KiB, and
/// `/proc/stat` a line a CPU.
const MAX_FILE_BYTES: usize = 64 << 10;

/// Peak scratch for a sample, including retained status and memory info,
/// one additional read and allocation growth when UTF-8 needs replacement.
pub(crate) const SAMPLE_SCRATCH_BYTES: usize = 24 * MAX_FILE_BYTES + (4 << 10);

/// A `/proc` file's text, at most [`MAX_FILE_BYTES`], empty when it cannot
/// be read.
pub(crate) fn read_small(path: &str) -> String {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    // ALLOC: one file's bytes, at most MAX_FILE_BYTES.
    let mut buf = vec![0u8; MAX_FILE_BYTES];
    let mut filled = 0;
    while let Some(rest) = buf.get_mut(filled..).filter(|r| !r.is_empty()) {
        match file.read(rest) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled = filled.saturating_add(n),
        }
    }
    String::from_utf8_lossy(buf.get(..filled).unwrap_or_default()).into_owned()
}

/// The process's and the host's CPU percent between two readings, each
/// against every CPU of the host, as the JVM's process and system loads
/// that stock reports are.
fn percents(before: Ticks, now: Ticks) -> (u64, u64) {
    let total = now.total.saturating_sub(before.total);
    let share = |ticks: u64| {
        ticks
            .saturating_mul(100)
            .checked_div(total)
            .unwrap_or(0)
            .min(100)
    };
    (
        share(now.process.saturating_sub(before.process)),
        share(now.busy.saturating_sub(before.busy)),
    )
}

/// A `Name:   12` line of a `/proc` status file, as a count.
fn count_field(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .unwrap_or(0)
}

/// A `Name:   1234 kB` line of a `/proc` status file, in bytes.
fn kib_field(text: &str, name: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix(name))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse::<u64>().ok())
        .map_or(0, |kib| kib.saturating_mul(1024))
}

/// The host's busy and total ticks from the `cpu` line of `/proc/stat`:
/// idle and iowait are not busy.
fn host_ticks(text: &str) -> (u64, u64) {
    let Some(line) = text.lines().find(|l| l.starts_with("cpu ")) else {
        return (0, 0);
    };
    // Guest time is counted in user and nice already, so the last two of
    // the ten counters are left out.
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(|f| f.parse().unwrap_or(0))
        // ALLOC: the eight counters of one line.
        .collect();
    let total = fields.iter().fold(0u64, |sum, n| sum.saturating_add(*n));
    let idle = fields
        .get(3)
        .copied()
        .unwrap_or(0)
        .saturating_add(fields.get(4).copied().unwrap_or(0));
    (total.saturating_sub(idle), total)
}

/// The process's user and system ticks from `/proc/self/stat`, whose second
/// field (the command) may hold spaces, so fields are counted after its `)`.
fn process_ticks(text: &str) -> u64 {
    let Some((_, rest)) = text.rsplit_once(')') else {
        return 0;
    };
    // After the command: state is the first field, utime the 12th, stime the 13th.
    let mut fields = rest.split_whitespace().skip(11);
    let utime: u64 = fields.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    let stime: u64 = fields.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    utime.saturating_add(stime)
}

/// The soft limit on open files from `/proc/self/limits`.
fn max_fds(text: &str) -> u64 {
    text.lines()
        .find_map(|line| line.strip_prefix("Max open files"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// The three load averages from `/proc/loadavg`.
fn load_average(text: &str) -> [f64; 3] {
    let mut fields = text.split_whitespace().map(|f| f.parse().unwrap_or(0.0));
    std::array::from_fn(|_| fields.next().unwrap_or(0.0))
}

/// The entries of `/proc/self/fd`, less the one the listing itself opens.
fn open_fds() -> u64 {
    std::fs::read_dir("/proc/self/fd").map_or(0, |dir| (dir.count() as u64).saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_proc_file_is_read_as_linux_writes_it() {
        let status = "Name:\toss\nVmSize:\t  2048 kB\nVmRSS:\t   512 kB\n";
        assert_eq!(kib_field(status, "VmRSS:"), 512 * 1024);
        assert_eq!(kib_field(status, "VmSize:"), 2048 * 1024);
        assert_eq!(kib_field(status, "VmSwap:"), 0);
        assert_eq!(count_field("Name:\tx\nThreads:\t17\n", "Threads:"), 17);
        assert_eq!(count_field(status, "Threads:"), 0);
        let stat = "cpu  10 0 10 70 10 0 0 0 5 5\ncpu0 1 2 3 4 5\n";
        assert_eq!(host_ticks(stat), (20, 100), "guest time counted once");
        assert_eq!(host_ticks("intr 1"), (0, 0));
        let mine = "42 (a b) S 1 1 1 0 -1 0 0 0 0 0 300 200 0 0 20 0";
        assert_eq!(process_ticks(mine), 500);
        assert_eq!(process_ticks("garbage"), 0);
        let limits = "Limit Soft Hard Units\nMax open files            1048576              1048576              files\n";
        assert_eq!(max_fds(limits), 1_048_576);
        assert_eq!(load_average("0.50 1.25 2.00 1/100 7"), [0.5, 1.25, 2.0]);
        assert_eq!(load_average(""), [0.0; 3]);
    }

    #[test]
    fn a_percent_covers_the_time_since_the_previous_reading() {
        let before = Ticks {
            busy: 100,
            total: 1_000,
            process: 10,
        };
        let now = Ticks {
            busy: 600,
            total: 2_000,
            process: 260,
        };
        assert_eq!(percents(before, now), (25, 50), "both against every CPU");
        assert_eq!(percents(before, before), (0, 0));
        assert_eq!(percents(now, before), (0, 0), "a counter that went back");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_reads_as_alive() {
        let sampler = Sampler::default();
        let first = sampler.sample();
        assert!(
            first.open_fds > 0 && first.max_fds >= first.open_fds,
            "{first:?}"
        );
        assert!(
            first.resident > 0 && first.mem_total > first.resident,
            "{first:?}"
        );
        assert_eq!(first.cpu_percent, 0, "no previous reading");
        let second = sampler.sample();
        assert!(second.cpu_millis >= first.cpu_millis);
    }
}
