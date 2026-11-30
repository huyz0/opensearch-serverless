//! Loads the trained models a shard's mapping names before its segments
//! open: the engine reads a model-mapped field through its registry, and
//! the node's cache is what fills it.

use std::sync::{Arc, RwLock, Weak};

use crate::mapping::Mapping;

/// What makes a model resident for this node's searches.
pub trait ModelLoader: Send + Sync {
    /// Makes model `id` resident and registered with the engine.
    ///
    /// # Errors
    ///
    /// The reason the model cannot be held: not stored, not `created`, or
    /// larger than the pool.
    fn load(&self, id: &str) -> Result<(), String>;
}

// ALLOC: one entry a node in the process, one in production.
static LOADERS: RwLock<Vec<Weak<dyn ModelLoader>>> = RwLock::new(Vec::new());

/// Installs a node's loader. It is held weakly: it serves until the node
/// that owns it is dropped. A process holds one node, but a test process
/// holds several, each over its own store, and a model is loaded by whichever
/// of them stores it.
pub fn install(loader: &Arc<dyn ModelLoader>) {
    if let Ok(mut loaders) = LOADERS.write() {
        loaders.retain(|l| l.strong_count() > 0);
        loaders.push(Arc::downgrade(loader));
    }
}

fn installed() -> Vec<Arc<dyn ModelLoader>> {
    // ALLOC: one handle a node in the process.
    LOADERS
        .read()
        .map(|l| l.iter().filter_map(Weak::upgrade).collect())
        .unwrap_or_default()
}

/// Loads each model `mapping` names; nothing to do for a mapping with none
/// or a node with no loader.
///
/// # Errors
///
/// The first loader's reason for the first model no loader can hold.
pub fn ensure(mapping: &Mapping) -> Result<(), String> {
    let mut ids = mapping.model_ids().peekable();
    if ids.peek().is_none() {
        return Ok(());
    }
    let loaders = installed();
    if loaders.is_empty() {
        return Ok(());
    }
    ids.try_for_each(|id| {
        let mut first = None;
        for loader in &loaders {
            match loader.load(id) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        Err(first.unwrap_or_default())
    })
}
