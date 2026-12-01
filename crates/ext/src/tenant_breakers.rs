//! One breaker for each tenant of a plugin, for the failures a caller's input
//! can cause ([ADR 0080](../../../docs/adr/0080-one-plugin-system-three-tiers.md),
//! "Circuit breaker"), so one tenant's hostile input opens that tenant's
//! breaker and no other. The table holds at most [`MAX_TENANTS`] breakers; the
//! least recently used is dropped to admit another.

use std::collections::HashMap;

use crate::breaker::{Breaker, BreakerConfig, BreakerState, Decision, Outcome};

/// The most tenants whose breakers one plugin remembers.
pub const MAX_TENANTS: usize = 1024;

/// The per-tenant breakers of one plugin.
#[derive(Debug)]
pub(crate) struct TenantBreakers {
    config: BreakerConfig,
    seed: u64,
    tick: u64,
    // ALLOC: at most MAX_TENANTS entries, each a tenant id and one breaker.
    table: HashMap<String, (Breaker, u64)>,
}

impl TenantBreakers {
    pub(crate) fn new(config: BreakerConfig, seed: u64) -> Self {
        Self {
            config,
            seed,
            tick: 0,
            table: HashMap::new(),
        }
    }

    /// Runs `f` on the breaker of `tenant`, made closed if it is not remembered.
    fn with<R>(&mut self, tenant: &str, f: impl FnOnce(&mut Breaker) -> R) -> R {
        self.tick = self.tick.saturating_add(1);
        let tick = self.tick;
        if !self.table.contains_key(tenant) {
            if self.table.len() >= MAX_TENANTS
                && let Some(oldest) = self
                    .table
                    .iter()
                    .min_by_key(|(_, (_, used))| *used)
                    .map(|(k, _)| k.clone())
            {
                self.table.remove(&oldest);
            }
            let seed = self.seed
                ^ tenant.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
                    (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
                });
            self.table.insert(
                tenant.to_owned(), // ALLOC: one tenant id, bounded by MAX_TENANTS entries.
                (Breaker::new(self.config, seed), tick),
            );
        }
        match self.table.get_mut(tenant) {
            Some(entry) => {
                entry.1 = tick;
                f(&mut entry.0)
            }
            None => f(&mut Breaker::new(self.config, self.seed)),
        }
    }

    pub(crate) fn allow(&mut self, tenant: &str, now_ms: u64) -> Decision {
        self.with(tenant, |b| b.allow(now_ms))
    }

    pub(crate) fn record(
        &mut self,
        tenant: &str,
        decision: Decision,
        outcome: Outcome,
        now_ms: u64,
    ) {
        if decision == Decision::Reject {
            return;
        }
        self.with(tenant, |b| b.record(decision, outcome, now_ms));
    }

    /// Where `tenant`'s breaker is; closed for one not remembered.
    pub(crate) fn state(&self, tenant: &str) -> BreakerState {
        self.table
            .get(tenant)
            .map_or(BreakerState::Closed, |(b, _)| b.state())
    }

    pub(crate) fn len(&self) -> usize {
        self.table.len()
    }
}
