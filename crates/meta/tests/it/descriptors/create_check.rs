//! A create check refuses a create before anything is recorded or written.

use std::sync::Arc;

use oss_format::IndexRecord;
use oss_meta::{ChangeStripes, DeleteMode, MetaError, Snapshot};

use crate::descriptors::{BASE, Backend, all, counted};

const NOW: i64 = 1_763_164_800_000;

fn stripes(b: &Backend) -> ChangeStripes {
    ChangeStripes::new(Arc::clone(&b.store), BASE).unwrap()
}

fn read(s: &ChangeStripes, name: &str) -> Snapshot {
    s.read(ChangeStripes::stripe_of(name)).unwrap()
}

/// Refuses every name starting with `java-`.
struct HeldElsewhere;

impl oss_meta::CreateCheck for HeldElsewhere {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        if name.starts_with("java-") {
            return Err(MetaError::Refused {
                status: 400,
                kind: "resource_already_exists_exception",
                reason: format!("[{name}] is held elsewhere"),
            });
        }
        Ok(())
    }
}

#[test]
fn a_create_the_check_refuses_writes_and_records_nothing() {
    use std::sync::atomic::AtomicBool;
    for b in all() {
        let d = b
            .descriptors(DeleteMode::Tombstone)
            .record_changes_in(stripes(&b))
            .bump_creates_while(Arc::new(AtomicBool::new(true)))
            .check_creates_with(Arc::new(HeldElsewhere));
        let s = stripes(&b);
        let mut buf = vec![0u8; 4096];
        let before = read(&s, "java-logs");
        let (refused, sent) = counted(b.meter(), || {
            d.create(&IndexRecord::new("java-logs", "u", 1), NOW, &mut buf)
        });
        assert!(
            matches!(refused, Err(MetaError::Refused { status: 400, .. })),
            "{refused:?}"
        );
        assert!(
            sent.iter().all(|(_, n)| *n == 0),
            "refused before any request {:?}: {sent:?}",
            b.kind
        );
        let alias = d.create_alias(
            &oss_format::AliasRecord::new("java-alias", &["x"]),
            NOW,
            &mut buf,
        );
        assert!(matches!(alias, Err(MetaError::Refused { .. })), "{alias:?}");
        let after = read(&s, "java-logs");
        assert!(after.unchanged_since("java-logs", before.epoch, before.generation));
        d.create(&IndexRecord::new("own-logs", "u", 1), NOW, &mut buf)
            .unwrap();
    }
}

/// Passes only `java-logs`, counting its questions.
struct ReleaseOnly(std::sync::atomic::AtomicUsize);

impl oss_meta::CreateCheck for ReleaseOnly {
    fn check(&self, name: &str) -> Result<(), MetaError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if name == "java-logs" {
            return Ok(());
        }
        Err(MetaError::Refused {
            status: 409,
            kind: "illegal_state_exception",
            reason: format!("[{name}] is not this release's"),
        })
    }
}

#[test]
fn a_checked_create_asks_its_own_check_in_place_of_the_stores_and_bumps_the_stripe() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    for b in all() {
        let d = b
            .descriptors(DeleteMode::Tombstone)
            .record_changes_in(stripes(&b))
            .bump_creates_while(Arc::new(AtomicBool::new(true)))
            .check_creates_with(Arc::new(HeldElsewhere));
        let s = stripes(&b);
        let mut buf = vec![0u8; 4096];
        let release = ReleaseOnly(AtomicUsize::new(0));
        let (refused, sent) = counted(b.meter(), || {
            d.create_checked(
                &IndexRecord::new("java-other", "u", 1),
                &release,
                NOW,
                &mut buf,
            )
        });
        assert!(
            matches!(refused, Err(MetaError::Refused { status: 409, .. })),
            "{refused:?}"
        );
        assert!(sent.iter().all(|(_, n)| *n == 0), "{:?}: {sent:?}", b.kind);
        let before = read(&s, "java-logs");
        d.create_checked(
            &IndexRecord::new("java-logs", "u", 1),
            &release,
            NOW,
            &mut buf,
        )
        .unwrap();
        assert_eq!(release.0.load(Ordering::Relaxed), 2, "asked once a create");
        let after = read(&s, "java-logs");
        assert!(
            !after.unchanged_since("java-logs", before.epoch, before.generation),
            "the stripe is bumped: {:?}",
            b.kind
        );
        let taken = d.create_checked(
            &IndexRecord::new("java-logs", "u", 1),
            &release,
            NOW,
            &mut buf,
        );
        assert!(matches!(taken, Err(MetaError::AlreadyExists)), "{taken:?}");
    }
}

#[test]
fn the_place_check_is_asked_before_every_create_whatever_check_it_asks() {
    use std::sync::atomic::AtomicUsize;
    for b in all() {
        // The place check refuses `java-` names; the release check passes
        // `java-logs`, as a release given in the store's check's place would.
        let d = b
            .descriptors(DeleteMode::Tombstone)
            .place_creates_with(Arc::new(HeldElsewhere));
        let mut buf = vec![0u8; 4096];
        let release = ReleaseOnly(AtomicUsize::new(0));
        let (refused, sent) = counted(b.meter(), || {
            d.create_checked(
                &IndexRecord::new("java-logs", "u", 1),
                &release,
                NOW,
                &mut buf,
            )
        });
        assert!(
            matches!(refused, Err(MetaError::Refused { status: 400, .. })),
            "{refused:?}"
        );
        assert!(sent.iter().all(|(_, n)| *n == 0), "{:?}: {sent:?}", b.kind);
        let plain = d.create(&IndexRecord::new("java-x", "u", 1), NOW, &mut buf);
        assert!(matches!(plain, Err(MetaError::Refused { .. })), "{plain:?}");
        let alias = d.create_alias(
            &oss_format::AliasRecord::new("java-alias", &["x"]),
            NOW,
            &mut buf,
        );
        assert!(matches!(alias, Err(MetaError::Refused { .. })), "{alias:?}");
        assert!(matches!(
            d.check_create("java-y"),
            Err(MetaError::Refused { .. })
        ));
        d.create(&IndexRecord::new("own-logs", "u", 1), NOW, &mut buf)
            .unwrap();
    }
}
