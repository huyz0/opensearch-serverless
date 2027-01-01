//! The source's retire of a copy a slot move sealed and ended at another
//! cluster (`docs/specs/serverless-clusters` AC-37, AC-40).

use std::time::Duration;

use oss_meta::MetaError;

use super::DeleteService;

impl DeleteService {
    /// Retires `index`, sealed for a move that ended at another cluster:
    /// the one delete its seal lets pass, asked no change check and no
    /// metadata block. `None` when there is no such index or a change to it
    /// won, else how many aliases still name it. The caller decides the
    /// move ended and reserves [`DeleteService::remove_bytes`]. With
    /// `move_id`, the seal must name that move too. Published as
    /// `index.deleted` by `principal`.
    ///
    /// # Errors
    ///
    /// 409 when the index is not sealed, or not by `move_id`; [`MetaError`]
    /// from any step.
    pub fn retire(
        &self,
        index: &str,
        move_id: Option<&str>,
        principal: &str,
    ) -> Result<Option<usize>, MetaError> {
        let now = || self.now();
        let pause = |d: Duration| std::thread::sleep(d);
        let mut lifecycle = self.lifecycle((&now, &pause), &self.pins, None);
        let removed = |id: &str, shards| self.deleted(index, id, shards);
        let retired = match move_id {
            None => lifecycle.retire_index_with(index, None, self.now(), removed)?,
            Some(id) => lifecycle.retire_sealed_by(index, id, self.now(), removed)?,
        };
        let Some(done) = retired else {
            return Ok(None);
        };
        self.leave_bucket(&done);
        if let Some(bus) = &self.events {
            bus.publish(
                "index.deleted",
                principal,
                index,
                u64::try_from(self.now()).unwrap_or(0),
            );
        }
        Ok(Some(done.aliases_left))
    }
}
