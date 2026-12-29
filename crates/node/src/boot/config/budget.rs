//! The node's memory split into pools.

use oss_mem::{BudgetConfig, ConfigError as BudgetError, Pool};

use super::{NodeConfig, WRITE_BUFFER_PERCENT};

/// What the `extensions` and `training` pools take from the page cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolSizes {
    /// `OSS_EXTENSIONS_PERCENT`: the page cache's share the `extensions` pool takes; 0 reserves none.
    pub extensions_percent: usize,
    /// `serverless.knn.training_mb` (was `OSS_KNN_TRAINING_MB`): the bytes the `training` pool may hold, at most a quarter of the page cache; 0 reserves none.
    pub knn_training_bytes: usize,
    /// `serverless.knn.models_mb` (was `OSS_KNN_MODELS_MB`): the bytes the `knn_models` pool may hold for trained k-NN models, at most a quarter of what the page cache has left after training; 0 reserves none.
    pub knn_models_bytes: usize,
    /// `serverless.ml.models_percent` (was `OSS_ML_MODELS_PERCENT`): the page cache's share the `models` pool takes for local ML models; 0 reserves none.
    pub ml_models_percent: usize,
}

/// Reads each size in its range.
pub(super) fn read(
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<PoolSizes, String> {
    let to_usize = |v: u64| usize::try_from(v).unwrap_or(0);
    Ok(PoolSizes {
        extensions_percent: to_usize(bounded("OSS_EXTENSIONS_PERCENT", "0", 0, 20)?),
        knn_training_bytes: to_usize(bounded("OSS_KNN_TRAINING_MB", "256", 0, 65_536)?)
            .saturating_mul(1 << 20),
        knn_models_bytes: to_usize(bounded("OSS_KNN_MODELS_MB", "256", 0, 65_536)?)
            .saturating_mul(1 << 20),
        ml_models_percent: to_usize(bounded("OSS_ML_MODELS_PERCENT", "0", 0, 20)?),
    })
}

impl NodeConfig {
    /// The node's memory split into pools by fixed shares.
    ///
    /// # Errors
    ///
    /// [`BudgetError`] when the shares do not fit the total.
    pub fn budget(&self) -> Result<BudgetConfig, BudgetError> {
        self.split(&Shares::NODE)
    }

    /// The memory of a stock member, whose REST and transport run on
    /// budgets of their own: their pools here give a writer's open shards
    /// a share (ADR 0219), and the search pools keep theirs.
    ///
    /// # Errors
    ///
    /// [`BudgetError`] when the shares do not fit the total.
    pub fn member_budget(&self) -> Result<BudgetConfig, BudgetError> {
        self.split(&Shares::MEMBER)
    }

    /// The memory split by `shares`; the page cache's carve-outs come out of
    /// its share.
    fn split(&self, shares: &Shares) -> Result<BudgetConfig, BudgetError> {
        let share = |percent: usize| (self.memory_bytes / 100).saturating_mul(percent);
        let ext = if cfg!(feature = "extensions") {
            self.pool_sizes.extensions_percent
        } else {
            0
        };
        // The page cache, less what extensions take; training takes at most a quarter of that.
        let cache = share(20_usize.saturating_sub(ext));
        let models = share(self.pool_sizes.ml_models_percent).min(cache);
        let cache = cache.saturating_sub(models);
        let training = if self.knn {
            self.pool_sizes.knn_training_bytes.min(cache / 4)
        } else {
            0
        };
        let cache = cache.saturating_sub(training);
        let knn_models = if self.knn {
            self.pool_sizes.knn_models_bytes.min(cache / 4)
        } else {
            0
        };
        BudgetConfig::new(self.memory_bytes)
            .with_pool(Pool::RequestBodies, share(shares.request_bodies))?
            .with_pool(Pool::QueryExecution, share(super::QUERY_PERCENT))?
            .with_pool(Pool::WriteBuffers, share(WRITE_BUFFER_PERCENT))?
            .with_pool(Pool::PageCache, cache.saturating_sub(knn_models))?
            .with_pool(Pool::Training, training)?
            .with_pool(Pool::KnnModels, knn_models)?
            .with_pool(Pool::Models, models)?
            .with_pool(Pool::Extensions, share(ext))?
            .with_pool(Pool::Transport, share(shares.transport))?
            .with_pool(Pool::OpenIndexes, share(20))?
            .with_pool(Pool::WriterShards, share(shares.writer_shards))
    }
}

/// The percentages of a node's memory the pools that differ by node take.
struct Shares {
    request_bodies: usize,
    transport: usize,
    writer_shards: usize,
}

impl Shares {
    /// A serverless node: its writer counts its shards in `writer_shards`
    /// and reserves none (ADR 0219).
    const NODE: Shares = Shares {
        request_bodies: 20,
        transport: 10,
        writer_shards: 0,
    };

    /// A stock member (ADR 0219): request bodies and transport give the
    /// writer's open shards 15.
    const MEMBER: Shares = Shares {
        request_bodies: 10,
        transport: 5,
        writer_shards: 15,
    };
}
