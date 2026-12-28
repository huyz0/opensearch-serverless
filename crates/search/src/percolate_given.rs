//! The documents a `percolate` query gives, as the writes the in-memory
//! segment indexes.

use oss_types::doc_write::DocWrite;

/// A document given to `percolate`, indexed as a write numbered `seq_no`
/// in term 1 at version 1, its id its number.
pub(crate) struct Given<'a> {
    id: String,
    source: &'a str,
    seq_no: i64,
}

impl DocWrite for Given<'_> {
    fn id(&self) -> &str {
        &self.id
    }

    fn source(&self) -> &str {
        self.source
    }

    fn is_deletion(&self) -> bool {
        false
    }

    fn seq_no(&self) -> i64 {
        self.seq_no
    }

    fn primary_term(&self) -> i64 {
        1
    }

    fn version(&self) -> i64 {
        1
    }
}

/// The given documents as writes, numbered from 0.
pub(crate) fn records(documents: &[String]) -> Vec<Given<'_>> {
    documents
        .iter()
        .zip(0_i64..)
        // ALLOC: one id a given document, bounded by the request body.
        .map(|(doc, n)| Given {
            id: n.to_string(),
            source: doc.as_str(),
            seq_no: n,
        })
        // ALLOC: one record a given document, as above.
        .collect()
}
