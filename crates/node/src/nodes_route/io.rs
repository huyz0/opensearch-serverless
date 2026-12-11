//! What this node's disks and transport have done, measured on the node for
//! the `fs` and `transport` sections of `_nodes/stats`. Nothing here asks a
//! peer or the store: the file system is read with `statvfs`, `/proc` and
//! the kernel's counters, and the transport's frames are counted by atomics
//! its server and client write once per frame.

use std::path::PathBuf;
use std::sync::Arc;

use super::NodesService;

pub(super) mod fs;

/// The transport's counters at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransportCounts {
    /// Inbound channels open.
    pub server_open: u64,
    /// Outbound sockets open.
    pub outbound: u64,
    /// Frames received.
    pub rx_count: u64,
    /// Wire bytes of the frames received.
    pub rx_bytes: u64,
    /// Frames sent.
    pub tx_count: u64,
    /// Wire bytes of the frames sent.
    pub tx_bytes: u64,
}

/// Reads the transport's counters.
pub type TransportReader = Arc<dyn Fn() -> TransportCounts + Send + Sync>;

/// Where a node's local disk data lives and where its transport counts.
#[derive(Clone, Default)]
pub struct NodeIo {
    /// The directories whose file systems `fs` reports: the local store and
    /// the page cache's disk tier.
    pub(super) fs_paths: Vec<PathBuf>,
    /// The transport's counters, when this node runs a transport.
    pub(super) transport: Option<TransportReader>,
}

impl NodeIo {
    /// Reports the file system `path` is on.
    #[must_use]
    pub fn with_fs_path(mut self, path: impl Into<PathBuf>) -> Self {
        // ALLOC: one entry per configured directory, at start.
        self.fs_paths.push(path.into());
        self
    }

    /// Reports the counters `reader` reads under `transport`.
    #[must_use]
    pub fn with_transport(mut self, reader: TransportReader) -> Self {
        self.transport = Some(reader);
        self
    }

    /// The transport section's counters, zero when there is no transport.
    pub(super) fn transport_counts(&self) -> TransportCounts {
        self.transport.as_ref().map(|r| r()).unwrap_or_default()
    }
}

impl NodesService {
    /// Draws `fs` and `transport` from `io`.
    #[must_use]
    pub fn with_io(mut self, io: NodeIo) -> Self {
        self.io = io;
        self
    }
}

impl NodesService {
    /// `,"fs":{..}`: the store's and the page cache's directories, read now.
    pub(super) fn write_fs(&self, out: &mut Vec<u8>, now: i64) -> std::io::Result<()> {
        let mut dirs = self.io.fs_paths.clone();
        let cache = self.page_cache.as_ref();
        dirs.extend(cache.and_then(|c| c.config().disk_dir.clone()));
        out.extend_from_slice(b",\"fs\":");
        fs::write(out, &fs::read(&dirs), now)
    }

    /// `,"transport":{..}`: the counters the node's server and client keep.
    pub(super) fn write_transport(&self, out: &mut Vec<u8>) -> std::io::Result<()> {
        use std::io::Write;
        let t = self.io.transport_counts();
        write!(
            out,
            ",\"transport\":{{\"server_open\":{},\"total_outbound_connections\":{},\"rx_count\":{},\"rx_size_in_bytes\":{},\"tx_count\":{},\"tx_size_in_bytes\":{}}}",
            t.server_open, t.outbound, t.rx_count, t.rx_bytes, t.tx_count, t.tx_bytes
        )
    }
}
