//! The quorum write log's settings. The replica's (docs/specs/ebs-quorum-log,
//! part 1b): whether this node serves as a replica of other nodes' logs,
//! its transport lane and its journal's size, all read once at start. The
//! writer's (docs/specs/ebs-quorum-writer W7): whether this node writes
//! `ebs` shards to a quorum log, read at start, and how it waits, read
//! with every register poll.

use oss_types::settings::{BoolSetting, IntSetting, LongSetting, Scope, Setting, Source};

/// `serverless.wal.node_log.quorum.replica.enabled`: whether this node keeps
/// replicas of other nodes' quorum write logs, in `quorum-log/` of its local
/// copy directory. Off by default; read at start.
pub const REPLICA_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.quorum.replica.enabled",
    false,
    Scope::Node,
    "Whether this node keeps replicas of other nodes' quorum write logs in its local copy directory; read at start. True by default, and stored at the first start, where every index is ebs (serverless.state.shards.backend: group).",
);

/// `serverless.wal.node_log.quorum.replica.workers`: workers of the lane that
/// answers the replica's actions. A worker is held until its group's fsync,
/// so at most this many calls share one fsync (provisional default).
pub const REPLICA_WORKERS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.replica.workers",
    16,
    1,
    256,
    Scope::Node,
    "Workers of the lane answering quorum write log replica actions; read at start.",
);

/// `serverless.wal.node_log.quorum.replica.queue`: replica calls that may
/// wait for a worker; past it a call is refused busy.
pub const REPLICA_QUEUE: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.replica.queue",
    32,
    1,
    1_024,
    Scope::Node,
    "Quorum write log replica calls queued before this node answers busy; read at start.",
);

/// `serverless.wal.node_log.quorum.replica.max_bytes`: journal bytes past
/// which appends are refused full (64 GiB; at least 256 MiB).
pub const REPLICA_MAX_BYTES: LongSetting = LongSetting::new(
    "serverless.wal.node_log.quorum.replica.max_bytes",
    64 << 30,
    256 << 20,
    1 << 50,
    Scope::Node,
    "Bytes of quorum write log journal this node keeps before refusing appends; read at start.",
);

/// `serverless.wal.node_log.quorum.enabled`: whether this node writes the
/// records of `ebs` shards to a quorum log on its own replica and two
/// peers'. Off by default; read at start.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.quorum.enabled",
    false,
    Scope::Node,
    "Whether this node writes ebs shards' records to a quorum write log; read at start. True by default, and stored at the first start, where every index is ebs (serverless.state.shards.backend: group).",
);

/// `serverless.wal.node_log.quorum.ack_timeout_millis`: how long one
/// append waits for its quorum before it is unknown (provisional default;
/// at least 200 ms, so a slow fsync alone does not end the epoch).
pub const ACK_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.ack_timeout_millis",
    2_000,
    200,
    60_000,
    Scope::Node,
    "Milliseconds one quorum write log append waits for a quorum before its outcome is unknown.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.max_unknown`: unknown appends in a row
/// that end the epoch (at least 2, so one lost answer does not).
pub const MAX_UNKNOWN: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.max_unknown",
    8,
    2,
    1_000,
    Scope::Node,
    "Quorum write log appends of unknown outcome in a row that end the epoch.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.lag_entries`: how far behind a peer may
/// be and still get a new entry in its catch-up run.
pub const LAG_ENTRIES: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.lag_entries",
    4_096,
    1,
    1 << 20,
    Scope::Node,
    "Entries a quorum write log peer may lag and still be sent new entries with its catch-up.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.window_micros`: how long a quorum log
/// window stays open after its first record; 0 sends it as soon as no
/// append is in flight (measured: a floor helps closed-loop clients and
/// costs a lone writer, docs/specs/ebs-quorum-writer).
pub const WINDOW_MICROS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.window_micros",
    0,
    0,
    100_000,
    Scope::Node,
    "Microseconds a quorum write log window stays open after its first record; 0 sends it once no append is in flight.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.seal_timeout_millis`: how long the
/// seal calls of closing a quorum epoch may take before the answers in
/// hand decide, in a takeover and in a writer's own next open
/// (docs/specs/ebs-quorum-takeover D9).
pub const SEAL_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.seal_timeout_millis",
    5_000,
    100,
    60_000,
    Scope::Node,
    "Milliseconds the seal calls of closing a quorum write log epoch may take before the answers in hand decide.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.roll_after_seconds`: how long a peer
