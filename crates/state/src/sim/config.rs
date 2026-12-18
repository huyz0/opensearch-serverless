//! The shape of a simulated cluster.

use crate::raft::Config;

/// The shape of one simulated cluster.
#[derive(Clone, Debug)]
pub struct SimConfig {
    /// Replicas in the group.
    pub nodes: usize,
    /// The seed of the run.
    pub seed: u64,
    /// Chance in a thousand that a message is lost.
    pub drop: u64,
    /// Chance in a thousand that a message is sent twice.
    pub dup: u64,
    /// Message delay, in ticks, from and to.
    pub delay: (u64, u64),
    /// Fsync time, in ticks, from and to.
    pub fsync: (u64, u64),
    /// Ticks of virtual time between two of a replica's clock ticks, drawn
    /// for each replica at its start, from and to: replicas whose clocks
    /// run at different rates.
    pub skew: (u64, u64),
    /// Chance in a thousand that each unsynced write survives a crash
    /// (a prefix of them does).
    pub torn: u64,
    /// The replicas' settings (seed and bug as given).
    pub raft: Config,
    /// Registers each replica starts with, as a snapshot at index 1 (a
    /// child group's cut, ADR 0906); empty for a group that starts empty.
    pub seeds: Vec<crate::kv::Kv>,
    /// Ticks a client waits for an answer.
    pub client_timeout: u64,
    /// Bytes a log segment grows to before the next one starts.
    pub segment_bytes: u64,
    /// Chance in a thousand that a log sync fails.
    pub sync_fail: u64,
    /// A fault to plant in every replica's log.
    pub wal_bug: crate::wal::WalBug,
    /// A snapshot is taken when this many entries were applied since the
    /// last (0 for never).
    pub snapshot_every: u64,
    /// Bytes of a snapshot file sent in one message.
    pub snapshot_chunk: usize,
    /// A fault to plant in the host's snapshot handling.
    pub snap_bug: SnapBug,
    /// Replicas that start as the group's voters; the rest of `nodes` start
    /// as joiners with no configuration (0 for all).
    pub bootstrap: usize,
}

/// A deliberately planted fault in how the host handles snapshots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SnapBug {
    /// The real behaviour.
    #[default]
    None,
    /// The log is cut before the snapshot is durable.
    CompactBeforeDurable,
    /// A snapshot file with no trailer is loaded.
    TrustTornSnapshot,
    /// A snapshot carries the configuration in effect (which may include a
    /// change not yet committed) instead of the one at its index.
    ConfigNotAtIndex,
}

impl SimConfig {
    /// A calm 3-replica cluster.
    pub fn new(seed: u64) -> Self {
        Self {
            nodes: 3,
            seed,
            drop: 0,
            dup: 0,
            delay: (1, 3),
            fsync: (1, 3),
            skew: (1, 3),
            torn: 500,
            raft: Config {
                seed,
                ..Config::default()
            },
            client_timeout: 120,
            segment_bytes: 64 << 20,
            sync_fail: 0,
            wal_bug: crate::wal::WalBug::None,
            snapshot_every: 0,
            snapshot_chunk: 1 << 20,
            snap_bug: SnapBug::None,
            bootstrap: 0,
            seeds: Vec::new(),
        }
    }
}

impl SimConfig {
    /// How many replicas are voters at the start.
    #[must_use]
    pub fn bootstrap_count(&self) -> usize {
        if self.bootstrap == 0 {
            self.nodes
        } else {
            self.bootstrap.min(self.nodes)
        }
    }
}
