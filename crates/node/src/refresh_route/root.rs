//! Plans a bounded refresh before contacting any shard owner.

use oss_format::IndexRecord;
use oss_mem::{MemoryBudget, Reservation};
use oss_meta::DescriptorStore;
use oss_rest::{Exception, Request, RestError};
use oss_writer::bulk::IndexInfo;

use crate::route_util::descriptor_reads::reserve;
use crate::route_util::index_catalog::{Catalog as IndexCatalog, Options, SelectionErrors};

pub(super) use crate::route_util::index_catalog::PARAMS;

const SHARDS: usize = 1_024;
const INVENTORY_BYTES: usize = 8 << 20;

pub(super) struct Catalog {
    descriptors: DescriptorStore,
    buffer_bytes: usize,
}

impl Catalog {
    pub(super) fn new(descriptors: DescriptorStore, buffer_bytes: usize) -> Self {
        Self {
            descriptors,
            buffer_bytes,
        }
    }

    pub(super) fn plan(&self, req: &mut Request<'_>) -> Result<Vec<ResolvedIndex>, RestError> {
        req.body().reserve(INVENTORY_BYTES)?;
        let options = Options::from_request(req)?;
        let errors = SelectionErrors {
            descriptors: "a refresh can inspect at most 256 descriptor keys",
            names: "a refresh can select at most 256 concrete indices",
            terms: "a refresh selection can contain at most 64 terms",
        };
        let plan = IndexCatalog::new(&self.descriptors, self.buffer_bytes, errors).select(
            req,
            &options,
            |_, record, budget| refresh_projection(record, budget),
        )?;
        let mut shards = 0usize;
        for index in &plan {
            let lanes = index.info.layout.as_ref().map_or_else(
                || usize::try_from(index.info.shards).unwrap_or(usize::MAX),
                |layout| layout.units().len(),
            );
            shards = shards.saturating_add(lanes);
            if shards > SHARDS {
                return Err(RestError::exception(
                    429,
                    Exception::new(
                        "circuit_breaking_exception",
                        "a refresh can contact at most 1024 shards",
                    ),
                ));
            }
        }
        Ok(plan)
    }
}

pub(super) struct ResolvedIndex {
    pub(super) info: IndexInfo,
    _held: Reservation,
}

fn refresh_projection(
    record: &IndexRecord<'_>,
    budget: &MemoryBudget,
) -> Result<Option<(ResolvedIndex, bool)>, RestError> {
    let scratch = record.settings.len().saturating_mul(64);
    let layout = record
        .unit_layout
        .map_or(0, |bytes| bytes.len())
        .saturating_mul(16);
    let retained = record
        .settings
        .len()
        .saturating_mul(2)
        .saturating_add(record.name.len())
        .saturating_add(record.uuid.len())
        .saturating_add(layout);
    let held = reserve(budget, retained)?;
    let _scratch = reserve(budget, scratch)?;
    Ok(crate::descriptor_routes::refresh_info(record)
        .map(|(info, hidden)| (ResolvedIndex { info, _held: held }, hidden)))
}
