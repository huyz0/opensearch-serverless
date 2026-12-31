use std::sync::Arc;

use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::{ChangeKind, ShardRef, change_stripe_key, cluster_config_key};
use oss_meta::{ChangeStripes, DeleteMode};
use oss_writer::bucket::ManifestWrite;
use oss_writer::pack::{IndexHolds, PackError};

use super::MetaRegisters;

const BASE: &str = "d/";

fn bucket() -> Arc<dyn BlobStore> {
    Arc::new(Emulator::new(16 << 20, 3))
}

fn held() -> (Arc<dyn StateStore>, MetaRegisters) {
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    (Arc::clone(&state), MetaRegisters::held_in(state))
}

fn has(state: &dyn StateStore, key: &str) -> bool {
    state.read(key, &mut vec![0u8; 1 << 16]).unwrap().is_some()
}

fn on_bucket(blob: &dyn BlobStore, key: &str) -> bool {
    blob.read_register(key, &mut vec![0u8; 1 << 16])
        .unwrap()
        .is_some()
}

struct NoHolds;

impl IndexHolds for NoHolds {
    fn holds(&self, _: &str, _: &str) -> Result<bool, PackError> {
        Ok(false)
    }
}

fn oracle(blob: &Arc<dyn BlobStore>) -> (Arc<dyn LeaseClock>, Arc<LivenessOracle>) {
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let config = LeaseConfig {
        ttl_millis: 30_000,
        max_members: 4,
        conditional_deletes: false,
    };
    let members = Membership::new(Arc::clone(blob), BASE, Arc::clone(&clock), config).unwrap();
    (clock, Arc::new(LivenessOracle::new(Arc::new(members))))
}

#[test]
fn the_default_keeps_registers_in_the_object_store() {
    let blob = bucket();
    let registers = MetaRegisters::default();
    assert!(registers.catalog_elsewhere().is_none());
    assert!(registers.shards_elsewhere().is_none());
    let config = registers.cluster_config(Arc::clone(&blob), BASE).unwrap();
    config
        .update(&[("a.b", Some("1"))], &mut vec![0u8; 1 << 16])
        .unwrap();
    assert!(on_bucket(&*blob, &cluster_config_key(BASE).unwrap()));
    let state = registers.shard_state(&blob);
    assert!(
        has(&*state, &cluster_config_key(BASE).unwrap()),
        "the bucket's own registers"
    );
    let d = registers
        .descriptors(Arc::clone(&blob), BASE, DeleteMode::Conditional)
        .unwrap();
    assert!(!d.registers_elsewhere());
    assert_eq!(
        format!("{registers:?}"),
        r#"MetaRegisters { catalog: "object store", config: "object store", members: "object store", shards: "object store" }"#
    );
}

#[test]
fn registers_held_elsewhere_never_land_in_the_object_store() {
    let blob = bucket();
    let (state, registers) = held();
    let config = registers.cluster_config(Arc::clone(&blob), BASE).unwrap();
    config
        .update(&[("a.b", Some("1"))], &mut vec![0u8; 1 << 16])
        .unwrap();
    let stripes = registers.stripes(Arc::clone(&blob), BASE).unwrap();
    stripes.bump("logs", ChangeKind::Changed).unwrap();
    let config_key = cluster_config_key(BASE).unwrap();
    let stripe_key = change_stripe_key(BASE, ChangeStripes::stripe_of("logs")).unwrap();
    for key in [&config_key, &stripe_key] {
        assert!(has(&*state, key), "{key} in the register store");
        assert!(!on_bucket(&*blob, key), "{key} not in the bucket");
    }
    assert!(Arc::ptr_eq(&registers.shard_state(&blob), &state));
    assert!(Arc::ptr_eq(registers.catalog_elsewhere().unwrap(), &state));
    assert_eq!(
        format!("{registers:?}"),
        r#"MetaRegisters { catalog: "elsewhere", config: "elsewhere", members: "elsewhere", shards: "elsewhere" }"#
    );
}

