//! What a slot claim found.

/// What a claim found: whether this caller holds the slot, and the
/// register's generation to hint the next claim of the monitor with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Claim {
    /// Whether this caller holds the slot.
    pub won: bool,
    /// The generation after this claim, or as last read.
    pub generation: u64,
}
