//! The state role's settings, `serverless.state.*`, read once when the
//! node starts: a replica's timing is fixed for the life of its driver.

use std::time::Duration;

use oss_state::Config;
use oss_state::host::Settings as HostSettings;
use oss_types::settings::StrSetting;
use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, SettingError, Source};

use super::ServiceSettings;

pub mod backup;
mod platform_source;
mod quiesce;
mod voters;
pub use quiesce::{QUIESCE_TICKS, REPLACE_AFTER_MILLIS, REPLACE_MAX_ABSENT, Replace, STALL_MILLIS};
pub use voters::{parse_addresses, parse_seeds, parse_voters};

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
/// `serverless.state.queue_bytes`: bytes waiting for the driver, per queue.
pub const QUEUE_BYTES: LongSetting = LongSetting::new(
    "serverless.state.queue_bytes",
    64 << 20,
    1 << 20,
    4 << 30,
    Scope::Node,
    "Bytes of replica messages, and of client calls, a state driver holds per group before it \
     drops the newest message or answers busy; a group may briefly hold about twice this per queue while it syncs a batch. One larger than this is taken alone, from an \
     empty queue.",
);

/// `serverless.state.split.enabled`: split a range that fills.
pub const SPLIT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.state.split.enabled",
    false,
    Scope::Node,
    "Let the leader of a state range split it in two when its registers pass \
     `serverless.state.split.percent` of its memory cap. Needs the range map; the boot group \
     never splits.",
);
/// `serverless.state.split.percent`: how full a range is when it splits.
pub const SPLIT_PERCENT: LongSetting = LongSetting::new(
    "serverless.state.split.percent",
    50,
    10,
    90,
    Scope::Node,
    "The share of a state group's byte cap its registers may fill before its leader splits it.",
);
/// `serverless.state.split.check_millis`: how often a leader looks.
pub const SPLIT_CHECK_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.split.check_millis",
    10_000,
    100,
    3_600_000,
    Scope::Node,
    "How often a range leader checks whether its range should split.",
);
/// `serverless.state.split.cooldown_millis`: the pause after a split.
pub const SPLIT_COOLDOWN_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.split.cooldown_millis",
    300_000,
    0,
    86_400_000,
    Scope::Node,
    "How long a range leader leaves a range alone after it split or tried to, so a child that \
     cannot start does not loop.",
);
/// `serverless.state.membership.auto`: data groups follow the root's members.
pub const MEMBER_AUTO: BoolSetting = BoolSetting::new(
    "serverless.state.membership.auto",
    true,
    Scope::Node,
    "Let the leader of each data state group add every voter of the root group to it (learner, \
     then voter once caught up) and remove the ids the root removed. The root group's own \
     members stay the operator's to change.",
);
/// `serverless.state.membership.interval_millis`: the pause between passes.
pub const MEMBER_INTERVAL_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.membership.interval_millis",
    5_000,
    100,
    3_600_000,
    Scope::Node,
    "How often a data group leader compares its members with the root group's.",
);
/// `serverless.state.membership.source`: where group 1's wanted members come from.
pub const MEMBER_SOURCE: StrSetting = StrSetting::new(
    "serverless.state.membership.source",
    "register",
    Scope::Node,
    "Where the wanted members of the root state group come from: `register` (only the operator's \
     `PUT /_serverless/state/members`) or `platform` (the node membership provider's list of \
     pods named `<name_prefix><ordinal>`, voter id ordinal plus one, is added to the register: \
     it only adds, never removes). `platform` needs the Kubernetes membership provider with \
     `OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID=true` (else the listing carries no names and nothing \
     happens), and a name prefix.",
);
/// `serverless.state.membership.platform.name_prefix`: the state pods' name up to the ordinal.
pub const PLATFORM_PREFIX: StrSetting = StrSetting::new(
    "serverless.state.membership.platform.name_prefix",
    "",
    Scope::Node,
    "The name of the state StatefulSet's pods up to the ordinal, `state-` for `state-0`, \
     `state-1`. Only candidates with such a name count; the provider's namespace and service \
     already bound which pods are listed.",
);
/// `serverless.state.membership.platform.first_id`: the voter id of the pod with ordinal 0.
pub const PLATFORM_FIRST_ID: LongSetting = LongSetting::new(
    "serverless.state.membership.platform.first_id",
    1,
    0,
    1_000_000,
    Scope::Node,
    "The voter id of the state pod with ordinal 0: a pod's voter id (`serverless.state.id`) is its \
     ordinal plus this. Ids are never reused by the group.",
);
/// `serverless.state.membership.platform.voters`: the voters the platform source grows to.
pub const PLATFORM_VOTERS: LongSetting = LongSetting::new(
    "serverless.state.membership.platform.voters",
    3,
    1,
    7,
    Scope::Node,
    "The most voters the platform source brings the root state group to.",
);
/// `serverless.state.membership.platform.stable_millis`: how long a listing must hold.
pub const PLATFORM_STABLE_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.membership.platform.stable_millis",
    60_000,
    0,
    3_600_000,
    Scope::Node,
    "How long the same additions must be listed by the platform before they are written to the \
     wanted members.",
);
/// `serverless.state.max_groups`: the most groups a node holds.
pub const MAX_GROUPS: LongSetting = LongSetting::new(
    "serverless.state.max_groups",
    64,
    1,
    4_096,
    Scope::Node,
    "The most state groups (ranges) a node runs a replica of; no split starts past it.",
);