/// may stay behind the landed entries before the writer rolls its epoch
/// to a set without it; 0 never rolls. 30 by default: a roll costs nothing
/// while every peer keeps up, and one stall of about 100 ms when one fails
/// (measured, docs/specs/ebs-quorum-roll).
pub const ROLL_AFTER_SECONDS: IntSetting = IntSetting::new(
    "serverless.wal.node_log.quorum.roll_after_seconds",
    30,
    0,
    600,
    Scope::Node,
    "Seconds a quorum write log peer may stay behind before the writer rolls to a new epoch without it; 0 never rolls.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.degraded_zones`: with fewer than two
/// other zones answering (a zone lost), open the quorum write log on two
/// peers in the one other zone instead of refusing writes. On by default:
/// every ack still lands in two zones; the cost is that while degraded the
/// epoch can be closed only with that zone (docs/specs/ebs-zone-loss-writes Z3).
pub const DEGRADED_ZONES: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.quorum.degraded_zones",
    true,
    Scope::Node,
    "With fewer than two other zones answering, write the quorum log on two peers in the one other zone instead of refusing writes.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.publish_on_roll`: whether a writer that
/// rolled its quorum epoch past a failing peer publishes at once every
/// shard holding unpublished writes, whatever its refresh interval, so the
/// rolled epoch's two copies are relied on for about one publish
/// (docs/specs/ebs-quorum-roll R-d). On by default.
pub const PUBLISH_ON_ROLL: BoolSetting = BoolSetting::new(
    "serverless.wal.node_log.quorum.publish_on_roll",
    true,
    Scope::Node,
    "After a quorum write log roll past a failing peer, publish every shard with unpublished writes at once, whatever its refresh interval.",
)
.dynamic();

/// Whether `source` (the cluster register) has writers publish after a
/// roll past a failing peer.
#[must_use]
pub fn publish_on_roll(source: &dyn Source) -> bool {
    PUBLISH_ON_ROLL
        .get(source)
        .unwrap_or_else(|_| PUBLISH_ON_ROLL.default())
}

/// `serverless.wal.node_log.quorum.max_unpublished_millis`: how long a
/// shard on node disks may hold log records it has not published (its
/// publishes not confirmed by enough copies) before writes to it are
/// refused 429; 0 never refuses. Ten minutes by default (docs/specs/ebs-accept,
/// EA-vi design L): its records hold back the trim of its whole epoch.
pub const MAX_UNPUBLISHED_MILLIS: LongSetting = LongSetting::new(
    "serverless.wal.node_log.quorum.max_unpublished_millis",
    600_000,
    0,
    86_400_000,
    Scope::Node,
    "Milliseconds a shard on node disks may hold quorum write log records unpublished before its writes are refused 429; 0 never refuses.",
)
.dynamic();

/// `serverless.wal.node_log.quorum.max_unpublished_bytes`: the bytes this
/// node's quorum write log may hold for shards that have not published
/// before every write to its quorum-log shards is refused 429; 0 never
/// refuses. 16 GiB by default, a quarter of the replica journal's default
/// bound; the epoch being written is rolled at a quarter of it, so a
/// stuck shard's epoch stops growing (docs/specs/ebs-accept, EA-vi design L).
pub const MAX_UNPUBLISHED_BYTES: LongSetting = LongSetting::new(
    "serverless.wal.node_log.quorum.max_unpublished_bytes",
    16 << 30,
    0,
    1 << 50,
    Scope::Node,
    "Bytes this node's quorum write log may hold for unpublished shards before every write to them is refused 429 (the epoch rolls at a quarter of it); 0 never refuses.",
)
.dynamic();

/// The backstop `source` (the cluster register) sets, in bytes; a value
/// out of bounds keeps the default.
#[must_use]
pub fn unpublished_bytes(source: &dyn Source) -> u64 {
    let value = MAX_UNPUBLISHED_BYTES
        .get(source)
        .unwrap_or_else(|_| MAX_UNPUBLISHED_BYTES.default());
    u64::try_from(value).unwrap_or(0)
}

/// The unpublished bound `source` (the cluster register) sets; a value
/// out of bounds keeps the default.
#[must_use]
pub fn unpublished_bound(source: &dyn Source) -> std::time::Duration {
    let value = MAX_UNPUBLISHED_MILLIS
        .get(source)
        .unwrap_or_else(|_| MAX_UNPUBLISHED_MILLIS.default());
    std::time::Duration::from_millis(u64::try_from(value).unwrap_or(0))
}

/// How the quorum log writer waits, as `source` (the cluster register)
/// sets it; a value out of bounds keeps the default.
#[cfg(feature = "writer")]
#[must_use]
pub fn writer_config(source: &dyn Source) -> oss_writer::log::quorum::QuorumConfig {
    let int = |setting: IntSetting| {
        let value = setting.get(source).unwrap_or_else(|_| setting.default());
        u64::try_from(value).unwrap_or(0)
    };
    oss_writer::log::quorum::QuorumConfig {
        ack_timeout: std::time::Duration::from_millis(int(ACK_TIMEOUT_MILLIS)),
        max_unknown: u32::try_from(int(MAX_UNKNOWN)).unwrap_or(u32::MAX),
        lag_entries: int(LAG_ENTRIES),
        window: std::time::Duration::from_micros(int(WINDOW_MICROS)),
        seal_timeout: std::time::Duration::from_millis(int(SEAL_TIMEOUT_MILLIS)),
        roll_after: std::time::Duration::from_secs(int(ROLL_AFTER_SECONDS)),
        roll_held_bytes: unpublished_bytes(source) / 4,
        degraded_zones: DEGRADED_ZONES
            .get(source)
            .unwrap_or_else(|_| DEGRADED_ZONES.default()),
        ..oss_writer::log::quorum::QuorumConfig::default()
    }
}

/// The quorum log replica a node runs (docs/specs/ebs-quorum-log, part 1b).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuorumConfig {
    /// Workers of its lane.
    pub workers: usize,
    /// Calls that may wait for a worker.
    pub queue: usize,
    /// Journal bytes past which appends are refused.
    pub max_bytes: u64,
    /// Whether the node also writes its `ebs` shards to a quorum log, its
    /// own copy on this replica.
    pub writes: bool,
}

