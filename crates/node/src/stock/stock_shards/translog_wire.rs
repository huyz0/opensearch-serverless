//! A stock primary's translog operations as the wire carries them, to a
//! recovering copy or in a resync.

use oss_stock_engine::translog::Operation as LocalOp;
use oss_stock_wire::replication::{DeleteOp, IndexOp, NoOp, Operation};

/// An operation of the primary's translog as the wire carries it.
pub(super) fn wire(op: LocalOp) -> Operation {
    match op {
        LocalOp::Index(i) => Operation::Index(IndexOp {
            id: i.id,
            source: i.source,
            routing: i.routing,
            version: i.version,
            auto_generated_id_timestamp: i.auto_generated_id_timestamp,
            seq_no: i.seq_no,
            primary_term: i.primary_term,
        }),
        LocalOp::Delete(d) => Operation::Delete(DeleteOp {
            id: d.id,
            version: d.version,
            seq_no: d.seq_no,
            primary_term: d.primary_term,
            routing: d.routing,
        }),
        LocalOp::NoOp(n) => Operation::NoOp(NoOp {
            seq_no: n.seq_no,
            primary_term: n.primary_term,
            reason: n.reason,
        }),
    }
}
