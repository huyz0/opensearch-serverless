//! The state role's settings, `serverless.state.*`, read once when the
//! node starts: a replica's timing is fixed for the life of its driver.

use std::time::Duration;

use oss_state::Config;
use oss_state::host::Settings as HostSettings;
use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, SettingError, Source};

use super::ServiceSettings;

/// `serverless.state.enabled`: run the state role on this node.
pub const ENABLED: BoolSetting = BoolSetting::new(
    "serverless.state.enabled",
    false,
    Scope::Node,
    "Run a replica of the state role (a Raft group of registers) on this node.",
);
/// `serverless.state.tick_millis`: the length of one tick.
pub const TICK_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.tick_millis",
    100,
    5,
    10_000,
    Scope::Node,
    "The length of one tick of a state replica, in milliseconds.",
);
/// `serverless.state.election_ticks`: ticks without a leader before a vote.
pub const ELECTION_TICKS: LongSetting = LongSetting::new(
    "serverless.state.election_ticks",
    10,
    3,
    1_000,
    Scope::Node,
    "Ticks without hearing a leader before a state replica asks to campaign; set it well above \
     the fsync time of the largest entry.",
);
/// `serverless.state.heartbeat_ticks`: ticks between heartbeats.
pub const HEARTBEAT_TICKS: LongSetting = LongSetting::new(
    "serverless.state.heartbeat_ticks",
    2,
    1,
    100,
    Scope::Node,
    "Ticks between a state leader's heartbeats; at most half the election ticks.",
);
/// `serverless.state.snapshot_every`: applied entries between snapshots.
pub const SNAPSHOT_EVERY: LongSetting = LongSetting::new(
    "serverless.state.snapshot_every",
    100_000,
    0,
    1_000_000_000,
    Scope::Node,
    "Entries applied between snapshots of a state replica; 0 never snapshots.",
);
/// `serverless.state.snapshot_chunk_bytes`: bytes of a snapshot per message.
pub const SNAPSHOT_CHUNK_BYTES: LongSetting = LongSetting::new(
    "serverless.state.snapshot_chunk_bytes",
    1 << 20,
    4_096,
    8 << 20,
    Scope::Node,
    "Bytes of a snapshot a state leader sends in one message.",
);
/// `serverless.state.peer_queue`: peer messages waiting for the driver.
pub const PEER_QUEUE: LongSetting = LongSetting::new(
    "serverless.state.peer_queue",
    4_096,
    16,
    1_000_000,
    Scope::Node,
    "Messages from other replicas a state driver holds before dropping the newest.",
);
/// `serverless.state.client_queue`: client calls waiting for the driver.
pub const CLIENT_QUEUE: LongSetting = LongSetting::new(
    "serverless.state.client_queue",
    1_024,
    16,
    1_000_000,
    Scope::Node,
    "Client calls a state driver holds before answering busy.",
);

/// Every state setting, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    ENABLED.setting(),
    TICK_MILLIS.setting(),
    ELECTION_TICKS.setting(),
    HEARTBEAT_TICKS.setting(),
    SNAPSHOT_EVERY.setting(),
    SNAPSHOT_CHUNK_BYTES.setting(),
    PEER_QUEUE.setting(),
    CLIENT_QUEUE.setting(),
];

/// What a replica runs with, from the settings.
#[derive(Clone, Debug)]
pub struct Resolved {
    /// The role is on.
    pub enabled: bool,
    /// The replica's timing and sizes.
    pub config: Config,
    /// The host's snapshot policy.
    pub host: HostSettings,
    /// The driver's tick and queues.
    pub service: ServiceSettings,
}

/// Reads the settings from `source`.
///
/// # Errors
/// A value is out of bounds, or the heartbeat is longer than half the
/// election timeout (a leader would be deposed by its own quiet).
pub fn read(source: &dyn Source) -> Result<Resolved, SettingError> {
    let election = ELECTION_TICKS.get(source)?;
    let heartbeat = HEARTBEAT_TICKS.get(source)?;
    if heartbeat.saturating_mul(2) > election {
        return Err(SettingError {
            // ALLOC: one refusal at start.
            key: HEARTBEAT_TICKS.key().to_owned(),
            message: "must be at most half of serverless.state.election_ticks".to_owned(),
        });
    }
    let count = |v: i64| usize::try_from(v).unwrap_or(usize::MAX);
    Ok(Resolved {
        enabled: ENABLED.get(source)?,
        config: Config {
            election_ticks: u32::try_from(election).unwrap_or(u32::MAX),
            heartbeat_ticks: u32::try_from(heartbeat).unwrap_or(u32::MAX),
            ..Config::default()
        },
        host: HostSettings {
            snapshot_every: u64::try_from(SNAPSHOT_EVERY.get(source)?).unwrap_or(0),
            snapshot_chunk: count(SNAPSHOT_CHUNK_BYTES.get(source)?),
            ..HostSettings::default()
        },
        service: ServiceSettings {
            tick: Duration::from_millis(u64::try_from(TICK_MILLIS.get(source)?).unwrap_or(100)),
            peer_queue: count(PEER_QUEUE.get(source)?),
            client_queue: count(CLIENT_QUEUE.get(source)?),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_types::settings::Empty;

    #[test]
    fn defaults_leave_the_role_off_and_are_valid() {
        let r = read(&Empty).unwrap();
        assert!(!r.enabled);
        assert_eq!(r.config.election_ticks, 10);
        assert_eq!(r.service.tick, Duration::from_millis(100));
    }

    #[test]
    fn a_heartbeat_longer_than_half_the_election_timeout_is_refused() {
        let s: &[(&str, &str)] = &[
            ("serverless.state.election_ticks", "10"),
            ("serverless.state.heartbeat_ticks", "6"),
        ];
        assert!(read(&s).is_err());
        let ok: &[(&str, &str)] = &[
            ("serverless.state.election_ticks", "10"),
            ("serverless.state.heartbeat_ticks", "5"),
            ("serverless.state.enabled", "true"),
        ];
        assert!(read(&ok).unwrap().enabled);
    }

    #[test]
    fn out_of_range_values_are_refused() {
        let s: &[(&str, &str)] = &[("serverless.state.tick_millis", "1")];
        assert!(read(&s).is_err());
    }
}
