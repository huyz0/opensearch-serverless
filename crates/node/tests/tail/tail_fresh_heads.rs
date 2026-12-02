//! docs/specs/reader-unowned-shard AC-7: the freshness check reads the heads
//! of different shards at once, never one after another under a lock.

#![cfg(feature = "reader")]

use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_node::overlay_builder::TailFetcher;
use oss_node::tail_fresh::TailFresh;
use oss_node::tail_held::TailHeld;
use oss_transport::actions::tail::{FetchRequest, FetchResponse, NONE};

const U: &str = "uuid-a";
const W: &str = "writer";

/// A writer that is gone (`None`), or one that says the shard is not its own.
struct Fetcher(bool);

impl TailFetcher for Fetcher {
    fn fetch(&self, _writer: &str, _request: &FetchRequest) -> Option<FetchResponse> {
        self.0.then_some(FetchResponse {
            records: Vec::new(),
            subscription: NONE,
            complete: false,
            claimed_through: i64::MAX,
        })
    }
}

/// A check whose head reads for shard 0 wait for shard 1's to start, and
/// whether they met: only reads of different shards run at once meet.
/// `unowned`: the writer let the shards go and the released head is read;
/// else the writer is gone and the owner is read.
fn meeting(unowned: bool) -> (TailFresh, Arc<AtomicBool>) {
    let met = Arc::new(AtomicBool::new(false));
    let (tx, rx) = sync_channel::<()>(1);
    let rx = Mutex::new(rx);
    let seen = Arc::clone(&met);
    let read = Arc::new(move |shard: u32| {
        if shard == 0 {
            let got = rx.lock().unwrap().recv_timeout(Duration::from_secs(3));
            seen.store(got.is_ok(), Ordering::SeqCst);
        } else {
            let _ = tx.try_send(());
        }
    });
    let now = Arc::new(AtomicI64::new(1_000));
    let clock = Arc::new(move || now.load(Ordering::SeqCst)) as oss_node::tail_reader_link::Clock;
    let fresh = TailFresh::new(
        Arc::new(TailHeld::new()),
        Arc::new(Fetcher(unowned)),
        "me".to_owned(),
        clock,
        true,
    );
    let fresh = if unowned {
        fresh.with_unowned(Arc::new(move |_, shard| {
            read(shard);
            true
        }))
    } else {
        fresh.with_owner(Arc::new(move |_, shard| {
            read(shard);
            None
        }))
    };
    (fresh, met)
}

/// Searches shards 0 and 1 at once, shard 0 first.
fn ensure_both(fresh: &TailFresh) {
    std::thread::scope(|s| {
        let first = s.spawn(|| fresh.ensure_fresh("logs", U, 0, W, 5, &|| {}));
        std::thread::sleep(Duration::from_millis(50));
        let second = s.spawn(|| fresh.ensure_fresh("logs", U, 1, W, 5, &|| {}));
        first.join().unwrap();
        second.join().unwrap();
    });
}

#[test]
fn the_heads_of_different_shards_are_read_at_once() {
    let (fresh, met) = meeting(false);
    ensure_both(&fresh);
    assert!(
        met.load(Ordering::SeqCst),
        "owner reads waited on each other"
    );
    let (fresh, met) = meeting(true);
    ensure_both(&fresh);
    assert!(
        met.load(Ordering::SeqCst),
        "head reads waited on each other"
    );
}
