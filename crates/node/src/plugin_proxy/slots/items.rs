//! The names a request's items give (bulk actions, multi get docs, multi
//! search headers, multi term vectors docs), placed one by one: an item
//! naming an index or alias another serverless cluster holds is refused
//! on its own, and the rest of the request is served. Writes to an index
//! this node still holds are refused too when the map places its name
//! elsewhere, so a name never takes writes in two clusters.

use std::sync::Arc;

use oss_rest::{Exception, ItemPlace};

use crate::settings::clusters_live::{LiveClusters, elsewhere, is_local};

/// The slot map's placement of item names.
#[derive(Debug)]
pub(super) struct SlotItems {
    live: Arc<LiveClusters>,
}

impl SlotItems {
    /// The placement of the map `live` follows.
    pub(super) fn new(live: Arc<LiveClusters>) -> Self {
        Self { live }
    }
}

impl ItemPlace for SlotItems {
    /// Without a map, or while the map does not read, every name is served
    /// here, as an unmarked request's path is.
    fn place(&self, name: &str) -> Result<(), (u16, Exception)> {
        if is_local(name) {
            return Ok(());
        }
        let Some(Ok(mapped)) = self.live.routing() else {
            return Ok(());
        };
        if mapped.map().place_name(name).owner == mapped.this() {
            return Ok(());
        }
        Err((
            400,
            Exception::new("illegal_argument_exception", elsewhere(name)),
        ))
    }
}
