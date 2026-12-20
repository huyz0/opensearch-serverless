//! EBS mode's copy settings (docs/specs/ebs-settings): persisted cluster
//! settings that replaced the `OSS_EBS_*` variables. The holder's switch
//! and its lane are read once at start; the publish gate's mode, rule and
//! timeout are followed while a node runs.

use oss_types::settings::{BoolSetting, ChoiceSetting, IntSetting, LongSetting, Scope, Setting};

/// `serverless.copies.holder.enabled` (was `OSS_EBS_COPY_CONFIRM`): whether
/// this node keeps copies other writers ask it to confirm, on a lane of its
/// own. Needs `OSS_LOCAL_COPY_DIR`. Read at start.
pub const HOLDER_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.copies.holder.enabled",
    false,
    Scope::Node,
    "Whether a node with local copies confirms copies writers ask it to keep (EBS mode); read at start. True by default, and stored at the first start, where every index is ebs (serverless.state.shards.backend: group).",
);

/// `serverless.copies.confirm.workers` (was `OSS_EBS_COPY_CONFIRM_WORKERS`):
/// the holder lane's workers. Read at start.
pub const CONFIRM_WORKERS: IntSetting = IntSetting::new(
    "serverless.copies.confirm.workers",
    4,
    1,
    64,
    Scope::Node,
    "Workers of the holder's copy confirm lane; read at start.",
);

/// `serverless.copies.confirm.queue` (was `OSS_EBS_COPY_CONFIRM_QUEUE`): the
/// holder lane's queue; a request past it is refused busy. Read at start.
pub const CONFIRM_QUEUE: IntSetting = IntSetting::new(
    "serverless.copies.confirm.queue",
    64,
    1,
    4_096,
    Scope::Node,
    "Requests queued on the holder's copy confirm lane before it answers busy; read at start.",
);

/// `serverless.copies.confirm.bulk_workers`: the workers of the holder's
/// lane for drains' and repairs' asks, apart from writers'. Read at start.
pub const CONFIRM_BULK_WORKERS: IntSetting = IntSetting::new(
    "serverless.copies.confirm.bulk_workers",
    2,
    1,
    64,
    Scope::Node,
    "Workers of the holder's lane for drains' and repairs' copy asks; read at start.",
);

/// `serverless.copies.confirm.bulk_queue`: the holder's bulk lane's queue;
/// a request past it is refused busy. Read at start.
pub const CONFIRM_BULK_QUEUE: IntSetting = IntSetting::new(
    "serverless.copies.confirm.bulk_queue",
    64,
    1,
    4_096,
    Scope::Node,
    "Drains' and repairs' copy asks queued on the holder's bulk lane before it answers busy; read at start.",
);

/// `serverless.copies.publish_gate` (was `OSS_EBS_PUBLISH_AFTER_COPIES`):
/// `off`, `observe` (ask, count, publish anyway) or `enforce` (publish only
/// with enough copies). Every writer follows each change; one started with
/// it on also publishes nothing until its gates are installed.
pub const PUBLISH_GATE: ChoiceSetting = ChoiceSetting::new(
    "serverless.copies.publish_gate",
    "off",
    &["off", "observe", "enforce"],
    Scope::Node,
    "Whether a writer publishes a commit only after holders keep copies: off, observe or enforce; an index's own index.serverless.copies.publish_gate wins.",
)
.dynamic();

/// The fewest copies an `ebs` index's commits need, the writer's own
/// included: its segments are on node disks only, so one copy leaves none
/// to repair from (docs/specs/ebs-accept).
pub const EBS_MIN_COPIES: usize = 2;

/// `serverless.copies.min` (was `OSS_EBS_MIN_COPIES`): copies a commit
/// needs, the writer's own included.
pub const MIN_COPIES: IntSetting = IntSetting::new(
    "serverless.copies.min",
    2,
    1,
    8,
    Scope::Node,
    "Copies a commit needs before it publishes, the writer's own included.",
)
.dynamic();

