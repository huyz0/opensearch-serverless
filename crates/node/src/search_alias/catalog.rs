//! Selects the bounded set of indices used by a deployment-wide Count.

use std::collections::BTreeSet;

use oss_mem::MemoryBudget;
use oss_meta::{DescriptorStore, MetaError, Target, validate_index_or_alias};
use oss_rest::{Exception, RestError};

use super::super::multi::MAX_INDEXES;
use crate::route_util::descriptor_visibility as visibility;

use super::GLOBAL_COUNT_CANDIDATES;
use crate::route_util::descriptor_reads::{ReadBudget, reserve, visit_ordered};

pub(super) fn read(
    store: &DescriptorStore,
    buffer_bytes: usize,
    include_hidden: bool,
    budget: &MemoryBudget,
) -> Result<Vec<String>, RestError> {
    let keys = store
        .raw_page_name_sizes("", GLOBAL_COUNT_CANDIDATES)
        .map_err(unavailable)?;
    read_page(store, buffer_bytes, include_hidden, budget, keys)
}

fn read_page(
    store: &DescriptorStore,
    buffer_bytes: usize,
    include_hidden: bool,
    budget: &MemoryBudget,
    mut keys: Vec<(String, u64)>,
) -> Result<Vec<String>, RestError> {
    keys.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    // ALLOC: one reference per admitted raw descriptor name.
    let probes: Vec<_> = keys.iter().map(|(name, _)| name.as_str()).collect();
    let largest = keys.iter().map(|(_, size)| *size).max().unwrap_or(0);
    let largest = usize::try_from(largest).unwrap_or(usize::MAX);
    // The record decoder can charge up to 24 bytes per byte of a listed
    // register. The additional allowance covers the visibility tokenizer.
    let decode_headroom = largest.saturating_mul(24).saturating_add(256 << 10);
    let limits = ReadBudget {
        budget,
        buffer_bytes,
        decode_headroom,
    };
    let mut found = BTreeSet::new();
    visit_ordered(
        store,
        &probes,
        limits,
        unavailable,
        |target| entry(target, include_hidden, budget),
        |name, record| {
            match record {
                Entry::Index => insert(&mut found, name)?,
                Entry::Stream(members) => {
                    for name in &members {
                        insert(&mut found, name)?;
                    }
                }
                Entry::Other => {}
            }
            Ok(())
        },
    )?;
    // ALLOC: at most MAX_INDEXES admitted names.
    Ok(found.into_iter().collect())
}

enum Entry {
    Index,
    Stream(BTreeSet<String>),
    Other,
}

fn entry(
    target: Target<'_>,
    include_hidden: bool,
    budget: &MemoryBudget,
) -> Result<Entry, RestError> {
    match target {
        Target::Index(record) => {
            if !include_hidden {
                let _scratch = reserve(budget, visibility::scratch_bytes(record.settings))?;
                if visibility::hidden(record.settings)? {
                    return Ok(Entry::Other);
                }
            }
            Ok(Entry::Index)
        }
        Target::Alias(alias) if alias.data_stream => {
            let mut members = BTreeSet::new();
            for member in &alias.indices {
                validate_index_or_alias(member)
                    .map_err(MetaError::from)
                    .map_err(unavailable)?;
                insert(&mut members, member)?;
            }
            Ok(Entry::Stream(members))
        }
        _ => Ok(Entry::Other),
    }
}

fn insert(indexes: &mut BTreeSet<String>, index: &str) -> Result<(), RestError> {
    if indexes.contains(index) {
        return Ok(());
    }
    if indexes.len() == MAX_INDEXES {
        // ALLOC: one diagnostic containing the index limit.
        return Err(RestError::illegal_argument(format!(
            "a search over several indexes may visit at most {MAX_INDEXES} indexes"
        )));
    }
    // ALLOC: one validated index name per slot, reserved by the Count route.
    indexes.insert(index.to_owned());
    Ok(())
}

fn unavailable(error: MetaError) -> RestError {
    let (status, kind) = if matches!(error, MetaError::TooManyMatches { .. }) {
        (429, "circuit_breaking_exception")
    } else {
        (500, "exception")
    };
    // ALLOC: one diagnostic for a failed catalog read.
    RestError::exception(status, Exception::new(kind, error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_blob::{BlobStore, Emulator, Rounds, S3Op};
    use oss_format::{IndexRecord, MAX_POINT_IN_TIME_BYTES};
    use oss_mem::{BudgetConfig, Pool};
    use oss_meta::DeleteMode;
    use std::{borrow::Cow, sync::Arc, time::Duration};

    #[test]
    fn a_descriptor_can_grow_after_listing_without_another_get() {
        let store = Arc::new(Rounds::new(Emulator::new(32 << 20, 7)));
        let descriptors =
            DescriptorStore::new(store.clone(), "", DeleteMode::Conditional).expect("catalog");
        let bytes = MAX_POINT_IN_TIME_BYTES;
        // ALLOC: one reusable production register buffer for this fixture.
        let mut scratch = vec![0; bytes];
        let mut version = 0;
        for name in ["a", "b", "c", "d"] {
            let generation = descriptors
                .create(&IndexRecord::new(name, name, 1), 1, &mut scratch)
                .expect("index");
            if name == "a" {
                version = generation;
            }
        }
        let listed = descriptors
            .raw_page_name_sizes("", GLOBAL_COUNT_CANDIDATES)
            .expect("one listing");
        assert!(listed.iter().all(|(_, bytes)| *bytes < 1 << 20));
        let padding = "x".repeat(14 << 20);
        let mapping = format!(r#"{{"_meta":{{"padding":"{padding}"}},"properties":{{}}}}"#);
        let mut large = IndexRecord::new("a", "a", 1);
        large.mapping = Some(Cow::Borrowed(&mapping));
        assert!(
            descriptors
                .update(&large, version, &mut scratch)
                .expect("concurrent update")
                .is_some()
        );
        let budget = MemoryBudget::new(
            &BudgetConfig::new(102 << 20)
                .with_pool(Pool::RequestBodies, 102 << 20)
                .expect("minimum request pool"),
        );
        store.reset(Duration::from_millis(125));
        let names =
            read_page(&descriptors, bytes, false, &budget, listed).expect("grown mapping fits");
        assert_eq!(names, ["a", "b", "c", "d"]);
        assert_eq!(store.meter().count(S3Op::List), 1);
        assert_eq!(store.calls().len(), 4, "{}", store.detail());
        assert_eq!(store.depth(), 2, "{}", store.detail());
    }
}
