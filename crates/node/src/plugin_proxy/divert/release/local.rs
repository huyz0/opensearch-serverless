//! This cluster's side of a release ([`Local`]): the stock base read
//! through a [`StockSource`], the catalog through the node's
//! [`IndexService`], every buffer reserved from the request-body pool.

use oss_coordinator::indices::create::CreateRequest;
use oss_mem::MemoryBudget;
use oss_meta::{CopyBuffers, CreateCheck, ReleaseCopy, RestoreError};
use oss_rest::RestError;

use super::ports::Local;
use super::source::StockSource;
use crate::doc_route::scratch::{Detached, Scratch};
use crate::index_delete::DeleteService;
use crate::index_route::IndexService;
use crate::index_route::Released;
use crate::settings_route::SettingsService;

/// Each of a copy's two buffers: a ranged read and a write.
const COPY_BYTES: usize = 1 << 20;
/// The register buffer a copy reads a shard's manifest into.
const MANIFEST_BYTES: usize = 4 << 20;
/// The register buffer a look at a landed manifest reads into: a larger
/// manifest is there, which is all the look asks.
const LOOK_BYTES: usize = 4 << 10;

/// This cluster, releasing from `source`.
pub struct Here<'a> {
    /// The node's index service, holding the catalog.
    pub indices: &'a IndexService,
    /// The node's settings service, lifting the release's block.
    pub settings: &'a SettingsService,
    /// The node's delete service.
    pub deletes: &'a DeleteService,
    /// The stock base the release reads, checked when opened.
    pub source: &'a StockSource,
    /// The pool every buffer is reserved from.
    pub budget: &'a MemoryBudget,
}

/// A refusal's reason as the release records it.
fn said(e: &RestError) -> String {
    match e.as_exception() {
        // ALLOC: error path; one message.
        Some(exception) => format!("{}: {}", exception.kind(), exception.reason()),
        None => format!("refused with status {}", e.status()),
    }
}

impl Here<'_> {
    /// The copier, refusing a base other than the one opened: a release
    /// recorded with another base is not read from this one.
    fn copier(&self, stock_base: &str) -> Result<ReleaseCopy, String> {
        if stock_base != self.source.base() {
            // ALLOC: error path; one message.
            return Err(format!(
                "the release reads the stock base [{stock_base}], but serverless.stock.base is [{}]",
                self.source.base()
            ));
        }
        self.source.copier()
    }
}

impl Local for Here<'_> {
    fn record(&self, stock_base: &str, id: Option<&str>) -> Result<Vec<(String, String)>, String> {
        self.copier(stock_base)?;
        self.source.record(id)
    }

    fn holds(&self, name: &str) -> Result<Option<String>, String> {
        let mut scratch = Detached::new(self.budget.clone());
        self.indices
            .held_uuid(&mut scratch, name)
            .map_err(|e| said(&e))
    }

    fn create(
        &self,
        name: &str,
        request: CreateRequest,
        uuid: &str,
        check: &dyn CreateCheck,
        dry: bool,
    ) -> Result<(), String> {
        let mut scratch = Detached::new(self.budget.clone());
        self.indices
            .create_released(
                &mut scratch,
                name,
                request,
                &Released {
                    uuid,
                    check,
                    dry,
                    following: None,
                    arriving: false,
                },
            )
            .map_err(|e| said(&e))
    }

    fn copy(
        &self,
        stock_base: &str,
        at: (&str, &str, u32),
        cancel: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let copier = self.copier(stock_base)?;
        let mut scratch = Detached::new(self.budget.clone());
        // The copy also reads the source commit twice a pass beside the
        // manifest buffer.
        scratch
            .reserve(
                MANIFEST_BYTES
                    .saturating_mul(3)
                    .saturating_add(COPY_BYTES.saturating_mul(2)),
            )
            .map_err(|e| said(&e))?;
        // ALLOC: three buffers a shard copied, reserved above.
        let (mut manifest, mut read, mut write) = (
            vec![0u8; MANIFEST_BYTES],
            vec![0u8; COPY_BYTES],
            vec![0u8; COPY_BYTES],
        );
        let mut buffers = CopyBuffers {
            read: &mut read,
            write: &mut write,
        };
        match copier.copy_shard(at, &mut manifest, &mut buffers, cancel) {
            Ok(done) => Ok(done.landed),
            // A manifest already here is not trusted: it may be this
            // release's own landing whose renewal was lost, or a lapsed
            // runner's of an earlier, given-up release, naming files since
            // reclaimed. It is reclaimed and the shard copied again.
            Err(RestoreError::Conflict { .. }) => {
                copier.reclaim(at).map_err(|e| e.to_string())?;
                copier
                    .copy_shard(at, &mut manifest, &mut buffers, cancel)
                    .map(|done| done.landed)
                    .map_err(|e| e.to_string())
            }
            Err(e) => Err(e.to_string()),
        }
    }

    fn left_over(&self, name: &str, uuid: &str, shards: u32) -> Result<bool, String> {
        let copier = self.source.copier()?;
        // A small stack buffer: a larger manifest is there.
        let mut buf = [0u8; LOOK_BYTES];
        for shard in 0..shards {
            if copier
                .landed((name, uuid, shard), &mut buf)
                .map_err(|e| e.to_string())?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn reclaim(&self, at: (&str, &str, u32)) -> Result<(), String> {
        self.source.copier()?.reclaim(at).map_err(|e| e.to_string())
    }

    fn lift(&self, name: &str, uuid: &str) -> Result<bool, String> {
        let mut scratch = Detached::new(self.budget.clone());
        scratch
            .reserve(self.settings.lift_bytes())
            .map_err(|e| said(&e))?;
        self.settings.lift_write_block_of(name, uuid)
    }

    fn remove(&self, name: &str, uuid: &str) -> Result<bool, String> {
        let mut scratch = Detached::new(self.budget.clone());
        scratch
            .reserve(self.deletes.remove_bytes())
            .map_err(|e| said(&e))?;
        // A lifted block means a release got past Java's delete: the copy
        // here may be the only one.
        let blocked = self.settings.index_setting(name, "index.blocks.write");
        if blocked.ok().flatten().as_deref() != Some("true") {
            return Ok(false);
        }
        self.deletes.remove(name, uuid).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
