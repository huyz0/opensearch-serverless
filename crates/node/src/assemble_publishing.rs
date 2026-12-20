//! The publish and janitor passes a node's configuration asks for.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_mem::MemoryBudget;
use oss_meta::PointInTimeStore;

use crate::assemble::Config;
use crate::clock::now_millis;
use crate::writer::{JanitorPass, JanitorTimer, PassLimits, Publishing, WriterRole};

impl Config {
    /// Publishing into `store` by this configuration's lazy policy, staging
    /// its routine commits when it names a checkpoint age.
    pub(crate) fn publishing(&self, store: Arc<dyn BlobStore>) -> Publishing {
        let made = Publishing::from_parts(
            self.registers.clone(),
            store,
            &self.base,
            &self.node_id,
            [
                self.publish_age_millis,
                self.publish_max_operations,
                self.publish_tick_millis,
            ],
            self.commit_checkpoint_millis,
        );
        let made = match self.node_packs {
            Some(packs) => made.with_packs(packs),
            None => made,
        };
        if self.copy_gates {
            made.expecting_copy_gates()
        } else {
            made
        }
    }

    /// Starts the janitor with this node's configured snapshot and PIT limits.
    pub(crate) fn janitor(
        &self,
        store: Arc<dyn BlobStore>,
        role: Arc<WriterRole>,
        pits: PointInTimeStore,
        budget: &MemoryBudget,
    ) -> JanitorTimer {
        let pass = Arc::new(
            JanitorPass::new(
                (self.registers.clone(), store),
                &self.base,
                role,
                pits,
                budget,
                PassLimits {
                    buffer_bytes: self.pit_buffer_bytes,
                    max_views: self.janitor_max_views,
                },
                Box::new(|| i64::try_from(now_millis()).unwrap_or(i64::MAX)),
            )
            .with_checkpoints(self.janitor_checkpoints),
        );
        pass.set_pin_reuse_millis(self.janitor_pin_reuse_millis);
        let sweep = self.sweep;
        JanitorTimer::spawn(pass, self.janitor_every, Box::new(move || sweep))
    }
}
