use lucene_store::{ByteBuffersDirectory, DataOutput, Directory};
use oss_format::{FileLocation, ManifestEntry, encode_manifest};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};

use super::{Charge, REFUSED, ShardMemory, commit_bytes, listed_bytes};

const POOL: usize = 1_000;

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 20)
            .with_pool(Pool::WriterShards, POOL)
            .unwrap(),
    )
}

fn memory(budget: &MemoryBudget, reserve: bool, merge_held: usize) -> ShardMemory {
    ShardMemory {
        budget: budget.clone(),
        reserve,
        merge_held,
    }
}

/// A reserving role whose pool holds `merge_held` for merges, as configured.
fn reserving(budget: &MemoryBudget, merge_held: usize) -> (ShardMemory, oss_mem::Reservation) {
    let held = budget
        .try_reserve(Pool::WriterShards, merge_held)
        .expect("fits");
    (memory(budget, true, merge_held), held)
}

fn dir_of(sizes: &[(&str, usize)]) -> ByteBuffersDirectory {
    let dir = ByteBuffersDirectory::new();
    for (name, size) in sizes {
        let mut out = dir.create_output(name).expect("creates");
        out.write_bytes(&vec![7u8; *size]);
        out.close().expect("closes");
    }
    dir
}

#[test]
fn a_counting_role_charges_what_it_holds_and_refuses_nothing() {
    let budget = budget();
    let counts = memory(&budget, false, 0);
    let mut held = counts.before_open("[a][0]", 1_500).unwrap();
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        1_500,
        "past the limit, counted"
    );
    let dir = dir_of(&[("_0.cfs", 2_000)]);
    counts.after_fill("[a][0]", &mut held, &dir).unwrap();
    assert_eq!(budget.in_use(Pool::WriterShards), 2_000);
    assert!(
        !counts.refuses_writes(),
        "a counting role never refuses a write"
    );
    drop(held);
    assert_eq!(budget.in_use(Pool::WriterShards), 0);
}

#[test]
fn a_counting_role_opens_however_far_past_its_pool_it_already_is() {
    let budget = MemoryBudget::new(&BudgetConfig::new(1 << 20));
    let counts = memory(&budget, false, 0);
    let first = counts.before_open("[a][0]", 10).unwrap();
    let second = counts.before_open("[b][0]", 0).unwrap();
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        10,
        "a pool of no bytes only counts"
    );
    drop((first, second));
}

#[test]
fn a_reserving_role_refuses_by_name_even_when_the_pool_is_already_past_its_limit() {
    let budget = budget();
    let counted = memory(&budget, false, 0)
        .before_open("[a][0]", 1_200)
        .unwrap();
    let refused = memory(&budget, true, 0)
        .before_open("[b][0]", 0)
        .unwrap_err();
    assert!(refused.starts_with(REFUSED), "{refused}");
    drop(counted);
}

#[test]
fn a_reserving_role_refuses_a_commit_larger_than_the_pool_less_its_merges_for_good() {
    let budget = budget();
    let (reserves, _merges) = reserving(&budget, 200);
    let refused = reserves.before_open("[a][0]", 801).unwrap_err();
    assert!(refused.starts_with(REFUSED), "{refused}");
    assert!(
        refused.contains("[a][0]") && refused.contains("PERMANENT"),
        "{refused}"
    );
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        200,
        "a refusal holds nothing beside what merges hold"
    );
    let held = reserves.before_open("[a][0]", 800).unwrap();
    assert_eq!(budget.in_use(Pool::WriterShards), 1_000);
    drop(held);
}

#[test]
fn a_second_open_that_would_eat_the_merges_bytes_is_refused_for_now() {
    let budget = budget();
    let (reserves, _merges) = reserving(&budget, 200);
    let first = reserves.before_open("[a][0]", 500).unwrap();
    let refused = reserves.before_open("[b][0]", 400).unwrap_err();
    assert!(refused.starts_with(REFUSED), "{refused}");
    assert!(refused.contains("TRANSIENT"), "{refused}");
    assert_eq!(budget.in_use(Pool::WriterShards), 700);
    assert!(
        reserves.before_open("[b][0]", 300).is_ok(),
        "what fits beside the merges' bytes opens"
    );
    drop(first);
}

#[test]
fn files_the_manifest_did_not_measure_are_charged_once_read_or_refused() {
    let budget = budget();
    let (reserves, _merges) = reserving(&budget, 100);
    let mut held = reserves.before_open("[a][0]", 300).unwrap();
    let dir = dir_of(&[("_0.cfs", 300), ("_0.si", 200)]);
    reserves.after_fill("[a][0]", &mut held, &dir).unwrap();
    assert_eq!(held.bytes(), 500);
    let mut other = reserves.before_open("[b][0]", 100).unwrap();
    let big = dir_of(&[("_0.cfs", 450)]);
    let refused = reserves.after_fill("[b][0]", &mut other, &big).unwrap_err();
    assert!(refused.starts_with(REFUSED), "{refused}");
    assert_eq!(other.bytes(), 100, "a refused fill holds what it reserved");
}

#[test]
fn a_smaller_fill_gives_the_difference_back() {
    let budget = budget();
    let reserves = memory(&budget, true, 0);
    let mut held = reserves.before_open("[a][0]", 600).unwrap();
    reserves
        .after_fill("[a][0]", &mut held, &dir_of(&[("_0.cfs", 250)]))
        .unwrap();
    assert_eq!(budget.in_use(Pool::WriterShards), 250);
}

#[test]
fn growth_past_the_pool_is_charged_and_refuses_writes_until_it_shrinks() {
    let budget = budget();
    let reserves = memory(&budget, true, 0);
    let mut held = reserves.before_open("[a][0]", 900).unwrap();
    let dir = dir_of(&[("_0.cfs", 900)]);
    reserves.after_fill("[a][0]", &mut held, &dir).unwrap();
    let mut charge = Charge { held };
    let mut out = dir.create_output("_1.cfs").expect("creates");
    out.write_bytes(&[1u8; 300]);
    out.close().expect("closes");
    charge.recharge(&dir);
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        1_200,
        "a flush is never refused"
    );
    assert!(reserves.refuses_writes());
    dir.delete_file("_0.cfs").expect("deletes");
    charge.recharge(&dir);
    assert_eq!(budget.in_use(Pool::WriterShards), 300);
    assert!(!reserves.refuses_writes());
    drop(charge);
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        0,
        "a closed slot gives it all back"
    );
}

#[test]
fn a_commit_is_measured_by_the_files_its_manifest_gives_a_length_to() {
    let entry = |name, length| ManifestEntry {
        name,
        location: FileLocation::Whole { term_dir: "t=3" }.encode(),
        length,
    };
    let manifest = encode_manifest(3, None, &[entry("_0.cfs", 700), entry("_0.si", 40)], -1, -1)
        .expect("encodes");
    assert_eq!(commit_bytes(&manifest), 740);
    assert_eq!(
        commit_bytes(b"not a manifest"),
        0,
        "unreadable: measured once read"
    );
}

#[test]
fn a_directory_is_measured_by_its_files() {
    assert_eq!(listed_bytes(&dir_of(&[])), 0);
    assert_eq!(listed_bytes(&dir_of(&[("a", 3), ("b", 4)])), 7);
}