/// `index.serverless.copies.min`: one index's own copy count, in place of
/// [`MIN_COPIES`], never more than [`MAX_COPIES`].
pub const INDEX_MIN_COPIES: IntSetting = IntSetting::new(
    "index.serverless.copies.min",
    2,
    1,
    8,
    Scope::Index,
    "Copies this index's commits need before they publish, the writer's own included; \
     the cluster's serverless.copies.min when unset, never more than serverless.copies.max.",
)
.dynamic();

/// `serverless.copies.spare`: warm spares a commit asks besides the copies
/// it needs, best effort (docs/specs/ebs-recopy-time).
pub const SPARE: IntSetting = IntSetting::new(
    "serverless.copies.spare",
    0,
    0,
    2,
    Scope::Node,
    "Warm spares a commit asks besides the copies it needs, best effort: a spare's answer \
     never holds a publish back, and a zone lost later leaves the shard at its copies.",
)
.dynamic();

/// `index.serverless.copies.spare`: one index's own spare count, in place of
/// [`SPARE`].
pub const INDEX_SPARE: IntSetting = IntSetting::new(
    "index.serverless.copies.spare",
    0,
    0,
    2,
    Scope::Index,
    "Warm spares this index's commits ask besides the copies they need, best effort; \
     the cluster's serverless.copies.spare when unset.",
)
.dynamic();

/// `serverless.copies.max`: the most copies any index's count is taken at.
pub const MAX_COPIES: IntSetting = IntSetting::new(
    "serverless.copies.max",
    8,
    1,
    8,
    Scope::Node,
    "The most copies an index's serverless.copies.min is taken at; a larger count is cut to it.",
)
.dynamic();

/// `serverless.copies.min_zones` (was `OSS_EBS_MIN_ZONES`): zones those
/// copies span, never more than the copies.
pub const MIN_ZONES: IntSetting = IntSetting::new(
    "serverless.copies.min_zones",
    2,
    1,
    8,
    Scope::Node,
    "Zones a commit's copies span before it publishes; capped at the copies.",
)
.dynamic();

/// The most [`CONFIRM_TIMEOUT_MILLIS`] takes, fixed: a drain waits it out
/// (docs/specs/ebs-confirm-timeout).
pub const MAX_CONFIRM_TIMEOUT_MILLIS: i64 = 60_000;

/// `serverless.copies.confirm_timeout_millis` (was
/// `OSS_EBS_COPY_DEADLINE_MILLIS`): the longest one commit's confirmations
/// may take. Its maximum is fixed: a drain waits it out.
pub const CONFIRM_TIMEOUT_MILLIS: LongSetting = LongSetting::new(
    "serverless.copies.confirm_timeout_millis",
    10_000,
    100,
    MAX_CONFIRM_TIMEOUT_MILLIS,
    Scope::Node,
    "The longest, in milliseconds, one commit's copy confirmations may take.",
)
.dynamic();

/// The shortest [`SHED_IDLE_MILLIS`] takes: a writer may publish counting
/// a confirmation for up to the longest confirm timeout plus the drain's
/// swap room after it was answered (docs/specs/ebs-disk-shed).
pub const MIN_SHED_IDLE_MILLIS: i64 = MAX_CONFIRM_TIMEOUT_MILLIS + 15_000;

/// `serverless.copies.shed_idle.enabled`: whether a holder past the high
/// disk mark sheds held shards no writer asked about for
/// [`SHED_IDLE_MILLIS`]: hybrid ones at once (the object store keeps
/// them), ones kept on node disks once other holders keep them
/// (docs/specs/ebs-accept, EA-vi design S).
pub const SHED_IDLE_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.copies.shed_idle.enabled",
    true,
    Scope::Node,
    "Whether a holder past the high disk watermark gives up the copies of shards no writer asked it about for serverless.copies.shed_idle_after_millis.",
)
.dynamic();

