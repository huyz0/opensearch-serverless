//! docs/specs/ebs-accept AC-7 (EA-v-c): the scrub copies a bad pinned file
//! of a shard on node disks again from the holders its commit names, never
//! from the object store; with none to ask, it waits for a retry.

// ARITH: test request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use oss_blob::{BlobError, BlobResult};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};

use super::super::scrub::{Counted, Rig, rig_on};
use super::{Repair, Step};
use crate::local_copy::ScrubSource;
use crate::peer_blob::BlobPeer;

/// A blob of shard `logs/0` (uuid `u1`) as its holders and the store keep it.
const ON_DISKS: &str = "segments/logs#u1#0/t=1/_0.cfs";

/// A holder serving one whole blob.
struct Holder {
    key: &'static str,
    bytes: Vec<u8>,
    calls: AtomicU64,
}

impl BlobPeer for Holder {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if ask.key != self.key {
            return answer(BlobReadResponse::NotFound);
        }
        let len = self.bytes.len() as u64;
        if ask.start >= len {
            return Err(BlobError::NotFound);
        }
        let end = (ask.start + u64::from(ask.len)).min(len);
        answer(BlobReadResponse::Found {
            object_len: len,
            bytes: &self.bytes[ask.start as usize..end as usize],
        })
    }
}

/// A rig on [`ON_DISKS`] whose node reaches holder `h1`, and the look-up
/// answering `source` for shard `logs/0` of uuid `u1`.
fn on_disks(source: ScrubSource) -> (Rig, Arc<Holder>) {
    on_disks_with(ON_DISKS, Arc::new(Mutex::new(source)))
}

/// [`on_disks`] with holder `h1` serving `served` only, and the look-up
/// answering whatever `source` holds when asked.
fn on_disks_with(served: &'static str, source: Arc<Mutex<ScrubSource>>) -> (Rig, Arc<Holder>) {
    let r = rig_on(ON_DISKS, 1 << 20);
    let len = r.at + r.total();
    let bytes = super::super::read(&*r.s3, ON_DISKS, 0, len);
    let holder = Arc::new(Holder {
        key: served,
        bytes,
        calls: AtomicU64::new(0),
    });
    let reached = Arc::clone(&holder);
    assert!(r.copies.set_hold_dial(Box::new(move |id: &str| {
        (id == "h1").then(|| (Arc::clone(&reached) as Arc<dyn BlobPeer>, false))
    })));
    assert!(r.copies.set_scrub_sources(Box::new(move |shard| {
        assert_eq!(shard, ("logs", "u1", "0"));
        source.lock().unwrap().clone()
    })));
    (r, holder)
}

/// Flips a byte in the second pinned file and walks to it: the reader's
/// `seg/r` sorts before this key.
fn flip(r: &Rig) -> Step {
    let mut bytes = r.local_bytes();
    let at = usize::try_from(r.lens[0]).unwrap() + 2_000;
    bytes[at] ^= 0x40;
    r.overwrite(&bytes);
    r.walk(&Counted::default())
        .into_iter()
        .find(|s| matches!(s, Step::Bad { .. }))
        .expect("the bad file found")
}

#[test]
fn a_bad_file_of_a_shard_on_node_disks_is_copied_from_its_holders_with_no_get() {
    let (r, holder) = on_disks(ScrubSource::Peers(vec!["h1".to_owned()]));
    let step = flip(&r);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets(), gets, "no object-store read");
    assert!(holder.calls.load(Ordering::Relaxed) > 0, "the holder asked");
    assert!(
        r.held_alone(r.at + r.lens[0], r.lens[1]),
        "the bad one copied"
    );
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.from_peers.load(Relaxed), stats.unserved.load(Relaxed)),
        (1, 0)
    );
    assert!(stats.json().contains(r#""from_peers":1,"unserved":0"#));
}

#[test]
fn with_no_holder_to_ask_or_its_index_unread_a_bad_file_waits_and_is_never_fetched() {
    for source in [ScrubSource::Peers(Vec::new()), ScrubSource::Unknown] {
        let (r, holder) = on_disks(source.clone());
        let step = flip(&r);
        let gets = r.gets();
        let now = Instant::now();
        let repair = r.copies.scrub_repair(&step, now, &mut [0u8; 4096]);
        assert_eq!(repair, Repair::Unrepaired, "{source:?}");
        assert_eq!(r.gets(), gets, "no object-store read: {source:?}");
        assert_eq!(holder.calls.load(Ordering::Relaxed), 0);
        let stats = r.copies.scrub_stats();
        assert_eq!(stats.unserved.load(Relaxed), 1);
        assert_eq!(stats.unrepaired_now(), 1, "retried later");
        // A retry asks again, still never the object store.
        let later = now + crate::local_copy::RETRY_FIRST;
        assert_eq!(r.copies.scrub_retry(later, &mut [0u8; 4096]), 0);
        assert_eq!(r.gets(), gets);
    }
}

#[test]
fn a_bad_file_of_an_index_in_the_object_store_is_fetched_as_before() {
    let (r, holder) = on_disks(ScrubSource::Store);
    let step = flip(&r);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Repaired);
    assert_eq!(r.gets() - gets, 1, "the bad file fetched");
    assert_eq!(holder.calls.load(Ordering::Relaxed), 0);
}

#[test]
fn a_holder_without_the_file_leaves_it_unserved_and_never_fetched() {
    let source = Arc::new(Mutex::new(ScrubSource::Peers(vec!["h1".to_owned()])));
    let (r, holder) = on_disks_with("segments/other#u1#0/t=1/_0.cfs", source);
    let step = flip(&r);
    let gets = r.gets();
    let repair = r
        .copies
        .scrub_repair(&step, Instant::now(), &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Unrepaired);
    assert_eq!(r.gets(), gets, "no object-store read");
    assert!(holder.calls.load(Ordering::Relaxed) > 0, "the holder asked");
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.from_peers.load(Relaxed), stats.unserved.load(Relaxed)),
        (0, 1)
    );
    assert_eq!(stats.unrepaired_now(), 1, "retried later");
}

#[test]
fn a_retry_is_copied_from_the_holders_a_later_commit_names() {
    let source = Arc::new(Mutex::new(ScrubSource::Peers(Vec::new())));
    let (r, holder) = on_disks_with(ON_DISKS, Arc::clone(&source));
    let step = flip(&r);
    let gets = r.gets();
    let now = Instant::now();
    let repair = r.copies.scrub_repair(&step, now, &mut [0u8; 4096]);
    assert_eq!(repair, Repair::Unrepaired);
    *source.lock().unwrap() = ScrubSource::Peers(vec!["h1".to_owned()]);
    let later = now + crate::local_copy::RETRY_FIRST;
    assert_eq!(r.copies.scrub_retry(later, &mut [0u8; 4096]), 1);
    assert_eq!(r.gets(), gets, "no object-store read");
    assert!(holder.calls.load(Ordering::Relaxed) > 0, "the holder asked");
    assert!(
        r.held_alone(r.at + r.lens[0], r.lens[1]),
        "the bad one copied"
    );
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.from_peers.load(Relaxed), stats.unserved.load(Relaxed)),
        (1, 1)
    );
    assert_eq!(stats.unrepaired_now(), 0);
}
