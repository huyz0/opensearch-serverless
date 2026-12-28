//! A hit's sort value, as a shard answers it and the coordinator merges it.

/// One sort value of a hit.
#[derive(Clone, Debug, PartialEq)]
pub enum SortValue {
    /// A numeric field's value (or its missing value), or a document id.
    Long(i64),
    /// A keyword's term; `None` for a document without one.
    Term(Option<Vec<u8>>),
    /// An `ip` field's 16 bytes, ordered as a term and written as the
    /// address; `None` for a document without one.
    Ip(Option<Vec<u8>>),
    /// The score.
    Score(f32),
    /// A script's or a `double` field's number.
    Double(f64),
    /// A `float` field's number.
    Float(f32),
}
