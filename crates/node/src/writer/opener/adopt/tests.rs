use lucene_store::ByteBuffersDirectory;
use oss_format::{ManifestEntry, ShardRef, encode_manifest};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};

use super::super::super::prepare::standby::{Extent, Standby};
use super::{WARM_FETCH_MAX_BYTES, plan};

const AT: ShardRef<'static> = ShardRef {
    index: "a",
    uuid: "ua",
    shard: 0,
};

fn manifest(term: u64, files: &[(&str, u64)]) -> Vec<u8> {
    let entries: Vec<ManifestEntry<'_>> = files
        .iter()
        .map(|(name, length)| ManifestEntry {
            name,
            location: "t=1".to_owned(),
            length: *length,
        })
        .collect();
    encode_manifest(term, Some("node-1"), &entries, -1, -1).expect("encodes")
}

/// A standby read at `generation` of the commit `files` names.
fn standby(generation: u64, files: &[(&str, u64)]) -> Standby {
    let bytes = manifest(1, files);
    let parsed = oss_format::CommitManifest::parse(&bytes).expect("parses");
    let extents = AT
        .resolve("", &parsed)
        .expect("resolves")
        .into_iter()
        .map(|f| Extent {
            name: f.name.into_owned(),
            key: f.key,
            offset: f.offset,
            length: f.length.expect("length"),
        })
        .collect();
    let budget = MemoryBudget::new(
        &BudgetConfig::new(1 << 20)
            .with_pool(Pool::OpenIndexes, 1 << 20)
            .expect("fits"),
    );
    Standby {
        generation,
        manifest: bytes.clone(),
        extents,
        dir: ByteBuffersDirectory::new(),
        reserved: budget.try_reserve(Pool::OpenIndexes, 0).expect("room"),
    }
}

#[test]
fn a_commit_that_builds_on_the_standby_copies_what_it_holds_and_fetches_the_rest() {
    let s = standby(3, &[("_0.cfs", 10), ("_1.cfs", 7)]);
    let register = manifest(1, &[("_0.cfs", 10), ("_1.cfs", 8), ("_2.cfs", 5)]);
    let (reuse, fetch) = plan(&s, (&register, 5), 1, &AT, "").expect("warm");
    assert_eq!(reuse, vec!["_0.cfs".to_owned()]);
    let fetched: Vec<(&str, u64)> = fetch.iter().map(|f| (f.name.as_str(), f.length)).collect();
    assert_eq!(
        fetched,
        vec![("_1.cfs", 8), ("_2.cfs", 5)],
        "a changed length is fetched"
    );
    assert!(
        plan(&s, (&register, 3), 1, &AT, "").is_some(),
        "the same generation"
    );
}

#[test]
fn a_commit_of_another_term_or_older_than_the_standby_is_not_planned() {
    let s = standby(3, &[("_0.cfs", 10)]);
    let register = manifest(1, &[("_0.cfs", 10)]);
    assert!(plan(&s, (&register, 2), 1, &AT, "").is_none(), "older");
    assert!(
        plan(&s, (&register, 5), 2, &AT, "").is_none(),
        "another term"
    );
    assert!(
        plan(&s, (&register, 3), 2, &AT, "").is_some(),
        "the standby's own generation, whatever term the prepare named"
    );
    assert!(plan(&s, (b"not a manifest", 5), 1, &AT, "").is_none());
}

#[test]
fn fetching_past_the_byte_bound_is_not_planned() {
    let s = standby(3, &[("_0.cfs", 10)]);
    let at_bound = manifest(1, &[("_0.cfs", 10), ("_1.cfs", WARM_FETCH_MAX_BYTES)]);
    assert!(plan(&s, (&at_bound, 4), 1, &AT, "").is_some());
    let past = manifest(1, &[("_0.cfs", 10), ("_1.cfs", WARM_FETCH_MAX_BYTES + 1)]);
    assert!(plan(&s, (&past, 4), 1, &AT, "").is_none());
}