/// Epochs a quorum log register may keep before a warning
/// (docs/specs/ebs-quorum-takeover D5): three quarters of
/// [`oss_format::MAX_ENSEMBLE_EPOCHS`], past which opens are refused.
#[cfg(feature = "writer")]
pub const EPOCHS_HELD_WARNING: u64 = 48;

/// The warning to print once the register keeps `held` epochs: once when it
/// reaches [`EPOCHS_HELD_WARNING`], again only after it fell below it.
#[cfg(feature = "writer")]
#[must_use]
pub fn epochs_held_warning(held: u64, warned: &std::sync::atomic::AtomicBool) -> Option<String> {
    use std::sync::atomic::Ordering;
    if held < EPOCHS_HELD_WARNING {
        warned.store(false, Ordering::Relaxed);
        return None;
    }
    // ALLOC: one message, once a crossing.
    (!warned.swap(true, Ordering::Relaxed)).then(|| {
        format!(
            "quorum write log: its register keeps {held} epochs of {}; opens are refused at the bound until earlier epochs are trimmed",
            oss_format::MAX_ENSEMBLE_EPOCHS
        )
    })
}

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    REPLICA_ENABLED.setting(),
    REPLICA_WORKERS.setting(),
    REPLICA_QUEUE.setting(),
    REPLICA_MAX_BYTES.setting(),
    ENABLED.setting(),
    ACK_TIMEOUT_MILLIS.setting(),
    MAX_UNKNOWN.setting(),
    LAG_ENTRIES.setting(),
    WINDOW_MICROS.setting(),
    SEAL_TIMEOUT_MILLIS.setting(),
    ROLL_AFTER_SECONDS.setting(),
    DEGRADED_ZONES.setting(),
    PUBLISH_ON_ROLL.setting(),
    MAX_UNPUBLISHED_MILLIS.setting(),
    MAX_UNPUBLISHED_BYTES.setting(),
];

#[cfg(all(test, feature = "writer"))]
mod tests {
    use std::collections::BTreeMap;
    use std::time::Duration;

    use std::sync::atomic::AtomicBool;

    use super::{
        ACK_TIMEOUT_MILLIS, ENABLED, LAG_ENTRIES, MAX_UNKNOWN, MAX_UNPUBLISHED_BYTES,
        MAX_UNPUBLISHED_MILLIS, ROLL_AFTER_SECONDS, SEAL_TIMEOUT_MILLIS, WINDOW_MICROS,
        epochs_held_warning, unpublished_bound, unpublished_bytes, writer_config,
    };

    #[test]
    fn the_backstop_is_dynamic_16_gib_unset_and_the_epoch_rolls_at_a_quarter() {
        assert!(MAX_UNPUBLISHED_BYTES.setting().dynamic);
        let none: BTreeMap<String, String> = BTreeMap::new();
        assert_eq!(unpublished_bytes(&none), 16 << 30);
        assert_eq!(writer_config(&none).roll_held_bytes, 4 << 30);
        let key = "serverless.wal.node_log.quorum.max_unpublished_bytes";
        let off: BTreeMap<String, String> = [(key.to_owned(), "0".to_owned())].into();
        assert_eq!(unpublished_bytes(&off), 0);
        assert_eq!(writer_config(&off).roll_held_bytes, 0, "no roll either");
    }

