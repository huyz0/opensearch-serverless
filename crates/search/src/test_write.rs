//! Writes for unit tests that build an overlay: an index or a deletion of
//! one document, numbered and versioned as the test says.

use oss_types::doc_write::DocWrite;

/// One write a test gives an overlay.
pub(crate) struct Write {
    id: &'static str,
    source: &'static str,
    deletion: bool,
    seq_no: i64,
    primary_term: i64,
    version: i64,
}

impl Write {
    /// Indexes `source` as document `id`.
    pub(crate) fn index(
        id: &'static str,
        source: &'static str,
        seq_no: i64,
        primary_term: i64,
        version: i64,
    ) -> Self {
        Self {
            id,
            source,
            deletion: false,
            seq_no,
            primary_term,
            version,
        }
    }

    /// Deletes document `id`.
    pub(crate) fn deletion(id: &'static str, seq_no: i64, primary_term: i64, version: i64) -> Self {
        Self {
            id,
            source: "",
            deletion: true,
            seq_no,
            primary_term,
            version,
        }
    }
}

impl DocWrite for Write {
    fn id(&self) -> &str {
        self.id
    }

    fn source(&self) -> &str {
        self.source
    }

    fn is_deletion(&self) -> bool {
        self.deletion
    }

    fn seq_no(&self) -> i64 {
        self.seq_no
    }

    fn primary_term(&self) -> i64 {
        self.primary_term
    }

    fn version(&self) -> i64 {
        self.version
    }
}