/// `serverless.state.dir`: where the replica keeps its log and snapshots.
pub const DIR: StrSetting = StrSetting::new(
    "serverless.state.dir",
    "",
    Scope::Node,
    "The directory of a state replica's log and snapshots; empty uses `state/` under the local \
     copy directory. It must be a volume that survives the node.",
);
/// `serverless.state.voters`: the group's members, fixed at bootstrap.
pub const VOTERS: StrSetting = StrSetting::new(
    "serverless.state.voters",
    "",
    Scope::Node,
    "The state group's voters as `id=node_id` pairs, comma separated, such as \
     `1=state-a,2=state-b,3=state-c`: one, three or five, the same on every member, and this \
     node must be one of them. A pair may give the voter's transport address, \
     `1=state-a@state-a.internal:9300`, so it is found while no live lease names it.",
);

/// `serverless.state.backend`: where the plugins' registers live.
pub const BACKEND: StrSetting = StrSetting::new(
    "serverless.state.backend",
    "blob",
    Scope::Node,
    "Where the schedule, monitor, alert, anomaly-detection marker and ip2geo registers are kept: `blob` for the object \
     store, `group` for the state group named by `serverless.state.voters` (which any node may \
     list, voter or not). Set it the same on every node, and only on a cluster that is down: nothing moves existing registers and nothing yet refuses a mix.",
);

/// `serverless.state.metadata.backend`: where the catalog's registers live.
pub const METADATA_BACKEND: StrSetting = StrSetting::new(
    "serverless.state.metadata.backend",
    "blob",
    Scope::Node,
    "Where index names, descriptors, aliases, tombstones and change stripes are kept: `blob` for \
     the object store, `group` for the state group (needs `serverless.state.backend: group`). \
     Shard heads, commit registers and the cluster settings stay in the object store. Set it the \
     same on every node: the cluster records the choice of the first node to start, of any role, \
     and a node set otherwise refuses to start. A cluster whose catalog is already in the object \
     store and holds no record stays on `blob`. Nothing moves existing registers.",
);

/// `serverless.state.join`: the members a new replica joins.
pub const JOIN: StrSetting = StrSetting::new(
    "serverless.state.join",
    "",
    Scope::Node,
    "Set on a new state node instead of `serverless.state.voters`: the group's current members as \
     `id=node_id` pairs, each optionally `id=node_id@host:port`. The node starts with no \
     configuration, never campaigns, and learns the group from its leader once an operator adds \
     it as a learner under `serverless.state.id`.",
);

/// `serverless.state.membership.backend`: where node leases live.
pub const MEMBERSHIP_BACKEND: StrSetting = StrSetting::new(
    "serverless.state.membership.backend",
    "blob",
    Scope::Node,
    "Where node leases, the members index and the lease digest are kept: `blob` for the object \
     store, `group` for the state group (needs `serverless.state.metadata.backend: group` and an \
     address for every voter, `id=node_id@host:port`). A quorum loss with leases on the group \
     fences every node until the group is back. Set it the same on every node: the cluster \
     records the first node's choice and a node set otherwise refuses to start.",
);
/// `serverless.state.shards.backend`: where shard heads and commits live.
pub const SHARDS_BACKEND: StrSetting = StrSetting::new(
    "serverless.state.shards.backend",
    "blob",
    Scope::Node,
    "Where shard heads, head writers, commit registers, bucket manifests and point-in-time \
     registers are kept: `blob` for the object store, `group` for the state group (needs \
     `serverless.state.membership.backend: group`). Point-in-time states stay in the object \
     store. With `group` every index is `ebs` (`hybrid` and restores are refused, and the node \
     needs the quorum write log), and a quorum loss stops every publish and takeover. Set it the \
     same on every \
     node: the cluster records the first node's choice and a node set otherwise refuses to start.",
);
/// `serverless.state.id`: the id a joining replica takes.
pub const ID: LongSetting = LongSetting::new(
    "serverless.state.id",
    0,
    0,
    1_000_000,
    Scope::Node,
    "The numeric id of a joining state replica; never one the group has used. Needed with \
     `serverless.state.join`.",
);