    #[test]
    fn the_unpublished_bound_is_dynamic_ten_minutes_unset_and_zero_off() {
        assert!(MAX_UNPUBLISHED_MILLIS.setting().dynamic);
        let none: BTreeMap<String, String> = BTreeMap::new();
        assert_eq!(unpublished_bound(&none), Duration::from_secs(600));
        let key = "serverless.wal.node_log.quorum.max_unpublished_millis";
        let off: BTreeMap<String, String> = [(key.to_owned(), "0".to_owned())].into();
        assert_eq!(unpublished_bound(&off), Duration::ZERO);
        let bad: BTreeMap<String, String> = [(key.to_owned(), "-5".to_owned())].into();
        assert_eq!(unpublished_bound(&bad), Duration::from_secs(600));
    }

    #[test]
    fn epochs_held_warns_once_a_crossing() {
        let warned = AtomicBool::new(false);
        assert_eq!(epochs_held_warning(47, &warned), None);
        assert!(epochs_held_warning(48, &warned).is_some_and(|w| w.contains("48 epochs of 64")));
        assert_eq!(epochs_held_warning(50, &warned), None, "once");
        assert_eq!(epochs_held_warning(10, &warned), None);
        assert!(
            epochs_held_warning(49, &warned).is_some(),
            "again after it fell"
        );
    }

    #[test]
    fn the_writer_waits_follow_updates_and_the_switch_is_read_at_start() {
        assert!(ACK_TIMEOUT_MILLIS.setting().dynamic);
        assert!(MAX_UNKNOWN.setting().dynamic);
        assert!(LAG_ENTRIES.setting().dynamic);
        assert!(WINDOW_MICROS.setting().dynamic);
        assert!(SEAL_TIMEOUT_MILLIS.setting().dynamic);
        assert!(ROLL_AFTER_SECONDS.setting().dynamic);
        assert!(!ENABLED.setting().dynamic);
    }

    #[test]
    fn the_writer_takes_its_defaults_and_follows_the_register() {
        let none: BTreeMap<String, String> = BTreeMap::new();
        let config = writer_config(&none);
        assert_eq!(
            (config.ack_timeout, config.max_unknown, config.lag_entries),
            (Duration::from_secs(2), 8, 4_096)
        );
        assert_eq!(config.window, Duration::ZERO);
        assert_eq!(config.seal_timeout, Duration::from_secs(5));
        assert_eq!(config.roll_after, Duration::from_secs(30));
        assert!(config.degraded_zones, "on by default");
        assert!(super::DEGRADED_ZONES.setting().dynamic);
        assert!(super::publish_on_roll(&none), "on by default");
        assert!(super::PUBLISH_ON_ROLL.setting().dynamic);
        let off: BTreeMap<String, String> = [(
            "serverless.wal.node_log.quorum.publish_on_roll".to_owned(),
            "false".to_owned(),
        )]
        .into();
        assert!(!super::publish_on_roll(&off));
        let set: BTreeMap<String, String> = [
            ("serverless.wal.node_log.quorum.ack_timeout_millis", "750"),
            ("serverless.wal.node_log.quorum.max_unknown", "3"),
            ("serverless.wal.node_log.quorum.lag_entries", "0"),
            ("serverless.wal.node_log.quorum.window_micros", "250"),
            ("serverless.wal.node_log.quorum.seal_timeout_millis", "1500"),
            ("serverless.wal.node_log.quorum.roll_after_seconds", "0"),
            ("serverless.wal.node_log.quorum.degraded_zones", "false"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let config = writer_config(&set);
        assert_eq!(config.ack_timeout, Duration::from_millis(750));
        assert_eq!(config.max_unknown, 3);
        assert_eq!(config.lag_entries, 4_096, "out of bounds keeps the default");
        assert_eq!(config.window, Duration::from_micros(250));
        assert_eq!(config.seal_timeout, Duration::from_millis(1500));
        assert_eq!(config.roll_after, Duration::ZERO, "0 never rolls");
        assert!(!config.degraded_zones);
        let low: BTreeMap<String, String> = [
            ("serverless.wal.node_log.quorum.ack_timeout_millis", "199"),
            ("serverless.wal.node_log.quorum.max_unknown", "1"),
            ("serverless.wal.node_log.quorum.window_micros", "100001"),
            ("serverless.wal.node_log.quorum.seal_timeout_millis", "99"),
            ("serverless.wal.node_log.quorum.roll_after_seconds", "601"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let config = writer_config(&low);
        assert_eq!(
            (config.ack_timeout, config.max_unknown),
            (Duration::from_secs(2), 8),
            "below the floors keeps the defaults"
        );
        assert_eq!(config.window, Duration::ZERO, "past the bound keeps 0");
        assert_eq!(config.seal_timeout, Duration::from_secs(5));
        assert_eq!(
            config.roll_after,
            Duration::from_secs(30),
            "past the bound keeps the default"
        );
    }
}