#[test]
fn a_catalog_held_elsewhere_leaves_the_config_and_the_shards_in_the_object_store() {
    let blob = bucket();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let registers = MetaRegisters::catalog_in(Arc::clone(&state));
    let d = registers
        .descriptors(Arc::clone(&blob), BASE, DeleteMode::Conditional)
        .unwrap();
    assert!(d.registers_elsewhere());
    let stripes = registers.stripes(Arc::clone(&blob), BASE).unwrap();
    stripes.bump("logs", ChangeKind::Changed).unwrap();
    let stripe_key = change_stripe_key(BASE, ChangeStripes::stripe_of("logs")).unwrap();
    assert!(has(&*state, &stripe_key) && !on_bucket(&*blob, &stripe_key));
    let config = registers.cluster_config(Arc::clone(&blob), BASE).unwrap();
    config
        .update(&[("a.b", Some("1"))], &mut vec![0u8; 1 << 16])
        .unwrap();
    let config_key = cluster_config_key(BASE).unwrap();
    assert!(on_bucket(&*blob, &config_key) && !has(&*state, &config_key));
    assert!(registers.shards_elsewhere().is_none());
    assert!(!Arc::ptr_eq(&registers.shard_state(&blob), &state));
    let pool = oss_mem::BufferPool::new(
        &oss_mem::MemoryBudget::new(
            &oss_mem::BudgetConfig::new(64 << 20)
                .with_pool(oss_mem::Pool::Transport, 8 << 20)
                .unwrap(),
        ),
        oss_mem::Pool::Transport,
        1 << 10,
        2,
    )
    .unwrap();
    let pooled = registers.pooled(Emulator::new(1 << 20, 5), pool);
    assert!(pooled.registers().is_none());
    assert!(Arc::ptr_eq(pooled.catalog_registers().unwrap(), &state));
    let emulator = Arc::new(Emulator::new(16 << 20, 3));
    let buckets = registers.buckets(emulator.clone(), BASE, ManifestWrite::Json);
    assert!(buckets.read("b0").unwrap().is_none());
    assert!(
        bucket_reads(&emulator) > 0,
        "manifests read from the bucket"
    );
}

#[test]
fn every_store_builds_over_either_home() {
    let blob = bucket();
    let shard = ShardRef {
        index: "logs",
        uuid: "u1",
        shard: 0,
    };
    for registers in [MetaRegisters::default(), held().1] {
        let (clock, oracle) = oracle(&blob);
        let pit_clock: oss_meta::PitClock = Arc::new(|| 1);
        registers.pits(Arc::clone(&blob), BASE, pit_clock).unwrap();
        let _ = registers.snapshot_taker(Arc::clone(&blob), BASE);
        let _ = registers.snapshot_restorer(Arc::clone(&blob), BASE);
        registers
            .heads(Arc::clone(&blob), BASE, (clock, 30_000), oracle)
            .unwrap();
        registers.head_registers(Arc::clone(&blob), BASE).unwrap();
        let _ = registers.head_writers(Arc::clone(&blob), BASE);
        let _ = registers.buckets(Arc::clone(&blob), BASE, ManifestWrite::Json);
        registers
            .commit_references(Arc::clone(&blob), BASE, Arc::new(NoHolds))
            .unwrap();
        registers
            .publisher(Arc::clone(&blob), BASE, &shard)
            .unwrap();
    }
}

#[test]
fn a_bad_base_is_refused_by_every_fallible_store() {
    let blob = bucket();
    let registers = MetaRegisters::default();
    let bad = "no-slash";
    assert!(
        registers
            .descriptors(Arc::clone(&blob), bad, DeleteMode::Conditional)
            .is_err()
    );
    assert!(registers.stripes(Arc::clone(&blob), bad).is_err());
    assert!(registers.cluster_config(Arc::clone(&blob), bad).is_err());
    assert!(registers.head_registers(Arc::clone(&blob), bad).is_err());
    assert!(
        registers
            .commit_references(Arc::clone(&blob), bad, Arc::new(NoHolds))
            .is_err()
    );
}

/// A store whose register reads are counted, and the counts.
fn counted() -> (Arc<StateCounts>, MetaRegisters) {
    let counts = Arc::new(StateCounts::new("test"));
    let state = MeteredState::new(Arc::new(MemState::new(1 << 20)), Arc::clone(&counts));
    (counts, MetaRegisters::held_in(Arc::new(state)))
}

