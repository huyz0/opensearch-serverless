//! docs/specs/metadata-on-state/SPEC.md AC-41: the orphan walk over the
//! commit registers and shard heads a register store other than the object
//! store holds.

use super::*;
use oss_blob::state::{MemState, StateStore};
use oss_cluster::heads::shard_head_key;
use oss_format::ShardHead;
use oss_janitor::orphans::{GroupSweeper, REGISTER_CURSOR};

const HOUR: i64 = 3_600_000;
const NOW: i64 = 10 * HOUR;

struct Group {
    rig: Rig,
    state: Arc<dyn StateStore>,
    descriptors: DescriptorStore,
}

impl Group {
    fn new() -> Self {
        Self::over(Arc::new(MemState::new(1 << 20)))
    }

    fn over(state: Arc<dyn StateStore>) -> Self {
        let rig = Rig::new();
        let descriptors = DescriptorStore::new(rig.store(), BASE, DeleteMode::Conditional)
            .unwrap()
            .with_state(Arc::clone(&state));
        Self {
            rig,
            state,
            descriptors,
        }
    }

    fn live(&self, index: &str, uuid: &str) {
        self.descriptors
            .create(
                &IndexRecord::new(index, uuid, 1),
                1,
                &mut vec![0u8; 1 << 16],
            )
            .unwrap();
    }

    fn commit(&self, index: &str, uuid: &str) -> String {
        let key = format!("d/segments/{}/manifest", name(index, uuid, 0));
        self.state.create(&key, b"m").unwrap();
        key
    }

    /// A head of shard 0 of `index` naming `uuid`, owned until `expires`
    /// when `owned`.
    fn head(&self, index: &str, uuid: Option<&str>, owned: bool, expires: i64) -> String {
        let head = ShardHead {
            index: index.to_owned(),
            shard: 0,
            term: 1,
            owner_node_id: owned.then(|| "n1".to_owned()),
            owner_ephemeral_id: owned.then(|| "e1".to_owned()),
            lease_expires_at_millis: expires,
            index_uuid: uuid.map(str::to_owned),
            writers: vec!["n1".to_owned()],
            sealed: false,
        };
        let mut buf = vec![0u8; 4096];
        let len = head.write(&mut buf).unwrap();
        let key = shard_head_key(BASE, index, 0);
        self.state.create(&key, &buf[..len]).unwrap();
        key
    }

    fn held(&self, key: &str) -> bool {
        self.state.read(key, &mut [0u8; 4096]).unwrap().is_some()
    }

    fn slice(&self, config: Config, budget: usize) -> oss_janitor::orphans::GroupSlice {
        self.try_slice(config, budget).unwrap()
    }

    fn try_slice(
        &self,
        config: Config,
        budget: usize,
    ) -> Result<oss_janitor::orphans::GroupSlice, JanitorError> {
        let (pit, snap) = self.rig.sources();
        GroupSweeper::new(
            (self.state.as_ref(), &self.descriptors),
            BASE,
            config,
            (&pit, &snap),
            HOUR,
        )
        .slice(budget, NOW)
    }

    fn objects(&self) -> u64 {
        self.rig.emulator.meter().total()
    }

    fn sweep(
        &self,
        config: Config,
        pins: (&dyn PinSource, &dyn PinSource),
        budget: usize,
    ) -> oss_janitor::orphans::GroupSlice {
        GroupSweeper::new(
            (self.state.as_ref(), &self.descriptors),
            BASE,
            config,
            pins,
            HOUR,
        )
        .slice(budget, NOW)
        .unwrap()
    }
}

#[test]
fn a_commit_register_of_a_gone_incarnation_is_removed_and_a_live_one_kept() {
    let g = Group::new();
    g.live("logs", U1);
    let live = g.commit("logs", U1);
    let other = g.commit("logs", U2);
    let gone = g.commit("gone", U3);
    let before = g.rig.emulator.meter().total();
    let done = g.slice(LIVE, 100);
    assert_eq!((done.keys, done.registers, done.removed), (3, 2, 2));
    assert!(done.cycle_ended);
    assert!(g.held(&live));
    assert!(!g.held(&other), "another incarnation's commit goes");
    assert!(!g.held(&gone));
    // Only the pins' own reads reach the object store.
    assert_eq!(
        g.rig.count(S3Op::Put) + g.rig.count(S3Op::Delete),
        0,
        "{before}"
    );
}

#[test]
fn a_head_naming_a_gone_incarnation_is_removed_once_unowned_or_lapsed() {
    for (owned, expires, kept) in [
        (false, 0, false),
        (true, NOW - 2 * HOUR, false),
        (true, NOW - HOUR / 2, true),
        (true, NOW + HOUR, true),
    ] {
        let g = Group::new();
        g.live("logs", U2);
        let head = g.head("logs", Some(U1), owned, expires);
        let done = g.slice(LIVE, 100);
        assert_eq!(done.heads, 1);
        assert_eq!(g.held(&head), kept, "owned={owned} expires={expires}");
        assert_eq!(done.held, usize::from(kept));
    }
}

