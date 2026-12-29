//! New allocation ids.
//!
//! Java draws them from `UUIDs.randomBase64UUID()`; a sans-IO crate has no
//! randomness, so the host hands them in.

/// A source of new, unique allocation ids.
pub trait AllocationIds {
    /// The next id: Java's are 22 URL-safe base64 characters of 16 random
    /// bytes, unique in the cluster.
    fn next_id(&mut self) -> String;
}

/// Ids `prefix0`, `prefix1`, ... in turn: for tests and replays.
#[derive(Debug, Clone)]
pub struct SequenceIds {
    prefix: String,
    next: u64,
}

impl SequenceIds {
    /// Ids starting at `prefix0`.
    pub fn new(prefix: &str) -> Self {
        Self {
            prefix: prefix.to_owned(),
            next: 0,
        }
    }
}

impl AllocationIds for SequenceIds {
    fn next_id(&mut self) -> String {
        let id = format!("{}{}", self.prefix, self.next);
        self.next = self.next.saturating_add(1);
        id
    }
}
