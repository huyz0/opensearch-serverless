//! The migration sink over the node's bulk path: what the target applies
//! is counted, an older state the target already holds newer (409) is
//! counted as superseded, and any other refusal stops the migration.

use oss_node::writer::migrate::sink::{RoleSink, Sink};
use oss_writer::bulk::{IdGenerator, Kind as OpKind, Op};
use oss_writer::index::VersionType;

use super::migrate_guard::{A, B, op_in, role, tenant};

/// An index of `id` into `dst` at external version `version`, as a
/// migration writes it.
fn at_version(id: &str, version: i64, source: &str) -> Op {
    let mut op = op_in("dst", OpKind::Index, id, source);
    op.action.expect.version = version;
    op.action.expect.version_type = VersionType::ExternalGte;
    op
}

#[test]
fn applied_and_superseded_items_are_counted_and_the_newer_state_stays() {
    let role = role();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids);
    sink.write(&[at_version("d1", 5, A), at_version("d2", 1, A)])
        .expect("writes");
    assert_eq!(sink.written.applied, 2);
    // d1 at an older version than the target holds: superseded, kept.
    sink.write(&[at_version("d1", 3, B), at_version("d2", 2, B)])
        .expect("writes");
    assert_eq!(sink.written.applied, 3);
    assert_eq!(sink.written.superseded, 1);
    assert_eq!(sink.written.retries, 0);
    assert_eq!(tenant(&role, "dst", "d1").as_deref(), Some(A));
    assert_eq!(tenant(&role, "dst", "d2").as_deref(), Some(B));
}

#[test]
fn a_document_the_target_refuses_for_good_stops_the_write() {
    let role = role();
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut sink = RoleSink::new(&role, &mut ids).with_generation(4);
    sink.set_deadline(None);
    // Not JSON: the target refuses the document for good.
    let refused = sink
        .write(&[op_in("dst", OpKind::Index, "d1", "not json")])
        .expect_err("refused");
    assert!(refused.contains("400"), "{refused}");
    assert_eq!(sink.written.applied, 0);
}

/// A sink that keeps what it is given, with the trait's own deadline.
struct Kept(Vec<usize>);

impl Sink for Kept {
    fn write(&mut self, ops: &[Op]) -> Result<(), String> {
        self.0.push(ops.len());
        Ok(())
    }
}

#[test]
fn a_sink_with_no_deadline_of_its_own_ignores_one() {
    let mut kept = Kept(Vec::new());
    kept.set_deadline(Some(std::time::Instant::now()));
    kept.write(&[op_in("dst", OpKind::Index, "d1", A)])
        .expect("writes");
    assert_eq!(kept.0, [1]);
}
