//! The target's reads and its call-off in a slot move
//! (`docs/specs/serverless-clusters` AC-34), on routes no slot divert
//! places, as the follow and land are:
//!
//! - `GET /_serverless/slot_moves/_follow?index=<name>`: the follow into
//!   `<name>` as `_status` answers it. `_status` names the index in its
//!   path, so a route node sends it to the cluster that owns the slot,
//!   the source, which follows nothing.
//! - `POST /_serverless/slot_moves/_drop?index=<name>`: while this
//!   cluster's map moves the name's slot to it, frozen or not, ends the
//!   follow into `<name>` as `_stop` does and deletes the copy, so a move
//!   called off leaves nothing on its target. Only the incarnation the
//!   move's follow made is deleted: a name with no such follow, or held by
//!   another incarnation, answers 404, nothing of this move's to drop, and
//!   is kept. A follow whose copy is gone already is ended all the same.
//!
//! Cost: the read, one GET of the record. A drop: the record's GET and a
//! descriptor read; unless the follow was stopped, the stop's (`_stop`'s
//! hand-over included, a record GET and a descriptor read more); and the
//! delete's.

use oss_rest::{JSON, Request, Response, RestError};

use super::moving::{named, not_arriving};
use super::{ReplicationService, refuse, status_body, unavailable};
use crate::writer::migrate::follow::{self, State};

impl ReplicationService {
    /// `GET /_serverless/slot_moves/_follow`: one GET.
    pub(super) fn followed(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = named(req)?;
        let Some((record, _)) =
            follow::read(&*self.store, &self.base, &index).map_err(unavailable)?
        else {
            return resp.send(200, JSON, br#"{"status":"REPLICATION NOT IN PROGRESS"}"#);
        };
        resp.send(200, JSON, status_body(&record).as_bytes())
    }

    /// `POST /_serverless/slot_moves/_drop`.
    pub(super) fn drop_copy(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        self.enabled()?;
        let index = named(req)?;
        if self.live.arriving(&index).is_none() {
            return Err(not_arriving(&index));
        }
        let Some((record, _)) =
            follow::read(&*self.store, &self.base, &index).map_err(unavailable)?
        else {
            return Err(not_moved_here(&index));
        };
        // The move's follow follows the same name; any other follow into
        // the name is not this move's.
        if record.leader_index != index {
            return Err(not_moved_here(&index));
        }
        let held = self.indices.held_uuid(req.body(), &index)?;
        if held
            .as_deref()
            .is_some_and(|uuid| uuid != record.follower_uuid)
        {
            return Err(not_moved_here(&index));
        }
        // A follow whose copy is gone is ended too, so it stops reading
        // the source.
        if record.state != State::Stopped {
            self.end(req, &index)?;
        }
        if held.is_none() {
            return resp.send(200, JSON, br#"{"dropped":false}"#);
        }
        req.body().reserve(self.deletes.remove_bytes())?;
        let removed = self.deletes.remove(&index, &record.follower_uuid);
        req.body().release(self.deletes.remove_bytes());
        let removed = removed.map_err(unavailable)?;
        let body: &[u8] = if removed {
            br#"{"dropped":true}"#
        } else {
            br#"{"dropped":false}"#
        };
        resp.send(200, JSON, body)
    }
}

/// The refusal of a drop of `index`, which no follow of a move made here.
fn not_moved_here(index: &str) -> RestError {
    refuse(
        404,
        "resource_not_found_exception",
        // ALLOC: error path; one message.
        format!(
            "[{index}] here was not made by a move's follow; a drop deletes only the copy a move made"
        ),
    )
}
