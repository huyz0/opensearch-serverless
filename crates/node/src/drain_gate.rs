//! Which ticks a node runs a fleet-wide job on.

use std::sync::Arc;

/// Decides, each tick, whether this node drains the queue: a fleet drains
/// with one node, so a drain that finds nothing is one LIST for the fleet and
/// not one for each node.
#[derive(Clone)]
pub struct DrainGate(Arc<dyn Fn() -> bool + Send + Sync>);

impl DrainGate {
    /// A gate that opens when `open` answers true.
    pub fn new(open: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(open))
    }

    /// Whether this tick drains.
    pub fn is_open(&self) -> bool {
        (self.0)()
    }
}

impl std::fmt::Debug for DrainGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DrainGate")
    }
}
