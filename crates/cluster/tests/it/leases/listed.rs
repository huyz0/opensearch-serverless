//! docs/specs/metadata-on-state/SPEC.md AC-34: a refresh over a register
//! store that serves a listing with values reads two leases one by one and
//! takes the rest from one listing; its answers, its prunes and the index
//! it leaves are those of a refresh that reads every lease.

use std::sync::Arc;

use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, StateStore};
use oss_blob::store::ListPage;
use oss_blob::{BlobError, BlobResult, RegisterRead, SwapOutcome};
use oss_cluster::LeaseRead;

use crate::leases::{BASE, Fleet, TTL, ids, lease};

/// How a test's register store answers a listing with values.
#[derive(Clone, Copy)]
enum Mode {
    /// Not served, as by an object store.
    Unserved,
    /// One register a page, so a listing reaches the member cap first.
    OneAPage,
    /// Unavailable each time.
    Failing,
    /// A cut page holding nothing, each time.
    Stuck,
}

/// The in-memory register store, its listing with values as `mode` says.
struct Store(MemState, Mode);

impl Store {
    fn of(mode: Mode) -> Arc<dyn StateStore> {
        Arc::new(Self(MemState::new(1 << 20), mode))
    }
}

impl StateStore for Store {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.0.read(key, buf)
    }
    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.0.swap(key, expected, value)
    }
    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.0.create(key, value)
    }
    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.0.delete(key, expected)
    }
    // LIST: the in-memory map; no store request.
    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: passed on to the in-memory map.
        self.0.list(prefix, start_after, max_keys, visit)
    }
    // LIST: the same map.
    fn list_values(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        _max_bytes: usize,
        visit: &mut dyn FnMut(&str, u64, &[u8]),
    ) -> BlobResult<Option<ListPage>> {
        match self.1 {
            Mode::Unserved => Ok(None),
            // LIST: the in-memory map, one register a page.
            Mode::OneAPage => self.0.list_values(prefix, start_after, 0, visit),
            Mode::Failing => Err(BlobError::Unavailable),
            Mode::Stuck => Ok(Some(ListPage {
                keys: 0,
                truncated: true,
            })),
        }
    }
}

fn key(id: &str) -> String {
    format!("{BASE}cluster/members/lease-{id}")
}

/// Ten live members, one listed with its lease gone, one listed long dead;
/// then a fresh node refreshes twice, a lifetime apart. Its answers, the
/// index left, and the state calls it made.
fn run(
    inner: Arc<dyn StateStore>,
    strays: usize,
    gone: &[&str],
) -> (Vec<String>, Arc<StateCounts>, u64, u64) {
    let fleet = Fleet::new();
    let counts = Arc::new(StateCounts::new("memory"));
    let state: Arc<dyn StateStore> =
        Arc::new(MeteredState::new(Arc::clone(&inner), Arc::clone(&counts)));
    let node = || {
        fleet
            .node_with(fleet.config(true))
            .with_state(Arc::clone(&state))
    };
    let nodes: Vec<_> = (1..=12).map(|_| node()).collect();
    for (at, n) in nodes.iter().enumerate() {
        n.renew(&lease(&format!("n{:02}", at + 1))).unwrap();
    }
    let mut buf = vec![0u8; 1 << 16];
    // Leases deleted while the index names them.
    for id in gone {
        let generation = inner.read(&key(id), &mut buf).unwrap().unwrap().generation;
        assert!(inner.delete(&key(id), generation).unwrap());
    }
    // n12's lease ran out long ago.
    let held = inner
        .read(&key("n12"), &mut buf)
        .unwrap()
        .unwrap()
        .generation;
    let mut dead = lease("n12");
    dead.expires_at_millis = 0;
    let len = dead.write(&mut buf).unwrap();
    assert!(matches!(
        inner.swap(&key("n12"), held, &buf[..len]).unwrap(),
        SwapOutcome::Applied(_)
    ));
    // Leases of nodes the index never named, sorting before the members.
    for i in 0..strays {
        let len = lease(&format!("a{i:02}")).write(&mut buf).unwrap();
        inner
            .create(&key(&format!("a{i:02}")), &buf[..len])
            .unwrap();
    }
    let observer = node();
    let mut seen = Vec::new();
    let reads = || counts.count(StateOp::Read);
    let at = reads();
    let first = observer.refresh().unwrap();
    let mut refresh_reads = reads() - at;
    seen.push(format!("live {:?}", ids(&first.live)));
    seen.push(format!("dead {:?}", ids(&first.dead_with_epochs)));
    seen.push(format!("index {:?}", observer.enrolled_ids().unwrap()));
    // A lifetime on, n01..n05 renewed and the rest did not.
    fleet.clock.advance(TTL / 2 + 1);
    for (at, n) in nodes.iter().take(5).enumerate() {
        n.renew(&lease(&format!("n{:02}", at + 1))).unwrap();
    }
    fleet.clock.advance(TTL / 2 + 1);
    let at = reads();
    let second = observer.refresh().unwrap();
    refresh_reads += reads() - at;
    seen.push(format!("live then {:?}", ids(&second.live)));
    let listings = observer.lease_reads().count(LeaseRead::Listing);
    (seen, counts, listings, refresh_reads)
}

