//! Crash safety of the stock shard: a power loss at any mutating call of
//! the Lucene directory or the translog disk, with the last translog write
//! torn or not, and the shard reopens holding every operation whose `sync`
//! returned, none of them twice, with its local checkpoint past the last
//! synced sequence number.
// ARITH: test sequence numbers and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

#[path = "fault_disk/mod.rs"]
mod fault_disk;

use oss_stock_engine::engine::Schema;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fault_disk::FaultDisk;

use lucene_store::crashing_directory::CrashingDirectory;
use lucene_store::{Directory, FsDirectory};
use oss_doc::mapping::Mapping;
use oss_shard_engine::Expect;
use oss_stock_engine::engine::{EngineError, LocalShard};
use oss_stock_engine::translog::{MemDisk, TranslogDisk};
use oss_testkit::TempDir;

/// What a get answers for an id: `(seq_no, version, source)`, or nothing.
type Doc = Option<(i64, i64, String)>;

fn mapping() -> Arc<Mapping> {
    Arc::new(Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping"))
}

/// What a run acknowledged, and the one write it attempted after that.
#[derive(Default)]
struct Acked {
    docs: BTreeMap<String, Doc>,
    last_synced_seq_no: i64,
    in_doubt: Option<(String, Doc)>,
}

/// Writes, syncs after each, and flushes now and then, until a call fails.
fn workload(shard: &mut LocalShard<'_>, acked: &mut Acked) -> Result<(), EngineError> {
    for i in 0..24i64 {
        let id = format!("d{}", i % 5);
        let doc = if i % 7 == 6 {
            acked.in_doubt = Some((id.clone(), None));
            shard.delete(&id, None, &Expect::default())?;
            None
        } else {
            let source = format!(r#"{{"n":{i}}}"#);
            acked.in_doubt = Some((id.clone(), None));
            let w = shard.index(&id, source.as_bytes(), None, false, &Expect::default())?;
            Some((w.seq_no, w.version, source))
        };
        acked.in_doubt = Some((id.clone(), doc.clone()));
        if i % 3 == 1 {
            // A refresh commits operations no sync has reached yet.
            shard.refresh()?;
        }
        shard.sync()?;
        acked.last_synced_seq_no = shard.seq_no_stats().max_seq_no;
        acked.docs.insert(id.clone(), doc);
        acked.in_doubt = None;
        if i % 4 == 2 {
            shard.get(&id, true)?;
        }
        if i % 5 == 4 {
            // A primary alone: its global checkpoint is its own, persisted
            // by the flush's sync.
            shard.set_global_checkpoint(acked.last_synced_seq_no);
            shard.flush(false)?;
        }
    }
    Ok(())
}

fn get(shard: &mut LocalShard<'_>, id: &str) -> Doc {
    shard.get(id, true).expect("reads").map(|f| {
        (
            f.seq_no,
            f.version,
            String::from_utf8(f.source).expect("utf-8"),
        )
    })
}

/// Creates a shard, arms `arm` on the fresh directory and disk, runs the
/// workload until it fails, loses power on both, reopens and checks.
/// Answers how many directory and disk calls the run made.
fn run_once(label: &str, torn: bool, arm: impl Fn(&CrashingDirectory, &FaultDisk)) -> (u64, usize) {
    let tmp = TempDir::new("engine-crash");
    let mem = MemDisk::new();
    let disk = FaultDisk {
        inner: mem.clone(),
        writes_left: Arc::new(AtomicUsize::new(usize::MAX)),
    };
    let dir = CrashingDirectory::new(tmp.path(), 7);
    let mut acked = Acked {
        last_synced_seq_no: -1,
        ..Acked::default()
    };
    let shared: Arc<dyn TranslogDisk> = Arc::new(disk.clone());
    let mut shard = LocalShard::create(&dir, shared, Schema::new(mapping()), 1, Box::new(|| 0))
        .expect("creates");
    let (ops_before, writes_before) = (dir.ops(), disk.writes_left.load(Ordering::SeqCst));
    arm(&dir, &disk);
    let outcome = workload(&mut shard, &mut acked);
    if let Err(EngineError::Translog(_) | EngineError::Engine(_)) = &outcome {
        assert!(
            matches!(
                shard.index("late", b"{}", None, false, &Expect::default()),
                Err(EngineError::Failed(_))
            ),
            "{label}: a failed shard takes no more writes"
        );
    }
    let finished = outcome.is_ok();
    drop(shard);
    let used = (
        dir.ops() - ops_before,
        writes_before - disk.writes_left.load(Ordering::SeqCst).min(writes_before),
    );
    dir.power_loss().expect("power loss");
    mem.crash(torn);
    let dir = FsDirectory::open(tmp.path());
    let shared: Arc<dyn TranslogDisk> = Arc::new(mem.clone());
    let (mut shard, _) = LocalShard::open(
        &dir as &dyn Directory,
        shared,
        Schema::new(mapping()),
        1,
        Box::new(|| 0),
    )
    .unwrap_or_else(|e| panic!("{label}: reopen failed: {e:?}"));
    for (id, doc) in &acked.docs {
        let found = get(&mut shard, id);
        let doubt = acked.in_doubt.as_ref().filter(|(d, _)| d == id);
        assert!(
            found == *doc || doubt.is_some_and(|(_, later)| found == *later),
            "{label}: {id} is {found:?}, acknowledged {doc:?}, in doubt {doubt:?}",
        );
    }
    if let Some((id, later)) = &acked.in_doubt
        && !acked.docs.contains_key(id)
    {
        let found = get(&mut shard, id);
        assert!(
            found.is_none() || found == *later,
            "{label}: {id} is {found:?}"
        );
    }
    shard.refresh().expect("commits");
    let mut held = Vec::new();
    oss_shard_engine::seq_nos_above(&dir, -1, |s| held.push(s)).expect("reads");
    held.sort_unstable();
    let len = held.len();
    held.dedup();
    assert_eq!(held.len(), len, "{label}: an operation applied twice");
    let stats = shard.seq_no_stats();
    assert!(
        stats.local_checkpoint >= acked.last_synced_seq_no,
        "{label}: local checkpoint {} below the last synced {}",
        stats.local_checkpoint,
        acked.last_synced_seq_no
    );
    let next = shard
        .index("next", br#"{"n":0}"#, None, false, &Expect::default())
        .expect("writes on");
    assert_eq!(
        next.seq_no,
        stats.max_seq_no + 1,
        "{label}: numbering continues"
    );
    if finished {
        assert_eq!(acked.in_doubt, None);
    }
    used
}

#[test]
fn a_power_loss_at_any_directory_call_keeps_every_synced_operation() {
    let (calls, _) = run_once("no crash", false, |_, _| {});
    assert!(calls > 20, "the workload commits: {calls} calls");
    for n in 1..=calls {
        run_once(&format!("directory call {n}"), n % 2 == 0, |dir, _| {
            dir.crash_after(n)
        });
    }
}

#[test]
fn a_power_loss_at_any_translog_write_keeps_every_synced_operation() {
    let (_, writes) = run_once("no crash", false, |_, _| {});
    assert!(writes > 24, "every operation syncs: {writes} writes");
    for budget in 0..=writes {
        for torn in [false, true] {
            run_once(
                &format!("translog write {budget} torn {torn}"),
                torn,
                |_, disk| {
                    disk.writes_left.store(budget, Ordering::SeqCst);
                },
            );
        }
    }
}
