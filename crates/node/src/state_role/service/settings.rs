//! How a group's driver runs.

use std::sync::Arc;
use std::time::Duration;

use super::SnapshotPool;

/// How a service runs.
#[derive(Clone, Debug)]
pub struct ServiceSettings {
    /// The length of one tick.
    pub tick: Duration,
    /// Peer messages waiting for the driver, at most.
    pub peer_queue: usize,
    /// Client calls waiting for the driver, at most.
    pub client_queue: usize,
    /// Bytes the peer queue, and the call queue, hold at most while the
    /// driver is busy (one larger message is taken alone, from an empty
    /// queue). The driver takes a whole queue at a time, so a group holds up
    /// to about twice this per queue while a batch is being synced.
    pub queue_bytes: usize,
    /// How long the driver may sit in one batch, sync or export with its
    /// disk finishing nothing before the replica counts as stuck.
    pub stall: Duration,
    /// When the replica's disk last finished an operation (none: a long
    /// phase alone counts).
    pub disk_clock: Option<Arc<crate::state_role::stamped::DiskClock>>,
    /// Where snapshots are written, away from the driver (none: the driver
    /// writes them itself, holding the group's applies meanwhile).
    pub snapshots: Option<Arc<SnapshotPool>>,
    /// Threads [`ServiceSettings::with_snapshot_writers`] starts (0: none).
    pub snapshot_writers: usize,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(100),
            peer_queue: 4_096,
            client_queue: 1_024,
            queue_bytes: 64 << 20,
            stall: Duration::from_secs(5),
            disk_clock: None,
            snapshots: None,
            snapshot_writers: 0,
        }
    }
}

impl ServiceSettings {
    /// These settings with every group's snapshots written on one new
    /// pool of `snapshot_writers` threads, away from the group's driver;
    /// unchanged when that is 0.
    ///
    /// # Errors
    /// A writer thread could not be spawned.
    pub fn with_snapshot_writers(self) -> std::io::Result<Self> {
        if self.snapshot_writers == 0 {
            return Ok(self);
        }
        Ok(Self {
            snapshots: Some(SnapshotPool::start(self.snapshot_writers)?),
            ..self
        })
    }
}
