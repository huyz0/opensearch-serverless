//! How long writing and loading a snapshot of a replica's registers
//! takes, by register bytes: the cost a snapshot policy trades against
//! the log memory it frees. A measurement, run by hand; provisional.

// ARITH: test sizes; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

use std::time::Instant;

use oss_state::fsdisk::FsDisk;
use oss_state::kv::Kv;
use oss_state::members::Members;
use oss_state::snapshot::{self, Meta};

#[test]
#[ignore = "measurement, run by hand"]
fn snapshot_write_and_load_time_by_register_bytes() {
    for mib in [16_usize, 64, 160] {
        let dir =
            std::env::temp_dir().join(format!("oss-snapshot-cost-{mib}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let disk = FsDisk::open(&dir).expect("disk");
        let mut kv = Kv::new(1 << 31);
        let value = vec![7_u8; 5 * 1_024];
        for i in 0..(mib * 1_048_576 / value.len()) {
            assert!(kv.load(&format!("held/{i:07}"), 1, &value));
        }
        let meta = Meta {
            index: 10,
            term: 1,
            digest: 0,
            members: Members::bootstrap(&[1, 2, 3]),
        };
        let started = Instant::now();
        let copy = kv.clone();
        let cloned = started.elapsed();
        drop(copy);
        println!("{mib} MiB of registers: a full copy {cloned:?}");
        let started = Instant::now();
        let cpu = cpu_seconds();
        snapshot::write(&*disk, meta, &kv, true).expect("written");
        let wrote = (started.elapsed(), cpu_seconds() - cpu);
        let started = Instant::now();
        let loaded = snapshot::load_newest(&*disk, 1 << 31).expect("loads");
        assert!(loaded.is_some());
        println!(
            "{mib} MiB of registers: write {:?} ({:.2} s CPU), load {:?}",
            wrote.0,
            wrote.1,
            started.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

// This process's CPU seconds, user and system, from /proc/self/stat.
fn cpu_seconds() -> f64 {
    let mut stat = String::new();
    if let Ok(f) = std::fs::File::open("/proc/self/stat") {
        let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(f), &mut stat);
    }
    let fields: Vec<&str> = stat
        .rsplit(')')
        .next()
        .unwrap_or("")
        .split_whitespace()
        .collect();
    let ticks = |i: usize| {
        fields
            .get(i)
            .and_then(|f| f.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    (ticks(11) + ticks(12)) / 100.0
}
