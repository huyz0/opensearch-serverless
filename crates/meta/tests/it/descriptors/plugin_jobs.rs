//! docs/specs/job-framework slice 5b: a plugin's jobs in the registry, over
//! the three backends.

use std::sync::Arc;

use oss_blob::S3Op::{Get, Put};
use oss_format::FormatError;
use oss_meta::{MetaError, PluginJobStore};

use crate::descriptors::{BASE, Backend, all, counted};

fn store(b: &Backend) -> PluginJobStore {
    PluginJobStore::new(Arc::clone(&b.store), BASE, "p-mon-monitor").unwrap()
}

fn sum(sent: &[(oss_blob::S3Op, u64)], op: oss_blob::S3Op) -> u64 {
    sent.iter().filter(|(o, _)| *o == op).map(|(_, n)| n).sum()
}

#[test]
fn a_job_is_put_read_replaced_and_deleted() {
    for b in all() {
        let s = store(&b);
        assert_eq!(s.get("acme", "m1").unwrap(), None);
        s.put("acme", "m1", 60, 10).unwrap();
        s.put("acme", "m2", 30, 10).unwrap();
        assert_eq!(s.get("acme", "m1").unwrap(), Some(60), "{:?}", b.kind);
        s.put("acme", "m1", 90, 10).unwrap();
        assert_eq!(s.get("acme", "m1").unwrap(), Some(90));
        assert_eq!(s.jobs("acme").unwrap().len(), 2);
        assert!(s.delete("acme", "m1").unwrap());
        assert!(!s.delete("acme", "m1").unwrap());
        assert_eq!(s.get("acme", "m1").unwrap(), None);
        assert_eq!(s.get("acme", "m2").unwrap(), Some(30));
        // Another tenant's jobs are its own.
        assert_eq!(s.get("other", "m2").unwrap(), None);
    }
}

#[test]
fn the_tenant_is_in_the_registry_while_it_holds_a_job() {
    for b in all() {
        let s = store(&b);
        assert!(!s.registry().is_registered("acme").unwrap());
        s.put("acme", "m1", 60, 10).unwrap();
        s.put("acme", "m2", 60, 10).unwrap();
        assert!(s.registry().is_registered("acme").unwrap(), "{:?}", b.kind);
        assert!(s.delete("acme", "m1").unwrap());
        assert!(s.registry().is_registered("acme").unwrap(), "one job left");
        assert!(s.delete("acme", "m2").unwrap());
        assert!(!s.registry().is_registered("acme").unwrap(), "no job left");
        s.put("acme", "m3", 60, 10).unwrap();
        assert!(s.registry().is_registered("acme").unwrap());
    }
}

#[test]
fn a_kind_holds_no_more_jobs_than_its_limit_and_a_replacement_is_not_one_more() {
    for b in all() {
        let s = store(&b);
        s.put("acme", "a", 60, 2).unwrap();
        s.put("acme", "b", 60, 2).unwrap();
        assert!(
            matches!(
                s.put("acme", "c", 60, 2),
                Err(MetaError::Format(FormatError::TooLarge { .. }))
            ),
            "{:?}",
            b.kind
        );
        s.put("acme", "a", 120, 2).unwrap();
        assert_eq!(s.jobs("acme").unwrap().len(), 2);
    }
}

#[test]
fn an_id_that_is_not_a_path_segment_is_refused_before_anything_is_written() {
    for b in all() {
        let s = store(&b);
        let (r, sent) = counted(b.meter(), || s.put("acme", "a/b", 60, 10));
        assert!(matches!(r, Err(MetaError::Format(_))));
        assert_eq!(sum(&sent, Put), 0);
        assert!(s.put("acme", "", 60, 10).is_err());
        assert!(s.put("acme", "a", 0, 10).is_err());
    }
}

/// A put that changes nothing writes nothing; a new job is one read and one
/// write of its register and the registry's one read and one swap.
#[test]
fn a_put_costs_its_register_and_the_registry_and_an_identical_one_costs_a_read() {
    for b in all() {
        let s = store(&b);
        let (_, first) = counted(b.meter(), || s.put("acme", "m1", 60, 10).unwrap());
        // The first job of a kind also writes the marker that says the kind
        // is in use: one read and one create.
        assert_eq!(sum(&first, Get), 3, "{:?}: {first:?}", b.kind);
        assert_eq!(sum(&first, Put), 3, "{:?}: {first:?}", b.kind);
        let (_, more) = counted(b.meter(), || s.put("acme", "m2", 60, 10).unwrap());
        assert_eq!(sum(&more, Get), 2, "{:?}: {more:?}", b.kind);
        assert_eq!(sum(&more, Put), 2, "{:?}: {more:?}", b.kind);
        let (_, same) = counted(b.meter(), || s.put("acme", "m1", 60, 10).unwrap());
        assert_eq!(sum(&same, Get), 1, "{:?}: {same:?}", b.kind);
        assert_eq!(sum(&same, Put), 0, "{:?}: {same:?}", b.kind);
    }
}

#[test]
fn claims_are_per_job_and_per_slot() {
    for b in all() {
        let s = store(&b);
        s.put("acme", "m1", 60, 10).unwrap();
        let first = s.registry().claim("acme", "m1", 7, None).unwrap();
        assert!(first.won);
        assert!(!s.registry().claim("acme", "m1", 7, None).unwrap().won);
        assert!(s.registry().claim("acme", "m2", 7, None).unwrap().won);
        assert!(s.registry().claim("acme", "m1", 8, None).unwrap().won);
    }
}

#[test]
fn a_register_that_is_damaged_is_an_error_and_not_an_empty_set() {
    for b in all() {
        let s = store(&b);
        let key = oss_format::plugin_jobs_key_in(BASE, "p-mon-monitor", "acme").unwrap();
        b.store.create_register(&key, b"not a job\n").unwrap();
        assert!(matches!(s.jobs("acme"), Err(MetaError::Format(_))));
        assert!(s.put("acme", "a", 60, 10).is_err());
    }
}