#[test]
fn heads_of_the_live_incarnation_with_no_uuid_or_of_templates_stay() {
    let g = Group::new();
    g.live("logs", U1);
    let live = g.head("logs", Some(U1), false, 0);
    let unnamed = g.head("other", None, false, 0);
    g.state.create("d/shards/templates/index/t", b"t").unwrap();
    let done = g.slice(LIVE, 100);
    assert_eq!((done.removed, done.left_unparsed), (0, 2));
    assert!(g.held(&live) && g.held(&unnamed));
    assert!(g.held("d/shards/templates/index/t"));
}

#[test]
fn a_snapshot_pin_keeps_a_commit_register() {
    let g = Group::new();
    let gone = g.commit("gone", U3);
    g.rig.snapshot("s1", "gone", U3, true);
    let done = g.slice(LIVE, 100);
    assert_eq!((done.registers, done.pinned, done.removed), (1, 1, 0));
    assert!(g.held(&gone));
}

/// Writes the register again after the listing, as a writer whose cache
/// missed the delete would.
struct Rewrite<'a>(&'a Group, &'a str);

impl PinSource for Rewrite<'_> {
    fn collect(&self, pins: &mut IndexPins) -> Result<(), JanitorError> {
        let at = self.0.state.read(self.1, &mut [0u8; 16]).unwrap().unwrap();
        self.0.state.swap(self.1, at.generation, b"m2").unwrap();
        let _ = pins;
        Ok(())
    }
}

#[test]
fn a_register_written_since_the_listing_is_left_for_the_next_cycle() {
    let g = Group::new();
    let gone = g.commit("gone", U3);
    let (_, snap) = g.rig.sources();
    let rewrite = Rewrite(&g, &gone);
    let done = g.sweep(LIVE, (&rewrite, &snap), 100);
    assert_eq!((done.removed, done.moved), (0, 1));
    assert!(g.held(&gone));
    assert_eq!(g.slice(LIVE, 100).removed, 1, "the next cycle takes it");
}

#[test]
fn slices_walk_registers_then_heads_and_an_empty_walk_writes_nothing() {
    let g = Group::new();
    let cursor = format!("{BASE}{REGISTER_CURSOR}");
    let empty = g.slice(LIVE, 1);
    assert!(empty.cycle_ended);
    assert!(!g.held(&cursor), "nothing to walk: no cursor written");
    let commit = g.commit("gone", U3);
    let head = g.head("gone", Some(U3), false, 0);
    let first = g.slice(LIVE, 1);
    assert_eq!(
        (first.registers, first.heads, first.cycle_ended),
        (1, 0, false)
    );
    assert!(!g.held(&commit) && g.held(&head));
    let second = g.slice(LIVE, 1);
    assert_eq!(
        (second.heads, second.removed, second.cycle_ended),
        (1, 1, true)
    );
    assert!(!g.held(&head));
    let at = g.state.read(&cursor, &mut [0u8; 64]).unwrap().unwrap();
    assert_eq!(at.len, 0, "the cycle ended: the cursor is empty");
    let again = g.slice(LIVE, 1);
    assert_eq!((again.keys, again.cycle_ended), (0, true));
    assert_eq!(
        g.state.generation(&cursor).unwrap(),
        at.generation,
        "an empty walk with an empty cursor writes nothing"
    );
}

#[test]
fn a_dry_run_counts_and_removes_nothing() {
    let g = Group::new();
    let commit = g.commit("gone", U3);
    let head = g.head("gone", Some(U3), false, 0);
    let dry = Config {
        dry_run: true,
        ..LIVE
    };
    let done = g.slice(dry, 100);
    assert_eq!(done.removed, 2);
    assert!(g.held(&commit) && g.held(&head));
}

#[test]
fn a_slice_makes_the_group_calls_the_table_says_and_only_pin_reads_of_the_bucket() {
    use oss_blob::state::{MeteredState, StateCounts, StateOp};
    let counts = Arc::new(StateCounts::new("group"));
    let metered = MeteredState::new(Arc::new(MemState::new(1 << 20)), Arc::clone(&counts));
    let g = Group::over(Arc::new(metered));
    g.live("logs", U1);
    g.commit("logs", U1);
    g.commit("logs", U2);
    g.commit("gone", U3);
    g.head("gone", Some(U3), false, 0);
    // What the pins cost on their own.
    let (pit, snap) = g.rig.sources();
    let mut pins = IndexPins::new(100);
    let before = g.objects();
    pit.collect(&mut pins).unwrap();
    snap.collect(&mut pins).unwrap();
    let pins_cost = g.objects() - before;
    let calls: Vec<u64> = StateOp::ALL.iter().map(|op| counts.count(*op)).collect();
    let before = g.objects();
    let done = g.slice(LIVE, 100);
    assert_eq!((done.registers, done.heads, done.removed), (2, 1, 3));
    assert_eq!(g.objects() - before, pins_cost, "the bucket: the pins only");
    let made =
        |op: StateOp| counts.count(op) - calls[StateOp::ALL.iter().position(|o| *o == op).unwrap()];
    // Cursor, the head, two descriptors, two candidates' generations.
    assert_eq!(made(StateOp::Read), 6);
    assert_eq!(made(StateOp::List), 2, "registers, then heads");
    assert_eq!(made(StateOp::Create), 1, "the cursor");
    assert_eq!(made(StateOp::Delete), 3);
    assert_eq!(made(StateOp::Swap) + made(StateOp::ListValues), 0);
    // A page of heads alone reads no pin and nothing of the bucket.
    let g = Group::new();
    g.head("gone", Some(U3), false, 0);
    let before = g.objects();
    assert_eq!(g.slice(LIVE, 100).removed, 1);
    assert_eq!(g.objects(), before);
}

