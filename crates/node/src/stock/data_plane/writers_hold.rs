//! How the member's writers open a copy: the index the applied state
//! names, projected, and the head of a primary held, taken from a departed
//! member.

use oss_stock_cluster_state::ClusterState;
use oss_writer::bulk::IndexInfo;

use super::super::super::catalog::marker::Storage;
use super::super::super::catalog::view::Record;
use super::super::gate::{listed, lock, revoke_departed, shard_number};
use super::super::plan::Assigned;
use super::{HOLD_PAUSE, Writers};

impl Writers {
    /// The index `assigned` names, as the writer opens it: the state's
    /// views projected first. A record that could not be read is read
    /// again, once.
    pub(super) fn index(
        &self,
        state: &ClusterState,
        assigned: &Assigned,
    ) -> Result<IndexInfo, String> {
        let uuid = assigned.shard.index.uuid.as_str();
        let projecting = lock(&self.projecting);
        let applied = self.catalog.apply(state);
        for failure in &applied.failures {
            oss_obs::warn!("stock catalog refused an index", why = &failure.to_string());
        }
        let views = self.catalog.views();
        let Some(view) = views.by_uuid(uuid) else {
            return Err(format!(
                "index [{}] with uuid [{uuid}] is not a hybrid or ebs index the applied state holds",
                assigned.shard.index.name
            ));
        };
        if matches!(view.storage, Storage::Ebs) {
            // A promotion after a zone is lost runs degraded: the zones the
            // members span are checked at create, never at an open.
            if self.ebs.is_none() {
                return Err(super::super::zones::ebs_refusal(state));
            }
            if let Some(why) = super::super::zones::attribute_refusal(state) {
                return Err(why);
            }
        }
        let views = if matches!(view.record, Record::Failed { .. }) {
            self.catalog.refresh(uuid).map_err(|e| e.to_string())?;
            self.catalog.views()
        } else {
            views
        };
        let skipped = self.projection.apply(&views);
        drop(projecting);
        for skipped in skipped {
            if skipped.name == assigned.shard.index.name {
                return Err(skipped.why);
            }
        }
        let info = self
            .role
            .index_info(&assigned.shard.index.name)
            .ok_or_else(|| format!("index [{}] has no descriptor", assigned.shard.index.name))?;
        if info.uuid != uuid {
            return Err(format!(
                "index [{}] is described with uuid [{}], not [{uuid}]",
                info.name, info.uuid
            ));
        }
        Ok(info)
    }

    /// Holds `assigned`'s shard as its writer. A head another member
    /// holds is taken from a member the applied state no longer lists (its
    /// lease revoked first, so it can renew no more and a takeover replays
    /// its log); a listed holder is waited for a few seconds, as it closes
    /// the copy on this same state, unless its lease names a later process
    /// than the head, which the head store takes from at once.
    pub(super) fn hold(&self, state: &ClusterState, assigned: &Assigned) -> Result<(), String> {
        let info = self.index(state, assigned)?;
        let shard = shard_number(&assigned.shard)?;
        lock(&self.closing).remove(&(info.uuid.clone(), shard));
        // ALLOC: one entry a primary assigned here.
        lock(&self.primaries).insert((info.name.clone(), shard), info.uuid.clone());
        let held = self.hold_info(state, &info, shard);
        if held.is_err() {
            // Not held: a write or read of it must not take its head.
            lock(&self.primaries).remove(&(info.name.clone(), shard));
        }
        held
    }

    /// Holds shard `shard` of `info`, as [`Self::hold`] says.
    fn hold_info(&self, state: &ClusterState, info: &IndexInfo, shard: u32) -> Result<(), String> {
        let mut tries: u32 = 0;
        let mut revoked = false;
        loop {
            let refused = match self.role.hold(info, shard) {
                Ok(()) => return Ok(()),
                Err(refused) => refused,
            };
            tries = tries.saturating_add(1);
            let Some(holder) = refused.holder.as_deref() else {
                return Err(refused.reason);
            };
            if tries >= self.hold_tries {
                return Err(refused.reason);
            }
            if !revoked && !listed(state, holder) {
                if !revoke_departed(&self.membership, holder) {
                    return Err(format!(
                        "{}; its holder [{holder}] left the cluster and its lease could not be \
                         revoked",
                        refused.reason
                    ));
                }
                revoked = true;
                oss_obs::warn!(
                    "stock member revoked a departed holder's lease",
                    holder = holder,
                    index = info.name.as_str(),
                    shard = shard
                );
            }
            std::thread::sleep(HOLD_PAUSE);
        }
    }
}
