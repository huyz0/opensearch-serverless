//! The `os`, `process` and `plugins` sections of `GET /_nodes`, drawn for the
//! node that answers only: a lease carries no host facts, and a node never
//! asks a peer. Everything is read from this process, with no store request.

use std::io::Write;

use oss_rest::write_json_str;

use crate::info_route::STOCK_VERSION;

/// Which of the sections the request asked for.
#[derive(Clone, Copy)]
pub(super) struct Wanted {
    pub(super) os: bool,
    pub(super) process: bool,
    pub(super) plugins: bool,
}

/// Stock's name for the machine architecture `arch`.
fn stock_arch(arch: &str) -> &str {
    match arch {
        "x86_64" => "amd64",
        other => other,
    }
}

/// The operating system's name as stock writes it for Rust's `os`.
fn stock_os(os: &str) -> &str {
    match os {
        "linux" => "Linux",
        "macos" => "Mac OS X",
        "windows" => "Windows",
        other => other,
    }
}

/// The kernel's release, `unknown` where it cannot be read.
fn os_version() -> String {
    let release = crate::proc_stats::read_small("/proc/sys/kernel/osrelease");
    let release = release.trim();
    // ALLOC: one short name.
    let name = if release.is_empty() {
        "unknown"
    } else {
        release
    };
    name.to_owned()
}

/// Writes `,"os":{..}`, `,"process":{..}` and `,"plugins":[..]` as asked.
///
/// `plugins` are the built-ins the node serves now, each the stock plugin
/// it stands for: its name, its description and the version of the
/// distribution. Stock's `java_version` and `classname` have no value here
/// and are left out.
pub(super) fn write(
    out: &mut Vec<u8>,
    wanted: Wanted,
    plugins: &[(&'static str, String)],
) -> std::io::Result<()> {
    if wanted.os {
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        write!(
            out,
            ",\"os\":{{\"refresh_interval_in_millis\":1000,\"name\":\"{}\",\"arch\":\"{}\",\"version\":",
            stock_os(std::env::consts::OS),
            stock_arch(std::env::consts::ARCH)
        )?;
        write_json_str(&mut *out, &os_version())?;
        write!(
            out,
            ",\"available_processors\":{cpus},\"allocated_processors\":{cpus}}}"
        )?;
    }
    if wanted.process {
        write!(
            out,
            ",\"process\":{{\"refresh_interval_in_millis\":1000,\"id\":{},\"mlockall\":false}}",
            std::process::id()
        )?;
    }
    if wanted.plugins {
        out.write_all(b",\"plugins\":[")?;
        for (i, (name, description)) in plugins.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.write_all(b"{\"name\":")?;
            write_json_str(&mut *out, name)?;
            write!(
                out,
                ",\"version\":\"{STOCK_VERSION}.0\",\"opensearch_version\":\"{STOCK_VERSION}\",\"description\":"
            )?;
            write_json_str(&mut *out, description)?;
            out.write_all(
                b",\"extended_plugins\":[],\"has_native_controller\":false,\"licensed\":false,\"type\":\"isolated\"}",
            )?;
        }
        out.push(b']');
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(wanted: Wanted, plugins: &[(&'static str, String)]) -> serde_json::Value {
        let mut out = b"{\"x\":0".to_vec();
        write(&mut out, wanted, plugins).unwrap();
        out.push(b'}');
        serde_json::from_slice(&out).expect("JSON")
    }

    #[test]
    fn rust_names_become_stock_names() {
        assert_eq!(stock_arch("x86_64"), "amd64");
        assert_eq!(stock_arch("aarch64"), "aarch64");
        assert_eq!(stock_os("linux"), "Linux");
        assert_eq!(stock_os("macos"), "Mac OS X");
        assert_eq!(stock_os("windows"), "Windows");
        assert_eq!(stock_os("freebsd"), "freebsd");
    }

    #[test]
    fn only_the_asked_sections_are_drawn() {
        let all = Wanted {
            os: true,
            process: true,
            plugins: true,
        };
        let v = drawn(all, &[("opensearch-knn", "k-NN (built in)".to_owned())]);
        assert_eq!(v["os"]["refresh_interval_in_millis"], 1000);
        assert!(v["os"]["available_processors"].as_u64().unwrap() >= 1);
        assert_eq!(v["process"]["id"], u64::from(std::process::id()));
        assert_eq!(v["process"]["mlockall"], false);
        assert_eq!(v["plugins"][0]["name"], "opensearch-knn");
        assert_eq!(v["plugins"][0]["opensearch_version"], STOCK_VERSION);
        let none = drawn(
            Wanted {
                os: false,
                process: false,
                plugins: false,
            },
            &[],
        );
        assert_eq!(none, serde_json::json!({"x": 0}));
        let os_only = drawn(
            Wanted {
                os: true,
                process: false,
                plugins: false,
            },
            &[],
        );
        assert!(os_only.get("process").is_none() && os_only.get("plugins").is_none());
    }
}