/// Runs `then` once, when the walk reads the register at `at`.
struct Recreate {
    inner: Arc<dyn StateStore>,
    at: String,
    then: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>>,
    done: std::sync::atomic::AtomicBool,
}

impl StateStore for Recreate {
    fn read(
        &self,
        key: &str,
        buf: &mut [u8],
    ) -> oss_blob::BlobResult<Option<oss_blob::register::RegisterRead>> {
        if key == self.at
            && !self.done.swap(true, Ordering::SeqCst)
            && let Some(then) = self.then.get()
        {
            then();
        }
        self.inner.read(key, buf)
    }
    fn swap(
        &self,
        key: &str,
        expected: u64,
        value: &[u8],
    ) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        self.inner.swap(key, expected, value)
    }
    fn create(&self, key: &str, value: &[u8]) -> oss_blob::BlobResult<oss_blob::SwapOutcome> {
        self.inner.create(key, value)
    }
    fn delete(&self, key: &str, expected: u64) -> oss_blob::BlobResult<bool> {
        self.inner.delete(key, expected)
    }
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> oss_blob::BlobResult<oss_blob::ListPage> {
        // LIST: the wrapped store's listing, passed through.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

/// A head is keyed by name: the index created again, and a head of its new
/// incarnation released, while the walk reads the page's heads, must not be
/// judged by a descriptor read before that head.
#[test]
fn a_head_of_an_incarnation_created_during_the_walk_is_kept() {
    let inner: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let old = shard_head_key(BASE, "x", 0);
    let new = shard_head_key(BASE, "x", 1);
    // The hook fires on whichever head the walk reads second.
    let second = old.clone().max(new.clone());
    let wrapper = Arc::new(Recreate {
        inner: Arc::clone(&inner),
        at: second,
        then: std::sync::OnceLock::new(),
        done: std::sync::atomic::AtomicBool::new(false),
    });
    let g = Group::over(Arc::clone(&wrapper) as Arc<dyn StateStore>);
    g.head("x", Some(U1), false, 0);
    let head = ShardHead {
        index: "x".to_owned(),
        shard: 1,
        term: 1,
        owner_node_id: None,
        owner_ephemeral_id: None,
        lease_expires_at_millis: 0,
        index_uuid: Some(U2.to_owned()),
        writers: vec!["n1".to_owned()],
        sealed: false,
    };
    let mut buf = vec![0u8; 4096];
    let len = head.write(&mut buf).unwrap();
    inner.create(&new, &buf[..len]).unwrap();
    let descriptors = DescriptorStore::new(g.rig.store(), BASE, DeleteMode::Conditional)
        .unwrap()
        .with_state(Arc::clone(&inner));
    let hook: Box<dyn Fn() + Send + Sync> = Box::new(move || {
        descriptors
            .create(&IndexRecord::new("x", U2, 2), 1, &mut vec![0u8; 1 << 16])
            .unwrap();
    });
    assert!(wrapper.then.set(hook).is_ok());
    let done = g.slice(LIVE, 100);
    assert_eq!(done.removed, 1, "{done:?}");
    assert!(g.held(&new), "the new incarnation's head stays");
    assert!(!g.held(&old), "the gone one's goes");
}

#[test]
fn a_page_that_fails_three_times_is_claimed_unjudged() {
    let g = Group::new();
    let gone = g.commit("gone", U3);
    let tight = Config {
        descriptor_bytes: 1,
        ..LIVE
    };
    g.live("gone", U1);
    let cursor = format!("{BASE}{REGISTER_CURSOR}");
    let (pit, snap) = g.rig.sources();
    let sweeper = GroupSweeper::new(
        (g.state.as_ref(), &g.descriptors),
        BASE,
        tight,
        (&pit, &snap),
        HOUR,
    );
    for _ in 0..2 {
        assert!(
            sweeper.slice(100, NOW).is_err(),
            "a descriptor too long fails"
        );
        assert!(!g.held(&cursor), "the cursor stays");
    }
    let skipped = sweeper.slice(100, NOW).unwrap();
    assert!(skipped.skipped && skipped.cycle_ended);
    assert_eq!(skipped.removed, 0);
    assert!(g.held(&gone));
    assert!(g.held(&cursor), "the page is claimed");
}
