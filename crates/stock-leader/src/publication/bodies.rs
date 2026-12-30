//! The bytes a publication sends: each form written once per round and
//! shared by every node that gets it (`PublicationContext`'s
//! `serializedStates` and `serializedDiffs`, for the one wire version a
//! stock cluster runs).

use std::sync::Arc;

use oss_stock_cluster_state::{ClusterState, ClusterStateDiff, StateError, WireCtx};
use oss_stock_coordination::wire::write_state_payload;
use oss_transport::stream::{Output, TaskId};

use super::Form;

/// The request bodies of one round, made on first use.
pub struct Bodies {
    limit: usize,
    full: Option<Arc<[u8]>>,
    diff: Option<Arc<[u8]>>,
}

impl Bodies {
    /// No body yet; none may pass `limit` bytes, before or after deflating.
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            full: None,
            diff: None,
        }
    }

    /// The `publish_state` request body of `form`: no parent task, then
    /// the deflated payload, led by the whole-state flag (`serializeFullClusterState`,
    /// `serializeDiffClusterState`). The diff is the one that makes
    /// `state` of `previous`.
    ///
    /// # Errors
    ///
    /// A custom the registry cannot diff or write, or a body past the
    /// limit.
    pub fn body(
        &mut self,
        form: Form,
        state: &ClusterState,
        previous: &ClusterState,
        ctx: &WireCtx<'_>,
    ) -> Result<Arc<[u8]>, StateError> {
        let limit = self.limit;
        let slot = match form {
            Form::Full => &mut self.full,
            Form::Diff => &mut self.diff,
        };
        if let Some(body) = slot {
            return Ok(Arc::clone(body));
        }
        let body = match form {
            Form::Full => encode(limit, true, |out| state.write(out, ctx))?,
            Form::Diff => {
                let diff = ClusterStateDiff::between(previous, state, ctx)?;
                encode(limit, false, |out| diff.write(out, ctx))?
            }
        };
        Ok(Arc::clone(slot.insert(body)))
    }
}

/// The `join/validate_compressed` request body: the state alone,
/// deflated, made once per state and shared by every node that joins
/// while it is the manager's (`SerializedClusterStateCache`, for the one
/// wire version a stock cluster runs).
pub struct ValidationBody {
    limit: usize,
    made: Option<(i64, String, Arc<[u8]>)>,
}

impl ValidationBody {
    /// No body yet; none may pass `limit` bytes, before or after deflating.
    pub fn new(limit: usize) -> Self {
        Self { limit, made: None }
    }

    /// The body for `state`: the one already made if `state` has its
    /// version and UUID, else a new one in its place.
    ///
    /// # Errors
    ///
    /// A custom the registry cannot write, or a body past the limit.
    pub fn body(
        &mut self,
        state: &ClusterState,
        ctx: &WireCtx<'_>,
    ) -> Result<Arc<[u8]>, StateError> {
        if let Some((version, uuid, body)) = &self.made
            && *version == state.version
            && *uuid == state.state_uuid
        {
            return Ok(Arc::clone(body));
        }
        self.made = None;
        // ALLOC: the plain state, bounded by the limit.
        let mut plain = Vec::new();
        state.write(&mut Output::new(&mut plain, self.limit), ctx)?;
        // ALLOC: the request body, bounded by the limit.
        let mut body = Vec::new();
        write_state_payload(
            &mut Output::new(&mut body, self.limit),
            &TaskId::EMPTY,
            &plain,
        )?;
        let body: Arc<[u8]> = Arc::from(body);
        // ALLOC: the state's UUID, kept with the one body.
        self.made = Some((state.version, state.state_uuid.clone(), Arc::clone(&body)));
        Ok(body)
    }
}

/// The flag and what `write` writes, deflated into a request body; the
/// plain bytes go before the body is returned.
fn encode(
    limit: usize,
    full: bool,
    write: impl FnOnce(&mut Output<'_>) -> Result<(), StateError>,
) -> Result<Arc<[u8]>, StateError> {
    // ALLOC: the plain payload, bounded by `limit`.
    let mut payload = Vec::new();
    let mut out = Output::new(&mut payload, limit);
    out.bool(full)?;
    write(&mut out)?;
    // ALLOC: the request body, bounded by `limit`.
    let mut body = Vec::new();
    write_state_payload(&mut Output::new(&mut body, limit), &TaskId::EMPTY, &payload)?;
    Ok(Arc::from(body))
}