/// The bucket's reads of any kind.
fn bucket_reads(blob: &Emulator) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .into_iter()
        .map(|op| blob.requests_under(op, ""))
        .sum()
}

/// Runs `read` with the registers held in a counted store, then over the
/// bucket: the first reads the register store only, the second the bucket.
fn reads_its_home(read: impl Fn(&MetaRegisters, Arc<dyn BlobStore>)) {
    let emulator = Arc::new(Emulator::new(16 << 20, 3));
    let blob: Arc<dyn BlobStore> = emulator.clone();
    let (counts, registers) = counted();
    read(&registers, Arc::clone(&blob));
    assert!(
        counts.count(StateOp::Read) > 0,
        "the register store was read"
    );
    assert_eq!(bucket_reads(&emulator), 0, "the bucket was not");
    read(&MetaRegisters::default(), blob);
    assert!(bucket_reads(&emulator) > 0, "the default reads the bucket");
}

#[test]
fn shard_heads_read_their_home() {
    reads_its_home(|r, blob| {
        // The leases live apart, so only the heads' reads are counted.
        let (clock, oracle) = oracle(&bucket());
        let heads = r.heads(blob, BASE, (clock, 30_000), oracle).unwrap();
        assert!(heads.read("logs", 0).unwrap().is_none());
    });
    reads_its_home(|r, blob| {
        let heads = r.head_registers(blob, BASE).unwrap();
        assert!(heads.read_all_of("logs", 1, "u1").unwrap().is_empty());
    });
}

#[test]
fn head_writers_read_their_home() {
    let won = oss_format::ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 2,
        owner_node_id: Some("n1".to_owned()),
        owner_ephemeral_id: Some("e1".to_owned()),
        lease_expires_at_millis: 1,
        index_uuid: None,
        writers: Vec::new(),
        sealed: false,
    };
    reads_its_home(|r, blob| {
        let settled = r.head_writers(blob, BASE).settle(&won, &[]).unwrap();
        assert!(matches!(settled, oss_writer::takeover::Settled::Lost));
    });
}

#[test]
fn bucket_manifests_read_their_home() {
    reads_its_home(|r, blob| {
        let buckets = r.buckets(blob, BASE, ManifestWrite::Json);
        assert!(buckets.read("b0").unwrap().is_none());
    });
}

#[test]
fn a_pooled_store_names_the_held_registers_only() {
    use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool};
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::Transport, 8 << 20)
            .unwrap(),
    );
    let pool = || BufferPool::new(&budget, Pool::Transport, 1 << 10, 2).unwrap();
    let (state, registers) = held();
    let pooled = registers.pooled(Emulator::new(1 << 20, 5), pool());
    assert!(Arc::ptr_eq(pooled.registers().unwrap(), &state));
    let plain = MetaRegisters::default().pooled(Emulator::new(1 << 20, 5), pool());
    assert!(plain.registers().is_none());
}

/// Runs `read` with only the catalog held, in a counted store: it reads the
/// bucket and never the register store.
fn reads_the_bucket_with_the_catalog_held(read: impl Fn(&MetaRegisters, Arc<dyn BlobStore>)) {
    let emulator = Arc::new(Emulator::new(16 << 20, 3));
    let counts = Arc::new(StateCounts::new("test"));
    let state = MeteredState::new(Arc::new(MemState::new(1 << 20)), Arc::clone(&counts));
    let registers = MetaRegisters::catalog_in(Arc::new(state));
    read(&registers, emulator.clone());
    assert_eq!(
        counts.count(StateOp::Read),
        0,
        "the register store was not read"
    );
    assert!(bucket_reads(&emulator) > 0, "the bucket was");
}

