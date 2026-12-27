//! A create check refuses a create before anything is recorded or written.

use std::sync::Arc;

use oss_format::IndexRecord;
use oss_meta::{ChangeStripes, DeleteMode, MetaError, Snapshot};

use crate::{BASE, Backend, all, counted};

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
