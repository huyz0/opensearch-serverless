//! docs/specs/stock-member AC-8: the node binary started as a stock member
//! starts no serverless thread and opens no socket but its transport. It is
//! given no object store at all, so a serverless path it reached would fail
//! its start rather than pass unseen; it listens, and stops on `SIGTERM`.

#![cfg(all(feature = "stock", target_os = "linux"))]
// The thread names and sockets are read from /proc; the log is read by line.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeSet;
use std::io::BufRead;
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The threads a member runs, by the 15 bytes Linux keeps of a name: the
/// main thread, the follower's, the data plane's (which, with no object
/// store, opens nothing), and the transport server's, its write lane's and
/// handshake's among them.
const THREADS: [&str; 7] = [
    "oss-node",
    "stock-coordinat",
    "stock-data-plan",
    "transport-accep",
    "transport-hands",
    "transport-lane-",
    "transport-worke",
];

/// A port nothing listens on: bound, then let go.
fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .expect("a port")
        .port()
}

/// The names of `pid`'s threads.
fn thread_names(pid: u32) -> BTreeSet<String> {
    std::fs::read_dir(format!("/proc/{pid}/task"))
        .expect("tasks")
        .flatten()
        .filter_map(|t| std::fs::read_to_string(t.path().join("comm")).ok())
        .map(|n| n.trim_end().to_owned())
        .collect()
}

/// The TCP ports `pid` listens on.
fn listening(pid: u32) -> BTreeSet<u16> {
    let mine: BTreeSet<u64> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("fds")
        .flatten()
        .filter_map(|e| std::fs::read_link(e.path()).ok())
        .filter_map(|l| {
            let s = l.to_string_lossy().into_owned();
            s.strip_prefix("socket:[")?
                .strip_suffix(']')?
                .parse::<u64>()
                .ok()
        })
        .collect();
    ["tcp", "tcp6"]
        .iter()
        .flat_map(|table| {
            let text =
                std::fs::read_to_string(format!("/proc/{pid}/net/{table}")).unwrap_or_default();
            text.lines()
                .skip(1)
                .filter_map(|line| {
                    let f: Vec<&str> = line.split_whitespace().collect();
                    let (local, state, inode) = (f.get(1)?, f.get(3)?, f.get(9)?);
                    if !mine.contains(&inode.parse().ok()?) || *state != "0A" {
                        return None;
                    }
                    u16::from_str_radix(local.rsplit(':').next()?, 16).ok()
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// How many ports a start tries: a port is let go before the node binds it,
/// so a test running beside this one may take it first.
const STARTS: usize = 5;

/// The node binary started as a stock member on a free port, once it has
/// logged "stock member listening", that port, and the seed it asks, held
/// until dropped. A start whose port was taken
/// between [`free_port`] and its bind is retried on another.
fn start_member() -> (std::process::Child, u16, TcpListener) {
    // A seed nobody answers, held for the test: a port let go could be taken
    // by a parallel test's transport, which would answer the follower and
    // start a client thread. Nothing accepts here, so its handshake waits.
    let seed = TcpListener::bind("127.0.0.1:0").expect("a seed port");
    let seed_port = seed.local_addr().expect("the seed's address").port();
    let mut last = String::new();
    for _ in 0..STARTS {
        let port = free_port();
        let mut child = Command::new(env!("CARGO_BIN_EXE_oss-node"))
            .env_clear()
            .env("OSS_NODE_COORDINATION", "stock")
            .env("OSS_CLUSTER", "c1")
            .env("OSS_NODE_ID", "rust-1")
            .env("OSS_TRANSPORT_ADDR", format!("127.0.0.1:{port}"))
            // The member stays a candidate.
            .env("OSS_DISCOVERY_SEED_HOSTS", format!("127.0.0.1:{seed_port}"))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the node binary starts");
        let stderr = child.stderr.take().expect("stderr");
        let mut lines = std::io::BufReader::new(stderr).lines();
        let line = lines
            .by_ref()
            .map_while(Result::ok)
            .find(|l| l.contains("stock member listening") || l.contains("\"ERROR\""))
            .unwrap_or_default();
        if line.contains("stock member listening") {
            // The rest of the log is drained, so the member never blocks
            // writing to a full pipe.
            std::thread::spawn(move || lines.map_while(Result::ok).for_each(drop));
            return (child, port, seed);
        }
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            line.contains(&format!("transport bind 127.0.0.1:{port}"))
                && line.contains("Address already in use"),
            "{line}"
        );
        last = line;
    }
    panic!("no free port in {STARTS} starts: {last}");
}

#[test]
fn a_stock_member_runs_only_its_own_threads_and_its_transport() {
    let (mut child, port, _seed) = start_member();
    let pid = child.id();
    // The follower has asked its seed a few times by now.
    std::thread::sleep(Duration::from_secs(2));
    let names = thread_names(pid);
    let unexpected: Vec<_> = names
        .iter()
        .filter(|n| !THREADS.contains(&n.as_str()))
        .collect();
    assert!(unexpected.is_empty(), "threads {names:?}");
    assert!(names.contains("stock-coordinat"), "{names:?}");
    assert_eq!(listening(pid), BTreeSet::from([port]), "the transport only");
    let _ = Command::new("kill")
        .arg("-TERM")
        .arg(pid.to_string())
        .status();
    let until = Instant::now()
        .checked_add(Duration::from_secs(10))
        .expect("a deadline");
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        assert!(Instant::now() < until, "still running 10 s after SIGTERM");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{status}");
}
