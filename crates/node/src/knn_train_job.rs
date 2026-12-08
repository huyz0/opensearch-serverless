//! A model's training run: the memory it needs reserved from the `training`
//! pool before the first read, a bounded sample drawn from every shard of the
//! training index, and the trainer over it ([ADR 0087] decision 5).
//!
//! [ADR 0087]: ../../../docs/adr/0087-knn-ivf-and-pq-search-from-a-shared-model.md

use oss_format::ModelSpace;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_reader::knn::sample::Reservoir;

use crate::knn_train_request::TrainRequest;
use crate::knn_trainer::{TrainSpec, train};

/// Faiss's points per centroid, which the pool may cut.
const FULL_PPC: usize = 256;
/// The least points per centroid a run is accepted at: below it Faiss only warns.
const MIN_PPC: usize = 39;
/// Clusters a product quantizer's codebook has.
const PQ_CLUSTERS: usize = 256;
/// Range buffers a sample read holds: 8 MiB times a parallelism of 4.
const RANGE_BUFFERS: usize = 4 * (8 << 20);
const SEED: u64 = 0x4b4e_4e5f_534d_504c;

/// Why a run produced no model.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum JobError {
    /// The `training` pool cannot hold the run; `needed` is what it asked for.
    Memory { needed: usize, message: String },
    /// A shape this node does not train.
    Unsupported(String),
    /// A run that failed, with the message the model's `error` carries.
    Failed(String),
}

/// The shards of the training index a run draws its sample from.
pub(crate) trait ShardVectors {
    /// The shards to sample, ascending: the live units of a shard mode.
    fn shards(&self) -> Vec<u32>;
    /// Offers shard `shard`'s live vectors to `reservoir`.
    fn sample(&self, shard: u32, reservoir: &mut Reservoir) -> Result<(), String>;
}

/// Bytes a run holds at once with a sample of `sample` vectors.
fn bound(sample: usize, d: usize, nlist: usize, pq: bool) -> usize {
    let floats = |n: usize| n.saturating_mul(d).saturating_mul(4);
    let mut total = floats(sample)
        .saturating_add(floats(nlist).saturating_mul(2))
        .saturating_add(nlist.saturating_mul(8))
        .saturating_add(sample.saturating_mul(4))
        .saturating_add(nlist.saturating_mul(PQ_CLUSTERS).saturating_mul(4))
        .saturating_add(RANGE_BUFFERS);
    if pq {
        total = total.saturating_add(floats(PQ_CLUSTERS));
    }
    total
}

/// The sample size and points per centroid a pool of `available` bytes
/// allows, or the bytes the least run needs.
fn plan(request: &TrainRequest, available: usize) -> Result<(usize, usize, usize), usize> {
    let d = request.dimension as usize;
    let nlist = request.nlist as usize;
    let pq = request.pq.is_some();
    let clusters = if pq { nlist.max(PQ_CLUSTERS) } else { nlist };
    let cap = usize::try_from(request.max_training_vectors).unwrap_or(usize::MAX);
    let mut ppc = FULL_PPC;
    loop {
        let sample = cap.min(ppc.saturating_mul(clusters));
        let needed = bound(sample, d, nlist, pq);
        if needed <= available {
            return Ok((sample, ppc, needed));
        }
        if ppc <= MIN_PPC {
            return Err(needed);
        }
        ppc = ppc.saturating_sub(16).max(MIN_PPC);
    }
}

/// A run whose memory is reserved: nothing has been read yet.
pub(crate) struct Reserved {
    _held: Reservation,
    sample: usize,
    spec: TrainSpec,
}

/// Checks `request` is trainable here and reserves the memory its run
/// holds from the `training` pool, before anything is read.
pub(crate) fn reserve(budget: &MemoryBudget, request: &TrainRequest) -> Result<Reserved, JobError> {
    let space = match request.space.as_str() {
        "l2" => ModelSpace::L2,
        "innerproduct" => ModelSpace::InnerProduct,
        other => {
            // ALLOC: error path; one message.
            return Err(JobError::Unsupported(format!(
                "space [{other}] is not trained by this node yet"
            )));
        }
    };
    let (sample, ppc, needed) = plan(request, budget.limit(Pool::Training)).map_err(|needed| {
        // ALLOC: error path; one message.
        JobError::Memory {
            needed,
            message: format!(
                "training needs at least {needed} bytes of the training pool, which holds {}; raise serverless.knn.training_mb or lower nlist",
                budget.limit(Pool::Training)
            ),
        }
    })?;
    let held = budget.try_reserve(Pool::Training, needed).map_err(|e| {
        // ALLOC: error path; one message.
        JobError::Memory {
            needed,
            message: format!(
                "training needs {needed} bytes of the training pool, of which {} are free",
                e.limit.saturating_sub(e.in_use)
            ),
        }
    })?;
    Ok(Reserved {
        _held: held,
        sample,
        spec: TrainSpec {
            dimension: request.dimension as usize,
            nlist: request.nlist as usize,
            space,
            pq_m: request.pq.map(|p| p.m as usize),
            points_per_centroid: ppc,
        },
    })
}

impl Reserved {
    /// Samples every shard of `source` and trains, returning the model blob;
    /// the reservation is released when this returns.
    pub(crate) fn execute(self, source: &dyn ShardVectors) -> Result<Vec<u8>, JobError> {
        let mut reservoir = Reservoir::new(self.spec.dimension, self.sample, SEED);
        for shard in source.shards() {
            source
                .sample(shard, &mut reservoir)
                .map_err(JobError::Failed)?;
        }
        train(&reservoir.into_sample(), &self.spec).map_err(|e| JobError::Failed(e.0))
    }
}

#[cfg(test)]
#[path = "knn_train_job_tests.rs"]
mod tests;
