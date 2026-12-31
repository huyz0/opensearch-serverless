//! docs/specs/serverless-clusters/SPEC.md: an index whose slot is frozen
//! or sealed for a move refuses every catalog change, by the record it
//! would replace and by the change check, before any write.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::S3Op::Put;
use oss_format::{AliasRecord, IndexRecord, SLOT_SEALED_KEY};
use oss_meta::{DeleteMode, DescriptorStore, HeldAt, MetaError, SLOT_SEALED, Target};

use crate::descriptors::alias_mutations::{NOW, at_now, mutations};
use crate::descriptors::index_lifecycle::{NO_PINS, NoHeads, lifecycle, queue};
use crate::descriptors::{all, counted};

const SEALED: &str = r#"{"index.serverless.slot_sealed":"true"}"#;

/// Refuses every change of a name starting with `moving-` while `frozen`.
struct Frozen(AtomicBool);

impl oss_meta::CreateCheck for Frozen {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if self.0.load(Ordering::Relaxed) && name.starts_with("moving-") {
            return Err(MetaError::Refused {
                status: 503,
                kind: "serverless_slot_frozen",
                reason: format!("[{name}] is frozen"),
            });
        }
        Ok(())
    }

    fn moves(&self) -> bool {
        true
    }
}

fn held<'b>(d: &DescriptorStore, name: &str, buf: &'b mut [u8]) -> (IndexRecord<'b>, HeldAt) {
    let read = d.resolve(name, buf).unwrap();
    let Target::Index(record) = read.target else {
        panic!("{name} is an index");
    };
    let at = HeldAt::of(&record, read.generation);
    (record, at)
}

/// `name` created, then sealed as the seal route seals it.
fn sealed_index(d: &DescriptorStore, name: &str) {
    let mut buf = vec![0u8; 4096];
    let mut read = vec![0u8; 4096];
    d.create(&IndexRecord::new(name, "u", 1), NOW, &mut buf)
        .unwrap();
    let (mut record, at) = held(d, name, &mut read);
    assert!(!at.sealed);
    record.settings = SEALED.as_bytes();
    d.update_slot_seal(&record, at.generation, &mut buf)
        .unwrap()
        .expect("sealed");
}

fn sealed_by(d: &DescriptorStore, name: &str, settings: &'static str) {
    let mut buf = vec![0u8; 4096];
    let mut read = vec![0u8; 4096];
    d.create(&IndexRecord::new(name, "u", 1), NOW, &mut buf)
        .unwrap();
    let (mut record, at) = held(d, name, &mut read);
    record.settings = settings.as_bytes();
    d.update_slot_seal(&record, at.generation, &mut buf)
        .unwrap()
        .expect("sealed");
}

fn is_sealed_refusal<T: std::fmt::Debug>(r: &Result<T, MetaError>) -> bool {
    matches!(r, Err(MetaError::Refused { status: 503, kind, .. }) if *kind == SLOT_SEALED)
}

#[test]
fn a_sealed_record_refuses_every_update_even_one_dropping_its_key() {
    for b in all() {
        let d = b.descriptors(DeleteMode::Tombstone);
        sealed_index(&d, "logs");
        let mut read = vec![0u8; 4096];
        let (record, at) = held(&d, "logs", &mut read);
        assert!(at.sealed && record.slot_sealed(), "{:?}", b.kind);
        let mut buf = vec![0u8; 4096];
        let mut unsealed = record.clone();
        unsealed.settings = b"{}";
        let (refused, sent) = counted(b.meter(), || d.update(at, &unsealed, &mut buf));
        assert!(is_sealed_refusal(&refused), "{refused:?}");
        assert!(sent.iter().all(|(_, n)| *n == 0), "{sent:?}");
        // The move's own lift clears it, and changes go on.
        let lifted = d
            .update_slot_seal(&unsealed, at.generation, &mut buf)
            .unwrap()
            .expect("lifted");
        let mut next = unsealed.clone();
        next.mapping_version = 2;
        let again = d
            .update(held(&d, "logs", &mut vec![0u8; 4096]).1, &next, &mut buf)
            .unwrap();
        assert_eq!(again, Some(lifted + 1), "{:?}", b.kind);
    }
}

