//! docs/specs/ebs-scrub AC-11: what a holder's checksum scrub costs in
//! object-store requests, over a holder's local copies of the in-process
//! S3 emulator's files.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
#![allow(clippy::disallowed_methods)]

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use oss_blob::copy::{NoPace, lucene_file};
use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::copy_confirm::CopyFiles;
use oss_node::disk_class::Marks;
use oss_node::local_copy::{LocalCopies, ScrubRun, Settings};
use oss_testkit::{TempDir, budget};
use oss_transport::actions::copy_confirm::CopyFile;

const SECOND: Duration = Duration::from_secs(1);

struct Rig {
    dir: TempDir,
    s3: Arc<Emulator>,
    copies: Arc<LocalCopies>,
    /// The local run: its offset in `pack/q` and length, and the second
    /// pinned file's offset and length in the pack.
    at: u64,
    total: u64,
    second: (u64, u64),
}

/// A holder pinning two touching files of `pack/q`, held as one run.
fn rig() -> Rig {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let first = lucene_file(b"a file no shard here pins");
    let (a, b) = (lucene_file(b"segment info"), lucene_file(&[3_u8; 5_000]));
    let at = first.len() as u64;
    let lens = [a.len() as u64, b.len() as u64];
    let pack = [first, a, b].concat();
    s3.put("pack/q", &mut SliceSource::new(&pack), &mut [0u8; 4096])
        .unwrap();
    let dir = TempDir::new("scrub-budget");
    let settings = Settings {
        dir: dir.path().to_path_buf(),
        bytes: 1 << 20,
        max_extents: 100,
        bytes_per_second: 1 << 30,
        confirm: None,
        confirm_bulk: None,
    };
    let memory = MemoryBudget::new(
        &BudgetConfig::new(4 << 20)
            .with_pool(Pool::OpenIndexes, 4 << 20)
            .unwrap(),
    );
    let copies = LocalCopies::start_paced(
        &settings,
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        Arc::new(NoPace),
        &memory,
    )
    .unwrap();
    copies.set_marks(Marks {
        enabled: false,
        ..Marks::default()
    });
    let files = [(at, lens[0]), (at + lens[0], lens[1])].map(|(offset, len)| CopyFile {
        key: "pack/q".to_owned(),
        offset,
        len,
    });
    let key = CommitKey {
        term: 1,
        generation: 5,
    };
    copies
        .copy(("i/0", Some("logs")), key, Files::Whole, &files)
        .unwrap();
    Rig {
        dir,
        s3,
        copies,
        at,
        total: lens[0] + lens[1],
        second: (at + lens[0], lens[1]),
    }
}

impl Rig {
    /// Ticks the scrub at a high rate until `done` or a minute of ticks.
    fn tick_until(&self, run: &mut ScrubRun, done: impl Fn(&LocalCopies) -> bool) {
        let now = Instant::now();
        for i in 0..60 {
            if done(&self.copies) {
                return;
            }
            self.copies
                .scrub_tick(run, 1 << 30, SECOND, now + SECOND * i);
        }
        assert!(done(&self.copies), "{}", self.copies.scrub_stats().json());
    }
}

/// The files under `dir`, at any depth.
fn files_under(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else {
            found.push(path);
        }
    }
    found
}

// docs/specs/ebs-scrub AC-11
#[test]
fn the_scrub_off_and_a_good_cycle_ask_for_nothing_and_a_repair_gets_only_the_bad_file() {
    let r = rig();
    let mut run = ScrubRun::new(None);
    // A day of ticks at rate 0 reads and asks for nothing.
    let (start, before) = (Instant::now(), r.s3.meter().total());
    for i in 0..86_400 {
        r.copies.scrub_tick(&mut run, 0, SECOND, start + SECOND * i);
    }
    assert_eq!(r.copies.scrub_stats().runs.load(Relaxed), 0);
    budget::check(
        "ebs.scrub.off.requests",
        r.s3.meter().total() - before,
        "a day of scrub ticks at rate 0, one run held",
    );
    let before = r.s3.meter().total();
    r.tick_until(&mut run, |c| c.scrub_stats().cycles.load(Relaxed) >= 2);
    assert_eq!(r.copies.scrub_stats().files.load(Relaxed), 4, "read twice");
    budget::check(
        "ebs.scrub.good_cycle.requests",
        r.s3.meter().total() - before,
        "two cycles over one held run of two good pinned files",
    );
    // A byte of the second file flipped on disk.
    let files = files_under(&r.dir.path().join("extents.v2"));
    assert_eq!(files.len(), 1, "one local run");
    let mut bytes = std::fs::read(&files[0]).unwrap();
    assert_eq!(bytes.len() as u64, r.total);
    let flip = usize::try_from(r.second.0 - r.at + 100).unwrap();
    bytes[flip] ^= 0x40;
    std::fs::write(&files[0], bytes).unwrap();
    let (before, gets) = (r.s3.meter().total(), r.s3.meter().count(S3Op::GetRange));
    r.tick_until(&mut run, |c| c.scrub_stats().repaired.load(Relaxed) >= 1);
    let stats = r.copies.scrub_stats();
    assert_eq!(
        (stats.corrupt.load(Relaxed), stats.split.load(Relaxed)),
        (1, 1)
    );
    assert_eq!(
        r.s3.meter().count(S3Op::GetRange) - gets,
        1,
        "one ranged GET"
    );
    budget::check(
        "ebs.scrub.repair.requests",
        r.s3.meter().total() - before,
        "one bad file in a run with one good file: the good one split out from disk",
    );
}