/// Every state setting, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    SPLIT_ENABLED.setting(),
    SPLIT_PERCENT.setting(),
    SPLIT_CHECK_MILLIS.setting(),
    SPLIT_COOLDOWN_MILLIS.setting(),
    MAX_GROUPS.setting(),
    MEMBER_AUTO.setting(),
    MEMBER_INTERVAL_MILLIS.setting(),
    MEMBER_SOURCE.setting(),
    PLATFORM_PREFIX.setting(),
    PLATFORM_FIRST_ID.setting(),
    PLATFORM_VOTERS.setting(),
    PLATFORM_STABLE_MILLIS.setting(),
    BACKEND.setting(),
    METADATA_BACKEND.setting(),
    MEMBERSHIP_BACKEND.setting(),
    SHARDS_BACKEND.setting(),
    ENABLED.setting(),
    TICK_MILLIS.setting(),
    ELECTION_TICKS.setting(),
    HEARTBEAT_TICKS.setting(),
    QUIESCE_TICKS.setting(),
    STALL_MILLIS.setting(),
    REPLACE_AFTER_MILLIS.setting(),
    REPLACE_MAX_ABSENT.setting(),
    SNAPSHOT_EVERY.setting(),
    SNAPSHOT_CHUNK_BYTES.setting(),
    PEER_QUEUE.setting(),
    CLIENT_QUEUE.setting(),
    QUEUE_BYTES.setting(),
    DIR.setting(),
    VOTERS.setting(),
    JOIN.setting(),
    ID.setting(),
    backup::ENABLED.setting(),
    backup::INTERVAL_MILLIS.setting(),
    backup::KEEP.setting(),
    backup::STORE.setting(),
    backup::FS_LOCATION.setting(),
    backup::S3_ENDPOINT.setting(),
    backup::S3_BUCKET.setting(),
    backup::S3_REGION.setting(),
    backup::S3_BASE_PATH.setting(),
    backup::RESTORE_SET.setting(),
];

#[cfg(test)]
mod node_local_tests {
    #[test]
    fn no_state_setting_is_dynamic_so_only_the_file_sets_it() {
        for setting in super::SETTINGS {
            assert!(!setting.dynamic, "{}", setting.key);
        }
    }
}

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
    /// When a range leader splits its range.
    pub split: super::splitter::SplitSettings,
    /// Whether data groups follow the root's members.
    pub member: super::members_driver::MemberSettings,
    /// Backups of the groups and the restore at a first boot.
    pub backup: backup::BackupConfig,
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
            quiesce_ticks: u32::try_from(QUIESCE_TICKS.get(source)?).unwrap_or(u32::MAX),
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
            queue_bytes: count(QUEUE_BYTES.get(source)?),
            stall: quiesce::stall(source, election)?,
            disk_clock: None,
        },
        split: super::splitter::SplitSettings {
            enabled: SPLIT_ENABLED.get(source)?,
            percent: u64::try_from(SPLIT_PERCENT.get(source)?).unwrap_or(50),
            check: Duration::from_millis(
                u64::try_from(SPLIT_CHECK_MILLIS.get(source)?).unwrap_or(10_000),
            ),
            cooldown: Duration::from_millis(
                u64::try_from(SPLIT_COOLDOWN_MILLIS.get(source)?).unwrap_or(300_000),
            ),
            max_groups: count(MAX_GROUPS.get(source)?),
        },
        member: super::members_driver::MemberSettings {
            auto: MEMBER_AUTO.get(source)?,
            every: Duration::from_millis(
                u64::try_from(MEMBER_INTERVAL_MILLIS.get(source)?).unwrap_or(5_000),
            ),
            platform: platform_source::platform(source)?,
            replace: quiesce::replace(source)?,
        },
        backup: backup::read(source)?,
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
    fn voters_parse_and_bad_lists_are_refused() {
        let v = parse_voters("1=a, 2=b,3=c").unwrap();
        assert_eq!(v[1], (2, "b".to_owned()));
        for bad in [
            "",
            "1=a,2=b",
            "1=a,1=b,3=c",
            "0=a,2=b,3=c",
            "1=a,2=a,3=c",
            "x=a,2=b,3=c",
            "1=a/b,2=b,3=c",
        ] {
            assert!(parse_voters(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn out_of_range_values_are_refused() {
        let s: &[(&str, &str)] = &[("serverless.state.tick_millis", "1")];
        assert!(read(&s).is_err());
    }
}
