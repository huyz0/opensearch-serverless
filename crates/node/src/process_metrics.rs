//! This node's own process and host gauges for `GET /_prometheus/metrics`,
//! read from `/proc` at scrape time ([`crate::proc_stats`]): CPU time, memory,
//! descriptors, threads, load and uptime. They are of this node alone, so the
//! series count is the same on any cluster size, and a scrape makes no blob
//! request.

use std::io::Write;

use super::{family, milli};
use crate::proc_stats::Sample;

/// Writes the families of one reading, `uptime_millis` after the start.
pub(crate) fn render(out: &mut Vec<u8>, s: &Sample, uptime_millis: u64) -> std::io::Result<()> {
    let counter = |out: &mut Vec<u8>, name: &str, help: &str, value: String| {
        family(out, name, "counter", help)?;
        writeln!(out, "{name} {value}")
    };
    let gauge = |out: &mut Vec<u8>, name: &str, help: &str, value: u64| {
        family(out, name, "gauge", help)?;
        writeln!(out, "{name} {value}")
    };
    counter(
        out,
        "oss_process_cpu_seconds_total",
        "CPU time this process has used, user and system.",
        milli(s.cpu_millis),
    )?;
    gauge(
        out,
        "oss_process_resident_memory_bytes",
        "Resident memory of this process.",
        s.resident,
    )?;
    gauge(
        out,
        "oss_process_virtual_memory_bytes",
        "Virtual memory of this process.",
        s.virtual_bytes,
    )?;
    gauge(
        out,
        "oss_process_open_fds",
        "File descriptors this process has open.",
        s.open_fds,
    )?;
    gauge(
        out,
        "oss_process_max_fds",
        "The most file descriptors this process may open.",
        s.max_fds,
    )?;
    gauge(
        out,
        "oss_process_threads",
        "Threads of this process.",
        s.threads,
    )?;
    gauge(
        out,
        "oss_os_memory_total_bytes",
        "Memory of the host.",
        s.mem_total,
    )?;
    gauge(
        out,
        "oss_os_memory_available_bytes",
        "Memory of the host that can be used without swapping.",
        s.mem_available,
    )?;
    family(
        out,
        "oss_os_load_average",
        "gauge",
        "The host's load average, by window.",
    )?;
    for (window, value) in ["1m", "5m", "15m"].iter().zip(s.load) {
        let value = if value.is_finite() { value } else { 0.0 };
        writeln!(out, "oss_os_load_average{{window=\"{window}\"}} {value:.2}")?;
    }
    counter(
        out,
        "oss_node_uptime_seconds_total",
        "Seconds since this node started.",
        milli(uptime_millis),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reading_becomes_one_sample_a_family_with_finite_numbers() {
        let s = Sample {
            open_fds: 12,
            max_fds: 1_048_576,
            cpu_millis: 1_234,
            resident: 7,
            virtual_bytes: 9,
            load: [0.5, f64::NAN, 2.0],
            mem_total: 100,
            mem_available: 40,
            threads: 3,
            ..Sample::default()
        };
        let mut out = Vec::new();
        render(&mut out, &s, 61_500).unwrap();
        let text = String::from_utf8(out).unwrap();
        for line in [
            "oss_process_cpu_seconds_total 1.234",
            "oss_process_resident_memory_bytes 7",
            "oss_process_virtual_memory_bytes 9",
            "oss_process_open_fds 12",
            "oss_process_max_fds 1048576",
            "oss_process_threads 3",
            "oss_os_memory_total_bytes 100",
            "oss_os_memory_available_bytes 40",
            "oss_os_load_average{window=\"1m\"} 0.50",
            "oss_os_load_average{window=\"5m\"} 0.00",
            "oss_os_load_average{window=\"15m\"} 2.00",
            "oss_node_uptime_seconds_total 61.500",
        ] {
            assert!(text.lines().any(|l| l == line), "{line}\n{text}");
        }
    }
}
