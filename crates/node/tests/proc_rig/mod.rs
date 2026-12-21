//! Nodes that are processes of their own over a suite rig's object store:
//! a node can be stopped with a signal, and a fleet's nodes do not share
//! one process's threads and allocator.

// Each test file uses part of the rig.
#![allow(dead_code)]

use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};

use crate::suite_rig::{self, Cluster, Reply, wait_for};

/// A node that is its own process; resumed and killed when dropped, so a
/// stopped child is not left behind.
pub struct Proc {
    child: Child,
    /// The node's HTTP address.
    pub http: SocketAddr,
    /// The node's transport port, on 127.0.0.1.
    pub transport: u16,
}

impl Proc {
    /// Sends the process signal `name` (`STOP`, `CONT`).
    pub fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .arg(format!("-{name}"))
            .arg(self.child.id().to_string())
            .status()
            .expect("kill runs");
        assert!(status.success(), "kill -{name} failed");
    }

    /// Sends a request to the node.
    pub fn call(&self, method: &str, target: &str, body: Option<&str>) -> Reply {
        suite_rig::request(self.http, method, target, body.map(str::as_bytes))
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        if let Ok(Some(_)) = self.child.try_wait() {
            return;
        }
        let _ = Command::new("kill")
            .arg("-CONT")
            .arg(self.child.id().to_string())
            .status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A free port outside the ephemeral range for a child to bind later.
pub fn free_port() -> u16 {
    suite_rig::support::ports::spare_port()
}

/// Starts node `id` in `zone` over `cluster`'s store; waits until it answers.
pub fn spawn(cluster: &Cluster, id: &str, zone: &str) -> Proc {
    spawn_in(cluster, id, zone, None)
}

/// [`spawn`], the process placed first in the cgroup whose `cgroup.procs`
/// file is `procs`, when given, so every socket it opens belongs to it.
pub fn spawn_in(cluster: &Cluster, id: &str, zone: &str, procs: Option<&std::path::Path>) -> Proc {
    let (endpoint, bucket, region, access, secret) = cluster.store();
    let http: SocketAddr = format!("127.0.0.1:{}", free_port()).parse().expect("addr");
    let transport = free_port();
    let binary = env!("CARGO_BIN_EXE_oss-node");
    let mut command = match procs {
        None => Command::new(binary),
        Some(procs) => {
            let mut c = Command::new("sh");
            c.arg("-c")
                .arg("echo $$ > \"$0\" && exec \"$1\"")
                .arg(procs)
                .arg(binary);
            c
        }
    };
    let child = command
        .env("OSS_NODE_ID", id)
        .env("OSS_STORE", "s3")
        .env("OSS_S3_ENDPOINT", endpoint)
        .env("OSS_S3_BUCKET", bucket)
        .env("OSS_S3_REGION", region)
        .env("OSS_S3_ACCESS_KEY", access)
        .env("OSS_S3_SECRET_KEY", secret)
        .env("OSS_HTTP_ADDR", http.to_string())
        .env("OSS_TRANSPORT_ADDR", format!("127.0.0.1:{transport}"))
        .env("OSS_MEMORY_BYTES", "8589934592")
        .env("OSS_NODE_ATTR_ZONE", zone)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("the node binary starts");
    let mut proc = Proc {
        child,
        http,
        transport,
    };
    wait_for("the process answers", 30, || {
        if let Some(status) = proc.child.try_wait().expect("check node status") {
            panic!("{id} exited at start ({status}), HTTP {http}, transport {transport}");
        }
        std::net::TcpStream::connect(http).is_ok()
            && suite_rig::support::try_request(http, "GET", "/_cluster/health", None)
                .is_some_and(|r| r.status == 200)
    });
    proc
}
