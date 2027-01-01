//! `indices:admin/delete`: a node asks the elected cluster manager to
//! delete indices, as `DELETE <index>` does through a Java node.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/delete/DeleteIndexRequest.java`
//! at 3.10.0 and its parents `AcknowledgedRequest` and
//! `ClusterManagerNodeRequest`: the parent task, the manager timeout, the
//! acknowledgement timeout, the indices and the indices options. The
//! answer is `AcknowledgedResponse`, one boolean
//! ([`crate::index_settings::read_acknowledged`]).

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::{TimeValue, write_strings};
use crate::search::context::IndicesOptions;

/// `DeleteIndexAction.NAME`.
pub const ACTION: &str = "indices:admin/delete";

/// `indices:admin/delete`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteIndexRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager, and in its queue.
    pub cluster_manager_timeout: TimeValue,
    /// How long the manager waits for the nodes to acknowledge.
    pub timeout: TimeValue,
    /// The indices, by name or expression.
    pub indices: Vec<String>,
    /// How the names resolve.
    pub options: IndicesOptions,
}

impl DeleteIndexRequest {
    const WHAT: &'static str = "a delete index request";

    /// The 30 s both timeouts default to (`TimeValue.timeValueSeconds(30)`).
    pub const DEFAULT_TIMEOUT: TimeValue = TimeValue {
        duration: 30,
        unit: 3,
    };

    /// The request's default indices options,
    /// `IndicesOptions.fromOptions(false, true, true, true, false, false,
    /// true, false)`: aliases ignored, no indices allowed, an alias to
    /// several indices forbidden; wildcards expand to open and closed
    /// indices.
    pub const DEFAULT_OPTIONS: IndicesOptions = IndicesOptions {
        options: 0b1110,
        expand_wildcards: 0b11,
    };

    /// A request deleting `indices`, with the defaults a `DELETE <index>`
    /// gets.
    pub fn new(indices: Vec<String>) -> Self {
        Self {
            parent: TaskId::EMPTY,
            cluster_manager_timeout: Self::DEFAULT_TIMEOUT,
            timeout: Self::DEFAULT_TIMEOUT,
            indices,
            options: Self::DEFAULT_OPTIONS,
        }
    }

    /// `DeleteIndexRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads, or bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let timeout = TimeValue::read(input)?;
        let indices = input.string_array(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            timeout,
            indices,
            options,
        })
    }

    /// `DeleteIndexRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        self.timeout.write(out)?;
        write_strings(out, &self.indices)?;
        self.options.write(out)
    }
}
