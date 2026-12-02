//! The locks a shard's open takes.

use std::sync::Mutex;

/// The locks of opens: a stripe of 64 a shard maps to, so one shard opens
/// once while shards of different stripes open at once, and `admitting`,
/// held across a whole open when a shard cap is set so the cap is judged
/// against every open before it.
pub(in crate::writer) struct OpenLocks {
    stripes: [Mutex<()>; 64],
    pub(in crate::writer) admitting: Mutex<()>,
}

impl Default for OpenLocks {
    fn default() -> Self {
        Self {
            stripes: std::array::from_fn(|_| Mutex::new(())),
            admitting: Mutex::new(()),
        }
    }
}

impl OpenLocks {
    /// The lock of `shard` of the index `uuid`.
    pub(in crate::writer) fn stripe(&self, uuid: &str, shard: u32) -> &Mutex<()> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        uuid.hash(&mut hasher);
        shard.hash(&mut hasher);
        let at = hasher
            .finish()
            .checked_rem(self.stripes.len() as u64)
            .and_then(|at| usize::try_from(at).ok())
            .unwrap_or(0);
        &self.stripes[at]
    }
}
