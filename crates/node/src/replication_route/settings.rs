//! The stream worker's settings (docs/specs/replication AC-17 to AC-19):
//! persisted cluster settings, dynamic, read from the node's cluster
//! settings feed at each round with no request. None is read from the
//! environment.

use oss_types::settings::{BoolSetting, LongSetting, Scope, Setting, Source};

/// `serverless.replication.poll_millis`: the wait before a shard that just
/// landed a step is read again.
pub(crate) const POLL_MILLIS: LongSetting = LongSetting::new(
    "serverless.replication.poll_millis",
    10_000,
    100,
    3_600_000,
    Scope::Node,
    "Milliseconds before a followed shard whose last step landed is read again; each step that lands nothing doubles the wait, up to serverless.replication.idle_max_millis.",
)
.dynamic();

/// `serverless.replication.idle_max_millis`: the longest wait between reads
/// of a shard that lands nothing.
pub(crate) const IDLE_MAX_MILLIS: LongSetting = LongSetting::new(
    "serverless.replication.idle_max_millis",
    300_000,
    100,
    86_400_000,
    Scope::Node,
    "The longest wait, in milliseconds, between reads of a followed shard whose steps land nothing; a value below poll_millis waits poll_millis.",
)
.dynamic();

/// `serverless.replication.max_requests_per_second`: what one node's polls
/// of followed shards may spend.
pub(crate) const MAX_REQUESTS_PER_SECOND: LongSetting = LongSetting::new(
    "serverless.replication.max_requests_per_second",
    50,
    1,
    100_000,
    Scope::Node,
    "Object-store requests a second one node spends polling the leaders of the follows it serves; polls wait their turn, earliest due first. Copies are bounded by max_copies instead.",
)
.dynamic();

/// `serverless.replication.max_copies`: steps that copy files one node runs
/// at once.
pub(crate) const MAX_COPIES: LongSetting = LongSetting::new(
    "serverless.replication.max_copies",
    2,
    1,
    16,
    Scope::Node,
    "How many followed shards one node copies new leader files into at once; a copy never holds up the polls.",
)
.dynamic();

/// `serverless.replication.registry_read_millis`: how often a node reads
/// again the registry buckets it serves that hold follows.
pub(crate) const REGISTRY_READ_MILLIS: LongSetting = LongSetting::new(
    "serverless.replication.registry_read_millis",
    1_800_000,
    10_000,
    86_400_000,
    Scope::Node,
    "Milliseconds between reads of a registry bucket this node serves while it holds follows of it: the backstop for a start or stop whose word did not reach this node. A bucket with none is read only when the live members change.",
)
.dynamic();

/// `serverless.replication.max_followed_shards`: the followed shards one
/// node serves.
pub(crate) const MAX_FOLLOWED_SHARDS: LongSetting = LongSetting::new(
    "serverless.replication.max_followed_shards",
    100_000,
    1,
    10_000_000,
    Scope::Node,
    "How many followed shards one node serves; a follow past it is left unserved, with a warning and its status saying why.",
)
.dynamic();

/// `serverless.replication.leader_poller`: whether a follower node pulls a
/// shared leader bucket from the bucket's poller node rather than reading
/// it itself.
pub(crate) const LEADER_POLLER: BoolSetting = BoolSetting::new(
    "serverless.replication.leader_poller",
    true,
    Scope::Node,
    "Whether a node following members of a shared leader bucket pulls the members that moved from the node that polls the bucket, so the bucket is read about once a poll interval for the cluster; off, each node reads the bucket itself.",
)
.dynamic();

/// `serverless.replication.leader_check_millis`: how long a follow lands
/// nothing before its leader's descriptor is read to see whether the leader
/// is still the index it follows.
pub(crate) const LEADER_CHECK_MILLIS: LongSetting = LongSetting::new(
    "serverless.replication.leader_check_millis",
    3_600_000,
    1_000,
    604_800_000,
    Scope::Node,
    "Milliseconds a follow may land nothing before the node serving it reads its leader's descriptor once, to learn whether the leader was deleted, replaced or moved; a follow that lands is not read. A shard that finds no leader commit reads it once after the follow is taken on, too.",
)
.dynamic();

/// Every stream worker setting, for the node's registry.
pub(crate) static SETTINGS: &[&Setting] = &[
    POLL_MILLIS.setting(),
    IDLE_MAX_MILLIS.setting(),
    MAX_REQUESTS_PER_SECOND.setting(),
    MAX_COPIES.setting(),
    REGISTRY_READ_MILLIS.setting(),
    MAX_FOLLOWED_SHARDS.setting(),
    LEADER_POLLER.setting(),
    LEADER_CHECK_MILLIS.setting(),
];

/// The worker's settings as one read of them found them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tuning {
    pub(crate) poll: u64,
    pub(crate) idle_max: u64,
    pub(crate) rate: u64,
    pub(crate) copies: usize,
    pub(crate) registry: u64,
    pub(crate) max_shards: usize,
    pub(crate) leader_poller: bool,
    pub(crate) leader_check: u64,
}

impl Tuning {
    /// The settings in `values`, each at its default when unset or
    /// unreadable; `None` reads every default.
    pub(crate) fn of(values: Option<&dyn Source>) -> Self {
        let get = |setting: &LongSetting| {
            let value = values.and_then(|v| setting.get(v).ok());
            u64::try_from(value.unwrap_or(setting.default())).unwrap_or(1)
        };
        let poll = get(&POLL_MILLIS);
        Self {
            poll,
            idle_max: get(&IDLE_MAX_MILLIS).max(poll),
            rate: get(&MAX_REQUESTS_PER_SECOND),
            copies: usize::try_from(get(&MAX_COPIES)).unwrap_or(1),
            registry: get(&REGISTRY_READ_MILLIS),
            max_shards: usize::try_from(get(&MAX_FOLLOWED_SHARDS)).unwrap_or(usize::MAX),
            leader_poller: values
                .and_then(|v| LEADER_POLLER.get(v).ok())
                .unwrap_or(LEADER_POLLER.default()),
            leader_check: get(&LEADER_CHECK_MILLIS),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{SETTINGS, Tuning};

    #[test]
    fn every_setting_is_dynamic_and_named_under_replication() {
        assert_eq!(SETTINGS.len(), 8);
        for s in SETTINGS {
            assert!(s.key.starts_with("serverless.replication."), "{}", s.key);
            assert!(s.dynamic, "{} is not dynamic", s.key);
        }
    }

    #[test]
    fn unread_settings_are_their_defaults_and_idle_max_is_never_below_poll() {
        let t = Tuning::of(None);
        assert_eq!(
            (
                t.poll,
                t.idle_max,
                t.rate,
                t.copies,
                t.registry,
                t.max_shards,
                t.leader_poller,
                t.leader_check
            ),
            (10_000, 300_000, 50, 2, 1_800_000, 100_000, true, 3_600_000)
        );
        let values: std::collections::BTreeMap<String, String> = [
            ("serverless.replication.poll_millis", "5000"),
            ("serverless.replication.idle_max_millis", "1000"),
            ("serverless.replication.leader_poller", "false"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        let t = Tuning::of(Some(&values));
        assert_eq!((t.poll, t.idle_max, t.leader_poller), (5_000, 5_000, false));
    }
}
