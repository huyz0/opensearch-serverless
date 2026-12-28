//! docs/specs/index-migration AC-6: what a migration group sends its owner.

use super::*;
use oss_transport::actions::write::Versioned;
use oss_writer::index::VersionType;

/// A migration run's group carries its generation, and every item its version, to the owner.
#[test]
fn a_migration_group_carries_its_run_and_each_items_version() {
    let versioned = |version_type: VersionType, version: i64, migration: Option<u64>| {
        let mut op = op(Kind::Index, false, b"{}");
        op.action.expect = Expect {
            version,
            version_type,
            ..Expect::default()
        };
        op.action.migration = migration;
        op
    };
    let ops = [
        versioned(VersionType::ExternalGte, 8, Some(4)),
        versioned(VersionType::Internal, -3, Some(4)),
        versioned(VersionType::External, 9, Some(4)),
    ];
    let ids = ["1", "2", "3"];
    let f = fake(Answer::Outcomes(vec![ok(true), ok(true), ok(true)]));
    let results = routes(fleet(), &f, "n1").forward("n2", &info(), 2, &planned(&ops, &ids));
    assert!(
        results
            .iter()
            .all(|r| matches!(r, ItemResult::Written { .. }))
    );
    let seen = f.seen.lock().expect("lock");
    let (_, request) = &seen[0];
    assert_eq!(request.migration, Some(4));
    let versions: Vec<_> = request.operations.iter().map(|o| o.version).collect();
    assert_eq!(
        versions,
        [
            Some(Versioned::ExternalGte(8)),
            None,
            Some(Versioned::External(9))
        ]
    );
    drop(seen);

    // A group mixing runs is never built; one that did is not sent.
    let mixed = [
        versioned(VersionType::ExternalGte, 8, Some(4)),
        versioned(VersionType::ExternalGte, 8, Some(5)),
    ];
    let f = fake(Answer::Outcomes(vec![ok(true), ok(true)]));
    let results = routes(fleet(), &f, "n1").forward("n2", &info(), 2, &planned(&mixed, &ids));
    assert!(
        results
            .iter()
            .all(|r| matches!(r, ItemResult::Failed { status: 500, .. }))
    );
    assert!(f.seen.lock().expect("lock").is_empty());
}