#[test]
fn a_refresh_takes_the_leases_after_two_from_one_listing_with_the_same_answers() {
    let (read_each, each_counts, each_listings, each_reads) =
        run(Store::of(Mode::Unserved), 0, &["n11"]);
    let (listed, listed_counts, listings, listed_reads) =
        run(Arc::new(MemState::new(1 << 20)), 0, &["n11"]);
    assert_eq!(listed, read_each);
    assert_eq!(
        read_each[0],
        r#"live ["n01", "n02", "n03", "n04", "n05", "n06", "n07", "n08", "n09", "n10"]"#
    );
    assert_eq!(
        read_each[2],
        r#"index ["n01", "n02", "n03", "n04", "n05", "n06", "n07", "n08", "n09", "n10"]"#
    );
    assert_eq!(
        read_each[3],
        r#"live then ["n01", "n02", "n03", "n04", "n05"]"#
    );
    // Read one by one: every lease, both times. The unserved store is asked
    // once in the node's life and never again, and no page is counted.
    assert_eq!(each_listings, 0);
    assert_eq!(each_counts.count(StateOp::ListValues), 1);
    // Listed: one page a refresh, after two reads each.
    assert_eq!(listings, 2);
    assert_eq!(listed_counts.count(StateOp::ListValues), 2);
    // Each refresh reads the index and the digest; then 12 leases and 10
    // one by one, or two each and the rest from the listing.
    assert_eq!(each_reads, 2 + 12 + 2 + 10);
    assert_eq!(listed_reads, 2 + 2 + 2 + 2);
}

#[test]
fn a_listing_cut_at_the_member_cap_leaves_the_keys_past_it_to_one_read_each() {
    let (read_each, _, _, each_reads) = run(Store::of(Mode::Unserved), 10, &["n04", "n11"]);
    let (listed, counts, listings, listed_reads) =
        run(Store::of(Mode::OneAPage), 10, &["n04", "n11"]);
    assert_eq!(listed, read_each);
    // 16 pages a refresh, one lease each, up to the member cap: the ten
    // strays and n01..n07 but n04, which the listing passes over as gone.
    // Past the cut each lease is read: n08..n12, then n08..n10. Each refresh
    // also reads the index, the digest and n01, n02; the first one prunes
    // n04 and n11 with one read more.
    assert_eq!(listings, 32);
    assert_eq!(counts.count(StateOp::ListValues), 32);
    assert_eq!(each_reads, 26);
    assert_eq!(listed_reads, (4 + 5 + 1) + (4 + 3));
}

#[test]
fn a_failed_listing_leaves_every_lease_to_one_read_and_is_tried_each_refresh() {
    let (read_each, _, _, each_reads) = run(Store::of(Mode::Unserved), 0, &["n11"]);
    let (failed, counts, listings, failed_reads) = run(Store::of(Mode::Failing), 0, &["n11"]);
    assert_eq!(failed, read_each);
    assert_eq!(listings, 0);
    assert_eq!(counts.count(StateOp::ListValues), 2);
    assert_eq!(failed_reads, each_reads);
}

#[test]
fn a_cut_page_that_holds_nothing_is_a_failed_listing_not_a_loop() {
    let (read_each, _, _, each_reads) = run(Store::of(Mode::Unserved), 0, &["n11"]);
    let (stuck, counts, listings, stuck_reads) = run(Store::of(Mode::Stuck), 0, &["n11"]);
    assert_eq!(stuck, read_each);
    assert_eq!((listings, counts.count(StateOp::ListValues)), (2, 2));
    assert_eq!(stuck_reads, each_reads);
}