/// `serverless.copies.shed_idle_after_millis`: how long a held shard goes
/// unasked before a holder past the high mark may shed it.
pub const SHED_IDLE_MILLIS: LongSetting = LongSetting::new(
    "serverless.copies.shed_idle_after_millis",
    600_000,
    MIN_SHED_IDLE_MILLIS,
    86_400_000,
    Scope::Node,
    "How long, in milliseconds, a held shard goes unasked before a holder past the high disk watermark may give up its copy.",
)
.dynamic();

/// `serverless.copies.gc.interval_millis`: how often a holder reads the
/// change stripes of the indexes it holds and lets go of deleted indexes'
/// shards; 0 turns it off (docs/specs/ebs-node-gc).
pub const GC_INTERVAL_MILLIS: LongSetting = LongSetting::new(
    "serverless.copies.gc.interval_millis",
    300_000,
    0,
    86_400_000,
    Scope::Node,
    "How often, in milliseconds, a holder checks whether indexes it holds copies of were deleted; 0 turns it off; under 10000 reads as 10000.",
)
.dynamic();

/// `serverless.copies.scrub.bytes_per_second`: how fast a holder re-reads
/// the files it keeps pinned to check them against their footers; 0 turns
/// the scrub off (docs/specs/ebs-scrub). Plain bytes, like the copies'
/// other numbers.
pub const SCRUB_BYTES_PER_SECOND: LongSetting = LongSetting::new(
    "serverless.copies.scrub.bytes_per_second",
    0,
    0,
    1 << 30,
    Scope::Node,
    "How many bytes a second a holder re-reads of the files it keeps pinned to check their checksums; 0 turns the scrub off.",
)
.dynamic();

/// `serverless.copies.repair`: `off` (a lost holder's record is cleared
/// after the grace, nothing copied) or `hybrid` (its recorded shards are
/// copied up to the rule on live holders first, the object store counted
/// as one copy; costs S3 GETs). Read at each repair tick
/// (docs/specs/ebs-repair-walk).
pub const REPAIR: ChoiceSetting = ChoiceSetting::new(
    "serverless.copies.repair",
    "off",
    &["off", "hybrid"],
    Scope::Node,
    "Whether a lost holder's shards are copied up to the rule on live holders before its record is cleared: off or hybrid.",
)
.dynamic();

/// `serverless.copies.repair.give_up_millis`: how long after the grace a
/// repair walk keeps trying a shard before clearing it without a copy (the
/// object store holds its commits).
pub const REPAIR_GIVE_UP_MILLIS: LongSetting = LongSetting::new(
    "serverless.copies.repair.give_up_millis",
    3_600_000,
    0,
    604_800_000,
    Scope::Node,
    "How long, in milliseconds, after the grace a repair walk keeps trying to copy a lost holder's shard before clearing it without a copy.",
)
.dynamic();

/// `serverless.copies.peer_reads`: `off`; `copies` (a node copying a
/// shard's extents asks a same-zone node likely to hold them before S3);
/// or `read_through`, which is `copies` and also asks such a node for a
/// search's read that misses the local copies, before S3
/// (docs/specs/ebs-holder-routing). Read each batch and each miss.
pub const PEER_READS: ChoiceSetting = ChoiceSetting::new(
    "serverless.copies.peer_reads",
    "off",
    &["off", "copies", "read_through"],
    Scope::Node,
    "Whether local copies are copied, and reads missing them read, from a same-zone peer that holds them before S3: off, copies or read_through.",
)
.dynamic();

/// `serverless.copies.peer_reads.workers`: workers of the lane that serves
/// other nodes' peer reads from this node's local copies; each holds up to
/// two copies of a 1 MiB answer while it sends. Read at start.
pub const PEER_READ_WORKERS: IntSetting = IntSetting::new(
    "serverless.copies.peer_reads.workers",
    2,
    1,
    8,
    Scope::Node,
    "Workers of the lane serving other nodes' reads of this node's local copies; read at start.",
);