#[test]
fn the_shards_registers_stay_in_the_bucket_with_the_catalog_held() {
    reads_the_bucket_with_the_catalog_held(|r, blob| {
        let (clock, oracle) = oracle(&bucket());
        let heads = r.heads(blob, BASE, (clock, 30_000), oracle).unwrap();
        assert!(heads.read("logs", 0).unwrap().is_none());
    });
    reads_the_bucket_with_the_catalog_held(|r, blob| {
        let heads = r.head_registers(blob, BASE).unwrap();
        assert!(heads.read_all_of("logs", 1, "u1").unwrap().is_empty());
    });
    reads_the_bucket_with_the_catalog_held(|r, blob| {
        let buckets = r.buckets(blob, BASE, ManifestWrite::Json);
        assert!(buckets.read("b0").unwrap().is_none());
    });
    // What the catalog's readers of shard registers are handed.
    reads_the_bucket_with_the_catalog_held(|r, blob| {
        let d = r.descriptors(blob, BASE, DeleteMode::Conditional).unwrap();
        assert!(d.registers_elsewhere() && !d.shard_registers_elsewhere());
        let key = ShardRef {
            index: "logs",
            uuid: "u1",
            shard: 0,
        }
        .manifest_key(BASE)
        .unwrap();
        assert!(
            d.shard_registers()
                .read(&key, &mut [0u8; 64])
                .unwrap()
                .is_none()
        );
    });
}

#[test]
fn only_a_catalog_held_elsewhere_is_watched_through_its_feed() {
    let window = std::time::Duration::from_secs(5);
    let cache = |registers: &MetaRegisters| {
        let now = Box::new(std::time::Instant::now);
        registers
            .index_cache((bucket(), BASE), window, now)
            .unwrap()
    };
    assert!(!cache(&MetaRegisters::default()).watches());
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    assert!(cache(&MetaRegisters::catalog_in(state)).watches());
    assert!(cache(&held().1).watches());
}

fn members(registers: &MetaRegisters, blob: &Arc<dyn BlobStore>) -> Membership {
    let config = LeaseConfig {
        ttl_millis: 30_000,
        max_members: 4,
        conditional_deletes: false,
    };
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    registers
        .membership(Arc::clone(blob), BASE, clock, config)
        .unwrap()
}

/// Node `id`'s lease naming write-log epoch 3.
fn lease_with_a_log(id: &str) -> oss_format::NodeLease {
    let mut lease = oss_format::NodeLease::new(id, &format!("e{id}"), &format!("a{id}"), 0);
    lease.node_log.push(oss_format::NodeLogEpoch {
        epoch: 3,
        trim: 0,
        landed: 0,
    });
    lease
}

#[test]
fn leases_held_elsewhere_are_written_and_read_there_only() {
    let blob = bucket();
    let key = oss_format::lease_key(BASE, "n2").unwrap();
    members(&MetaRegisters::default(), &blob)
        .renew(&lease_with_a_log("n2"))
        .unwrap();
    assert!(
        on_bucket(&*blob, &key),
        "the default keeps leases in the bucket"
    );

    let blob = bucket();
    let (state, registers) = held();
    let n2 = members(&registers, &blob);
    n2.renew(&lease_with_a_log("n2")).unwrap();
    assert!(has(&*state, &key));
    assert!(!on_bucket(&*blob, &key));
    assert!(Arc::ptr_eq(&registers.lease_state(&blob), &state));
    let n1 = members(&registers, &blob);
    let live = n1.refresh().unwrap().live;
    assert_eq!(live.len(), 1, "a peer reads the lease where it was written");
}

#[test]
fn a_successor_reads_a_dead_writers_epochs_where_its_lease_is() {
    let blob = bucket();
    let (_, registers) = held();
    members(&registers, &blob)
        .renew(&lease_with_a_log("n2"))
        .unwrap();
    let held =
        crate::writer::Takeover::from_leases(&registers, Arc::clone(&blob), BASE, "n1", 1, 1 << 20);
    assert!(
        held.predecessors.of("n2").unwrap().is_some(),
        "the successor finds n2's log through its lease"
    );
    // Over the bucket's registers the same lease is not there: no log to
    // replay, which is why every reader takes the leases' home.
    let bucket_only = crate::writer::Takeover::from_leases(
        &MetaRegisters::default(),
        Arc::clone(&blob),
        BASE,
        "n1",
        1,
        1 << 20,
    );
    assert!(bucket_only.predecessors.of("n2").unwrap().is_none());
}
