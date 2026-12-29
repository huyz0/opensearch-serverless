//! The side of a takeover on the node that resumes the run: it opens the
//! source, resumes the run as `_resume` does, and writes `failed` a run it
//! cannot resume for good.

use oss_format::NodeLease;

use super::super::MigrationService;
use super::is_live;
use crate::writer::migrate::record::{self, Phase, Record};

impl MigrationService {
    /// Resumes migration `id`, whose node is gone, here: whether its run
    /// now runs here. A refusal for good is written in its record.
    ///
    /// # Errors
    ///
    /// Why it is worth asking again: the store or the settings not read,
    /// the running limit reached, a source shard the gone node's claim
    /// still holds, or a view of the members that still counts its node
    /// live.
    pub(in crate::index_assemble::migration_route) fn adopt(
        &self,
        id: &str,
    ) -> Result<bool, String> {
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        let Some((record, _)) = record::read(&*self.store, &self.base, id)? else {
            return Ok(false);
        };
        // A failed run is resumed only once its retry is due.
        let due = record
            .retry_at_millis
            .is_some_and(|at| at <= crate::writer::now_millis());
        if record.phase.is_final() && !due {
            return Ok(false);
        }
        // The source's shards are opened first: one the gone node's claim
        // still holds is asked for again once the claim lapses, rather than
        // failing the run it would be resumed into; one a live node writes
        // stays there, and the run cannot be resumed here.
        if let Some(source) = self.role.index_info(&record.source)
            && let Err((why, holder)) = self.role.migration_open_source(&source)
        {
            let elsewhere = holder.is_some_and(|h| {
                h != self.node
                    && record.node.as_deref() != Some(h.as_str())
                    && live.iter().any(|l| l.node_id == h)
            });
            if !elsewhere {
                return Err(why);
            }
            self.end_if_gone(&record, &live, (Phase::Failed, &not_resumed(&why)));
            return Ok(false);
        }
        let Err(refused) = self.resume_id(id, true) else {
            return Ok(true);
        };
        let why = refused.as_exception().map_or_else(
            // ALLOC: error path; one message.
            || format!("refused with status {}", refused.status()),
            |e| e.reason().to_owned(),
        );
        match refused.status() {
            400 | 404 => {
                self.end_if_gone(&record, &live, (Phase::Failed, &not_resumed(&why)));
                Ok(false)
            }
            // Settled only when the record ended or is a run of this
            // process's; a view that still counts the gone node live is
            // asked again.
            409 => match record::read(&*self.store, &self.base, id)? {
                Some((fresh, _))
                    if !fresh.phase.is_final()
                        && !(fresh.node.as_deref() == Some(self.node.as_str())
                            && fresh.ephemeral.as_deref() == Some(self.ephemeral.as_str())) =>
                {
                    Err(why)
                }
                _ => Ok(false),
            },
            _ => Err(why),
        }
    }

    /// Ends `judged`'s run at `phase` for `why`, if its record is still that
    /// run's and its process is not in `live`: a resume claimed meanwhile
    /// on another node is left alone.
    pub(in crate::index_assemble::migration_route) fn end_if_gone(
        &self,
        judged: &Record,
        live: &[NodeLease],
        (phase, why): (Phase, &str),
    ) {
        let Ok(Some((record, at))) = record::read(&*self.store, &self.base, &judged.id) else {
            return;
        };
        let same = record.started_millis == judged.started_millis
            && record.node == judged.node
            && record.ephemeral == judged.ephemeral
            && record.seal == judged.seal;
        let running = match (&record.node, &record.ephemeral) {
            (Some(node), Some(ephemeral)) if node == &self.node && ephemeral == &self.ephemeral => {
                self.running().contains_key(&record.id)
            }
            (Some(node), Some(ephemeral)) => is_live(live, node, ephemeral),
            _ => false,
        };
        let waiting = record.retry_at_millis.is_some();
        if (record.phase.is_final() && !waiting) || !same || running {
            return;
        }
        let Ok(count) = self.bucket_count() else {
            return;
        };
        super::super::ended::end(&*self.store, (&self.base, count), record, at, (phase, why));
    }
}

/// Why a run whose node is gone was written `failed`.
fn not_resumed(why: &str) -> String {
    // ALLOC: error path; one message.
    format!("its node is gone and it could not be resumed: {why}")
}
