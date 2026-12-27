//! Two writer nodes over one emulator, the first of which a clock an hour on
//! sees as dead: the rig of the dead-log tests.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::NodeLease;
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::{
    DescriptorIncarnation, HeadAdmission, HeadOpener, MembershipLeaseWrite, Publishing, RoleTarget,
    ShardNames, Takeover, WriterRole,
};
use oss_writer::bulk::{
    Bulk, BulkBudget, Defaults, IdGenerator, IndexInfo, ItemResult, StreamConfig, stream,
};
use oss_writer::log::{CommitterConfig, LeaseKeeper, NodeLogCommitter, NodeLogStore};
use oss_writer::publish::lazy::Policy;

pub const MAPPING: &str = r#"{"properties":{"n":{"type":"integer"}}}"#;
pub const HOUR: i64 = 3_600_000;

pub struct Later;

impl LeaseClock for Later {
    fn now_millis(&self) -> i64 {
        SystemClock.now_millis().saturating_add(HOUR)
    }

    fn pause(&self, pause: Duration) {
        SystemClock.pause(pause);
    }
}

pub fn membership(store: &Arc<Emulator>, clock: Arc<dyn LeaseClock>) -> Arc<Membership> {
    Arc::new(
        Membership::new(
            store.clone(),
            "",
            clock,
            LeaseConfig {
                ttl_millis: 30_000,
                max_members: 16,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    )
}

#[allow(dead_code, reason = "each test binary uses the parts it needs")]
pub fn node(
    store: &Arc<Emulator>,
    descriptors: &Arc<DescriptorStore>,
    id: &str,
    term: u64,
    later: bool,
    takeover: Option<Takeover>,
) -> Arc<WriterRole> {
    let eph = format!("e{}", &id[5..]);
    let process = Process {
        id,
        eph: &eph,
        term,
        later,
        inherited: Vec::new(),
    };
    process_of(store, descriptors, &process, takeover).role
}

/// One process of a node: its id, ephemeral id, first epoch, clock, and the
/// epochs its lease inherited.
pub struct Process<'a> {
    pub id: &'a str,
    pub eph: &'a str,
    pub term: u64,
    pub later: bool,
    pub inherited: Vec<oss_format::NodeLogEpoch>,
}

/// A running process's writer role, lease keeper and committer.
#[allow(dead_code, reason = "each test binary reads the parts it needs")]
pub struct Running {
    pub role: Arc<WriterRole>,
    pub keeper: Arc<LeaseKeeper>,
    pub committer: Arc<NodeLogCommitter>,
    pub membership: Arc<Membership>,
}

pub fn process_of(
    store: &Arc<Emulator>,
    descriptors: &Arc<DescriptorStore>,
    process: &Process<'_>,
    takeover: Option<Takeover>,
) -> Running {
    let (id, eph, term) = (process.id, process.eph, process.term);
    let clock: Arc<dyn LeaseClock> = if process.later {
        Arc::new(Later)
    } else {
        Arc::new(SystemClock)
    };
    let members = membership(store, Arc::clone(&clock));
    let dynstore: Arc<dyn BlobStore> = store.clone();
    let heads = Arc::new(
        ShardHeadStore::new(
            Arc::clone(&dynstore),
            "",
            clock,
            30_000,
            Arc::new(LivenessOracle::new(Arc::clone(&members))),
        )
        .expect("heads"),
    );
    let log = NodeLogStore::new(Arc::clone(&dynstore), "", id).expect("names");
    let names = Arc::new(ShardNames::default());
    let mut lease = NodeLease::new(id, eph, "a1", 0);
    lease.set_roles(["ingest".to_owned()]);
    let keeper = Arc::new(LeaseKeeper::new(
        Box::new(MembershipLeaseWrite::new(Arc::clone(&members), lease)),
        log.clone(),
        process.inherited.clone(),
    ));
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        term,
        Box::new(Arc::clone(&keeper)),
        Box::new(HeadAdmission::new(
            Arc::clone(&heads),
            Arc::clone(&names),
            id,
            eph,
        )),
        CommitterConfig {
            window: Duration::ZERO,
            ..CommitterConfig::default()
        },
    ));
    let routes = Arc::new(DescriptorRoutes::new(
        DescriptorStore::new(Arc::clone(&dynstore), "", DeleteMode::Tombstone).expect("names"),
        1 << 16,
    ));
    let mut opener = HeadOpener::new(
        heads,
        Arc::clone(descriptors),
        Arc::clone(&dynstore),
        "",
        id,
        eph,
        1 << 16,
    );
    if let Some(takeover) = takeover {
        opener = opener.with_takeover(takeover);
    }
    let publishing = Publishing::new(
        oss_node::meta_registers::MetaRegisters::default(),
        dynstore,
        "",
        id,
        Policy::new(0, 0, 250),
        Box::new(|| 1_000),
    );
    let role = Arc::new(
        WriterRole::new(Arc::clone(&committer), routes)
            .with_names(names)
            .with_incarnation(
                Arc::new(DescriptorIncarnation::new(Arc::clone(descriptors))),
                Duration::from_secs(600),
            )
            .with_publishing(publishing)
            .with_opener(Arc::new(opener)),
    );
    Running {
        role,
        keeper,
        committer,
        membership: members,
    }
}

pub fn info() -> IndexInfo {
    IndexInfo {
        name: "logs".into(),
        uuid: "u1".into(),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

pub fn write(role: &WriterRole, id: &str) -> i64 {
    let defaults = Defaults {
        index: Some("logs".into()),
        ..Defaults::default()
    };
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes: 1 << 20,
        max_wait: Duration::from_secs(5),
    };
    let mut target = RoleTarget::new(role);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 4096];
    let mut run = Bulk::new(&mut target, &mut ids, 1, false);
    let body = format!("{{\"index\":{{\"_id\":\"{id}\"}}}}\n{{\"n\":1}}\n");
    stream(
        &mut body.as_bytes(),
        &mut buffer,
        &defaults,
        &budget,
        config,
        &mut run,
    )
    .expect("streams");
    match run.finish().expect("finishes").remove(0).result {
        ItemResult::Written { written, .. } => written.seq_no,
        other => panic!("{other:?}"),
    }
}