#[test]
fn the_seal_key_is_read_flat_or_nested_and_only_when_true() {
    for (settings, sealed) in [
        (SEALED, true),
        (r#"{"index":{"serverless":{"slot_sealed":"true"}}}"#, true),
        (r#"{"index.serverless.slot_sealed":"false"}"#, false),
        (r#"{"index.serverless.other":"slot_sealed"}"#, false),
        ("{}", false),
    ] {
        let mut record = IndexRecord::new("logs", "u", 1);
        record.settings = settings.as_bytes();
        assert_eq!(record.slot_sealed(), sealed, "{settings}");
    }
    assert_eq!(SLOT_SEALED_KEY, "index.serverless.slot_sealed");
}

#[test]
fn a_frozen_name_refuses_updates_alias_swaps_and_deletes_before_any_request() {
    for b in all() {
        let check = Arc::new(Frozen(AtomicBool::new(false)));
        let d = b
            .descriptors(DeleteMode::Tombstone)
            .check_changes_with(Arc::clone(&check) as Arc<dyn oss_meta::CreateCheck>);
        let mut buf = vec![0u8; 4096];
        let mut read = vec![0u8; 4096];
        d.create(&IndexRecord::new("moving-logs", "u", 1), NOW, &mut buf)
            .unwrap();
        d.create_alias(&AliasRecord::new("moving-alias", &["x"]), NOW, &mut buf)
            .unwrap();
        check.0.store(true, Ordering::Relaxed);
        let (record, at) = held(&d, "moving-logs", &mut read);
        let (refused, sent) = counted(b.meter(), || d.update(at, &record, &mut buf));
        assert!(
            matches!(refused, Err(MetaError::Refused { status: 503, .. })),
            "{refused:?}"
        );
        assert!(sent.iter().all(|(_, n)| *n == 0), "{sent:?}");
        let alias = AliasRecord::new("moving-alias", &["y"]);
        let swap = d.update_alias(&alias, 1, &mut buf);
        assert!(matches!(swap, Err(MetaError::Refused { .. })), "{swap:?}");
        let gone = d.delete_if_unchanged("moving-logs", at, NOW);
        assert!(matches!(gone, Err(MetaError::Refused { .. })), "{gone:?}");
        // The seal itself is the move's own change.
        let mut sealing = record.clone();
        sealing.settings = SEALED.as_bytes();
        d.update_slot_seal(&sealing, at.generation, &mut buf)
            .unwrap()
            .expect("sealed while frozen");
        // Other names change as before.
        d.create(&IndexRecord::new("logs", "u", 1), NOW, &mut buf)
            .unwrap();
        let mut read2 = vec![0u8; 4096];
        let (other, at) = held(&d, "logs", &mut read2);
        assert!(d.update(at, &other, &mut buf).unwrap().is_some());
    }
}

#[test]
fn a_delete_of_a_sealed_index_files_no_reclaim_intent() {
    for b in all() {
        let d = b.descriptors(DeleteMode::Conditional);
        sealed_index(&d, "logs");
        let q = queue(&b.store);
        let mut l = lifecycle(&d, &q, &NoHeads, &NO_PINS);
        let (refused, sent) = counted(b.meter(), || l.delete_index("logs", None, NOW));
        assert!(is_sealed_refusal(&refused), "{refused:?}");
        assert!(
            sent.iter().all(|(op, _)| *op != Put),
            "only the read: {sent:?}"
        );
        assert!(
            held(&d, "logs", &mut vec![0u8; 4096]).1.sealed,
            "{:?}",
            b.kind
        );
    }
}

#[test]
fn an_alias_keeps_a_sealed_member_and_changes_nothing() {
    for b in all() {
        let check = Arc::new(Frozen(AtomicBool::new(false)));
        let d = b
            .descriptors(DeleteMode::Tombstone)
            .check_changes_with(Arc::clone(&check) as Arc<dyn oss_meta::CreateCheck>);
        let mut buf = vec![0u8; 4096];
        let mut read = vec![0u8; 4096];
        for name in ["a", "b"] {
            d.create(&IndexRecord::new(name, "u", 1), NOW, &mut buf)
                .unwrap();
        }
        let mut m = mutations(&d, &at_now);
        m.create_alias(&AliasRecord::new("both", &["a", "b"]))
            .unwrap();
        let (mut record, at) = held(&d, "b", &mut read);
        record.settings = SEALED.as_bytes();
        d.update_slot_seal(&record, at.generation, &mut buf)
            .unwrap()
            .expect("sealed");
        let before = m.resolve_for_mutation("both").unwrap().expect("alias");
        let without_b = AliasRecord::new("both", &["a"]);
        let (refused, sent) = counted(b.meter(), || {
            m.update_alias(&before.alias, &without_b, before.generation)
        });
        assert!(is_sealed_refusal(&refused), "{refused:?}");
        assert!(sent.iter().all(|(op, _)| *op != Put), "{sent:?}");
        let deleted = m.delete_alias(&before.alias, before.generation);
        assert!(is_sealed_refusal(&deleted), "{deleted:?}");
        let after = m.resolve_for_mutation("both").unwrap().expect("alias");
        assert_eq!(after.generation, before.generation, "{:?}", b.kind);
        assert_eq!(after.alias.indices, before.alias.indices);
    }
}

#[test]
fn a_seal_landing_between_a_read_and_its_swap_wins_and_the_retry_is_refused() {
    for b in all() {
        let d = b.descriptors(DeleteMode::Tombstone);
        let mut buf = vec![0u8; 4096];
        d.create(&IndexRecord::new("logs", "u", 1), NOW, &mut buf)
            .unwrap();
        let mut read = vec![0u8; 4096];
        let (record, stale) = held(&d, "logs", &mut read);
        let mut changed = record.clone();
        changed.mapping_version = 2;
        // The seal lands first: one swap.
        let mut sealing = record.clone();
        sealing.settings = SEALED.as_bytes();
        let (sealed, sent) = counted(b.meter(), || {
            d.update_slot_seal(&sealing, stale.generation, &mut buf)
        });
        assert!(sealed.unwrap().is_some(), "{:?}", b.kind);
        assert_eq!(
            sent.iter()
                .filter(|(op, _)| *op == Put)
                .map(|(_, n)| n)
                .sum::<u64>(),
            1,
            "{:?}: {sent:?}",
            b.kind
        );
        assert_eq!(d.update(stale, &changed, &mut buf).unwrap(), None);
        let mut again = vec![0u8; 4096];
        let (_, fresh) = held(&d, "logs", &mut again);
        assert!(is_sealed_refusal(&d.update(fresh, &changed, &mut buf)));
    }
}

#[test]
fn settings_past_what_the_parser_takes_still_read_sealed() {
    let pad = "x".repeat(300 << 10);
    let sealed = format!(r#"{{"index.pad":"{pad}","index.serverless.slot_sealed" : "true"}}"#);
    let named = format!(r#"{{"index.pad":"{pad}","index.note":"slot_sealed"}}"#);
    let off = format!(r#"{{"index.pad":"{pad}","index.serverless.slot_sealed":"false"}}"#);
    let other = format!(r#"{{"index.pad":"{pad}","index.x.not_slot_sealed":true}}"#);
    let nested = format!(r#"{{"index":{{"pad":"{pad}","serverless":{{"slot_sealed":true}}}}}}"#);
    for (settings, want) in [
        (&sealed, true),
        (&nested, true),
        (&named, false),
        (&off, false),
        (&other, false),
    ] {
        let mut record = IndexRecord::new("logs", "u", 1);
        record.settings = settings.as_bytes();
        assert!(oss_format::ClusterSettings::parse(record.settings).is_err());
        assert_eq!(record.slot_sealed(), want);
    }
}

#[test]
fn adding_a_sealed_index_to_an_alias_leaves_the_alias_as_it_was() {
    for b in all() {
        let d = b.descriptors(DeleteMode::Tombstone);
        let mut buf = vec![0u8; 4096];
        for name in ["a", "b"] {
            d.create(&IndexRecord::new(name, "u", 1), NOW, &mut buf)
                .unwrap();
        }
        let mut m = mutations(&d, &at_now);
        m.create_alias(&AliasRecord::new("some", &["a"])).unwrap();
        let mut read = vec![0u8; 4096];
        let (mut record, at) = held(&d, "b", &mut read);
        record.settings = SEALED.as_bytes();
        d.update_slot_seal(&record, at.generation, &mut buf)
            .unwrap()
            .expect("sealed");
        let before = m.resolve_for_mutation("some").unwrap().expect("alias");
        let with_b = AliasRecord::new("some", &["a", "b"]);
        let added = m.update_alias(&before.alias, &with_b, before.generation);
        assert!(is_sealed_refusal(&added), "{added:?}");
        let after = m.resolve_for_mutation("some").unwrap().expect("alias");
        assert!(!after.alias.mutation_pending(), "{:?}", b.kind);
        assert_eq!(after.alias.indices, before.alias.indices);
    }
}

#[test]
fn a_retire_deletes_only_a_sealed_index_whatever_the_change_check_says() {
    for b in all() {
        for (mode, n) in [(DeleteMode::Conditional, "c"), (DeleteMode::Tombstone, "t")] {
            let (logs, open) = (format!("moving-logs-{n}"), format!("moving-open-{n}"));
            let check = Arc::new(Frozen(AtomicBool::new(true)));
            let d = b
                .descriptors(mode)
                .check_changes_with(Arc::clone(&check) as Arc<dyn oss_meta::CreateCheck>);
            check.0.store(false, Ordering::Relaxed);
            sealed_index(&d, &logs);
            d.create(&IndexRecord::new(&open, "u", 1), NOW, &mut vec![0u8; 4096])
                .unwrap();
            check.0.store(true, Ordering::Relaxed);
            let q = queue(&b.store);
            let mut l = lifecycle(&d, &q, &NoHeads, &NO_PINS);
            assert!(is_sealed_refusal(&l.delete_index(&logs, None, NOW)));
            let (refused, sent) = counted(b.meter(), || {
                l.retire_index_with(&open, None, NOW, |_, _| {})
            });
            assert!(
                matches!(refused, Err(MetaError::Refused { status: 409, .. })),
                "{refused:?}"
            );
            assert!(sent.iter().all(|(op, _)| *op != Put), "{sent:?}");
            assert!(
                l.retire_index_with(&logs, Some("other"), NOW, |_, _| {})
                    .unwrap()
                    .is_none(),
                "another incarnation is not retired"
            );
            let mut told = false;
            let gone = l
                .retire_index_with(&logs, Some("u"), NOW, |_, _| told = true)
                .unwrap();
            assert!(gone.is_some() && told, "{:?} {mode:?}", b.kind);
            assert!(
                d.get(&logs, &mut vec![0u8; 4096]).unwrap().is_none(),
                "{:?} {mode:?}",
                b.kind
            );
            assert!(
                l.retire_index_with(&logs, None, NOW, |_, _| {})
                    .unwrap()
                    .is_none()
            );
        }
    }
}

#[test]
fn an_automatic_retire_deletes_only_what_its_own_move_sealed() {
    for b in all() {
        let d = b.descriptors(DeleteMode::Conditional);
        sealed_index(&d, "plain");
        sealed_by(
            &d,
            "mine",
            r#"{"index.serverless.slot_sealed":"true","index.serverless.sealed_by_move":"0-9-b-3-17"}"#,
        );
        sealed_by(
            &d,
            "theirs",
            r#"{"index.serverless.slot_sealed":"true","index.serverless.sealed_by_move":"0-9-c-2-11"}"#,
        );
        sealed_by(
            &d,
            "unsealed",
            r#"{"index.serverless.sealed_by_move":"0-9-b-3-17"}"#,
        );
        let q = queue(&b.store);
        let mut l = lifecycle(&d, &q, &NoHeads, &NO_PINS);
        for (kept, why) in [
            ("plain", oss_meta::SEALED_BY_OTHER),
            ("theirs", oss_meta::SEALED_BY_OTHER),
            ("unsealed", "serverless_slot_unsealed_exception"),
        ] {
            let (refused, sent) = counted(b.meter(), || {
                l.retire_sealed_by(kept, "0-9-b-3-17", NOW, |_, _| {})
            });
            assert!(
                matches!(refused, Err(MetaError::Refused { status: 409, kind, .. }) if kind == why),
                "{kept}: {refused:?}"
            );
            assert!(sent.iter().all(|(op, _)| *op != Put), "{sent:?}");
            assert!(d.get(kept, &mut vec![0u8; 4096]).unwrap().is_some());
        }
        let gone = l
            .retire_sealed_by("mine", "0-9-b-3-17", NOW, |_, _| {})
            .unwrap();
        assert!(gone.is_some(), "{:?}", b.kind);
        assert!(d.get("mine", &mut vec![0u8; 4096]).unwrap().is_none());
        assert!(
            l.retire_sealed_by("mine", "0-9-b-3-17", NOW, |_, _| {})
                .unwrap()
                .is_none()
        );
    }
}
