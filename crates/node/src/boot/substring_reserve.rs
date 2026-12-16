//! The node's budget behind the `wildcard` field's trigram index.

use oss_mem::MemoryBudget;

use super::{BootError, NodeConfig};

/// The node's memory budget, which the `wildcard` field's trigram index asks:
/// each block a query decompresses from the query pool, each gram map a flush
/// or merge builds from the write pool.
pub(super) fn node_budget(config: &NodeConfig) -> Result<MemoryBudget, BootError> {
    let budget = MemoryBudget::new(
        &config
            .budget()
            .map_err(|e| BootError::Config(e.to_string()))?,
    );
    oss_doc::substring_reserve::install(
        pool_reserve(budget.clone(), oss_mem::Pool::QueryExecution),
        pool_reserve(budget.clone(), oss_mem::Pool::WriteBuffers),
    );
    Ok(budget)
}

/// A reserve taking `bytes` from `pool`, held until dropped; refused when the
/// pool cannot give them.
fn pool_reserve(
    budget: MemoryBudget,
    pool: oss_mem::Pool,
) -> impl Fn(u64) -> Option<oss_doc::substring_reserve::Held> {
    move |bytes| {
        let held = budget
            .try_reserve(pool, usize::try_from(bytes).ok()?)
            .ok()?;
        Some(Box::new(held) as oss_doc::substring_reserve::Held)
    }
}

#[cfg(test)]
mod tests {
    use super::pool_reserve;
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};

    #[test]
    fn a_pool_reserve_holds_bytes_until_dropped_and_refuses_past_the_pool() {
        let config = BudgetConfig::new(1000)
            .with_pool(Pool::QueryExecution, 100)
            .expect("pool");
        let budget = MemoryBudget::new(&config);
        let reserve = pool_reserve(budget.clone(), Pool::QueryExecution);
        let held = reserve(60).expect("fits");
        assert_eq!(budget.in_use(Pool::QueryExecution), 60);
        assert!(reserve(60).is_none(), "past the pool");
        drop(held);
        assert_eq!(budget.in_use(Pool::QueryExecution), 0);
        assert!(reserve(u64::MAX).is_none());
    }
}
