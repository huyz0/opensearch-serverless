//! `indices:admin/mapping/put` and `indices:admin/mapping/auto_put`: a
//! node asks the elected cluster manager to merge a mapping update into
//! named indices. A data node sends `auto_put` for the fields a document
//! added (`MappingUpdatedAction`), naming one concrete index; `PUT
//! <index>/_mapping` sends `put` with index expressions.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/mapping/put/PutMappingRequest.java`
//! at 3.10.0 and its parents `AcknowledgedRequest` and
//! `ClusterManagerNodeRequest`: the parent task, the manager timeout, the
//! acknowledgement timeout, the indices (a null array written empty), the
//! indices options, the mapping source, the optional concrete index, the
//! optional origin and `writeIndexOnly`. The answer is
//! `AcknowledgedResponse`, one boolean.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::TimeValue;
use crate::search::context::IndicesOptions;
use crate::shard::Index;

/// The action names.
pub mod actions {
    /// `PutMappingAction.NAME`.
    pub const PUT: &str = "indices:admin/mapping/put";
    /// `AutoPutMappingAction.NAME`.
    pub const AUTO_PUT: &str = "indices:admin/mapping/auto_put";
}

/// The request of both mapping actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutMappingRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager, and its task in the
    /// manager's queue.
    pub cluster_manager_timeout: TimeValue,
    /// How long the manager waits for the nodes to acknowledge.
    pub timeout: TimeValue,
    /// The indices, by name or expression; empty when `concrete_index` is
    /// set.
    pub indices: Vec<String>,
    /// How the names resolve.
    pub options: IndicesOptions,
    /// The mapping update, JSON.
    pub source: String,
    /// The one index an `auto_put` names.
    pub concrete_index: Option<Index>,
    /// Who made the request, when a plugin says.
    pub origin: Option<String>,
    /// Whether an alias resolves to its write index only.
    pub write_index_only: bool,
}

impl PutMappingRequest {
    const WHAT: &'static str = "a put mapping request";

    /// `PutMappingRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let timeout = TimeValue::read(input)?;
        let indices = input.string_array(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        let source = input.string(Self::WHAT)?;
        let concrete_index = if input.bool(Self::WHAT)? {
            Some(Index::read(input)?)
        } else {
            None
        };
        let origin = input.optional_string(Self::WHAT)?;
        let write_index_only = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            timeout,
            indices,
            options,
            source,
            concrete_index,
            origin,
            write_index_only,
        })
    }

    /// `PutMappingRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        self.timeout.write(out)?;
        out.count(self.indices.len())?;
        for index in &self.indices {
            out.string(index)?;
        }
        self.options.write(out)?;
        out.string(&self.source)?;
        out.bool(self.concrete_index.is_some())?;
        if let Some(index) = &self.concrete_index {
            index.write(out)?;
        }
        out.optional_string(self.origin.as_deref())?;
        out.bool(self.write_index_only)?;
        Ok(())
    }

    /// `PutMappingRequest.validate`: the message of its
    /// `ActionRequestValidationException` (`Validation Failed: 1: ...;`),
    /// or `None` when the request is valid. A null source cannot come over
    /// the wire, so only an empty one is reported.
    pub fn validation_failure(&self) -> Option<String> {
        let mut errors: Vec<String> = Vec::new();
        if self.source.is_empty() {
            errors.push("mapping source is empty".to_owned());
        }
        if let Some(index) = self
            .concrete_index
            .as_ref()
            .filter(|_| !self.indices.is_empty())
        {
            errors.push(format!(
                "either concrete index or unresolved indices can be set, concrete index: [[{}/{}]] and indices: [{}]",
                index.name,
                index.uuid,
                self.indices.join(", ")
            ));
        }
        if errors.is_empty() {
            return None;
        }
        let mut message = String::from("Validation Failed: ");
        for (n, error) in errors.iter().enumerate() {
            message.push_str(&format!("{}: {error};", n.saturating_add(1)));
        }
        Some(message)
    }
}

/// `AcknowledgedResponse.writeTo`: whether every node acknowledged the
/// change within the timeout.
///
/// # Errors
///
/// Past the writer's limit.
pub fn write_acknowledged(out: &mut Output<'_>, acknowledged: bool) -> Result<(), Error> {
    out.bool(acknowledged)?;
    Ok(())
}
