//! Where a release reads the stock cluster's index from: the members' base
//! in this cluster's object store (the same bucket), checked to hold a
//! stock cluster's formation record before anything is read from it.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::Setting;
use oss_meta::ReleaseCopy;

/// The cluster config register read to check the stock base: as much as a
/// stock member reads it into.
pub(super) const CONFIG_BYTES: usize = 6 * oss_format::MAX_CLUSTER_SETTINGS_BYTES;

/// The stock members' base, checked.
pub struct StockSource {
    store: Arc<dyn BlobStore>,
    stock_base: String,
    own_base: String,
}

impl StockSource {
    /// The stock members' base `stock_base` in `store`, beside this
    /// cluster's `own_base`: one read of the register under `stock_base`,
    /// whose formation record must be a stock cluster's. This tells the
    /// kind of cluster, not which one: a base left by another or a dropped
    /// stock cluster passes, and the release refuses an index whose shards
    /// Java shows holding documents but this base never published. Bases
    /// may not overlap, so this cluster needs a base of its own.
    ///
    /// # Errors
    ///
    /// Overlapping bases, the register unreadable, or a record that is
    /// missing or not a stock cluster's.
    pub fn open(
        store: Arc<dyn BlobStore>,
        own_base: &str,
        stock_base: &str,
    ) -> Result<Self, String> {
        ReleaseCopy::new(Arc::clone(&store), stock_base, own_base).map_err(|e| e.to_string())?;
        let config = crate::meta_registers::MetaRegisters::stock_cluster_config(
            Arc::clone(&store),
            stock_base,
        )
        .map_err(|e| e.to_string())?;
        // ALLOC: one register read, CONFIG_BYTES, once a release; the route reserves it.
        let mut buf = vec![0_u8; CONFIG_BYTES];
        let read = config
            .read(&mut buf)
            .map_err(|e| format!("the stock base [{stock_base}]: {e}"))?;
        let formed = match read.settings.get(crate::settings::formed::FORMED) {
            Some(Setting::Value(record)) => record.as_str(),
            _ => "",
        };
        if !crate::boot::formation::stock_record(formed) {
            return Err(format!(
                "[{stock_base}] holds no stock cluster: its formation record is [{formed}]"
            ));
        }
        Ok(Self {
            store,
            stock_base: stock_base.to_owned(),
            own_base: own_base.to_owned(),
        })
    }

    /// The `index.serverless.*` settings record `id`, empty when `id` is
    /// `None` (an index created with none): one read.
    ///
    /// # Errors
    ///
    /// A named record that is missing, unreadable, or not an object of text
    /// values (read as a stock member reads it).
    pub fn record(&self, id: Option<&str>) -> Result<Vec<(String, String)>, String> {
        let Some(id) = id else {
            return Ok(Vec::new());
        };
        let body = oss_meta::read_stock_record(self.store.as_ref(), &self.stock_base, id)?
            .ok_or_else(|| format!("the settings record [{id}] is missing"))?;
        oss_meta::parse_stock_record(&body).map_err(|e| format!("the settings record [{id}]: {e}"))
    }

    /// The stock base this source reads.
    pub fn base(&self) -> &str {
        &self.stock_base
    }

    /// The copier of shards from the stock base to this cluster's.
    ///
    /// # Errors
    ///
    /// None the open did not already refuse; the copier's own refusal.
    pub fn copier(&self) -> Result<ReleaseCopy, String> {
        ReleaseCopy::new(Arc::clone(&self.store), &self.stock_base, &self.own_base)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
#[path = "source_tests.rs"]
mod tests;