/// `serverless.copies.peer_reads.queue`: reads that may wait for a worker of
/// that lane; past it a read is refused busy and the asker goes to S3.
/// Read at start.
pub const PEER_READ_QUEUE: IntSetting = IntSetting::new(
    "serverless.copies.peer_reads.queue",
    32,
    1,
    1_024,
    Scope::Node,
    "Reads of this node's local copies queued before it answers busy; read at start.",
);

/// `index.serverless.storage.mode`: `hybrid` (the object store keeps
/// acknowledged writes; local copies are warm) or `ebs` (node disks keep
/// them). Final: set at create only. `ebs` is accepted only while
/// [`STORAGE_EBS_ENABLED`] is on and every live node serves it
/// (docs/specs/ebs-accept).
pub const STORAGE_MODE: ChoiceSetting = ChoiceSetting::new(
    "index.serverless.storage.mode",
    "hybrid",
    &["hybrid", "ebs"],
    Scope::Index,
    "Where this index's acknowledged writes are kept: hybrid (the object store) or ebs (node disks, accepted only while serverless.storage.ebs.enabled is on). Set at create only.",
);

/// `serverless.storage.ebs.enabled`: whether a create may make an `ebs`
/// index. Off refuses new ones only; existing `ebs` indices are served
/// either way (docs/specs/ebs-accept).
pub const STORAGE_EBS_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.storage.ebs.enabled",
    false,
    Scope::Node,
    "Whether a create may make an index with index.serverless.storage.mode ebs (experimental); off refuses new ones and keeps serving existing ones.",
);

/// `index.serverless.write_log`: the log a `hybrid` index's writes are
/// acknowledged on: `s3` (the node's S3 write log) or `quorum` (the node's
/// quorum write log, on its replica and peers in two other zones; the
/// object store still keeps every published write). Final: set at create
/// only, so all of a shard's writers log alike (docs/specs/hybrid-quorum-log).
pub const WRITE_LOG: ChoiceSetting = ChoiceSetting::new(
    "index.serverless.write_log",
    "s3",
    &["s3", "quorum"],
    Scope::Index,
    "The log this index's writes are acknowledged on: s3 (the node's S3 write log) or quorum \
     (the node's quorum write log across zones). Set at create only.",
);

/// `index.serverless.copies.publish_gate`: this index's gate mode in place
/// of [`PUBLISH_GATE`]; unset follows the cluster.
pub const INDEX_PUBLISH_GATE: ChoiceSetting = ChoiceSetting::new(
    "index.serverless.copies.publish_gate",
    "off",
    &["off", "observe", "enforce"],
    Scope::Index,
    "Whether this index's commits publish only after holders keep copies: off, observe or enforce; \
     the cluster's serverless.copies.publish_gate when unset.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    HOLDER_ENABLED.setting(),
    CONFIRM_WORKERS.setting(),
    CONFIRM_QUEUE.setting(),
    CONFIRM_BULK_WORKERS.setting(),
    CONFIRM_BULK_QUEUE.setting(),
    PUBLISH_GATE.setting(),
    MIN_COPIES.setting(),
    INDEX_MIN_COPIES.setting(),
    MAX_COPIES.setting(),
    SPARE.setting(),
    INDEX_SPARE.setting(),
    MIN_ZONES.setting(),
    CONFIRM_TIMEOUT_MILLIS.setting(),
    SHED_IDLE_ENABLED.setting(),
    SHED_IDLE_MILLIS.setting(),
    GC_INTERVAL_MILLIS.setting(),
    SCRUB_BYTES_PER_SECOND.setting(),
    REPAIR.setting(),
    REPAIR_GIVE_UP_MILLIS.setting(),
    PEER_READS.setting(),
    PEER_READ_WORKERS.setting(),
    PEER_READ_QUEUE.setting(),
    STORAGE_MODE.setting(),
    STORAGE_EBS_ENABLED.setting(),
    WRITE_LOG.setting(),
    INDEX_PUBLISH_GATE.setting(),
];
