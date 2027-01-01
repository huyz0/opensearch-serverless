//! `indices:admin/settings/update`: a node asks the elected cluster
//! manager to change the settings of named indices, as `PUT
//! <index>/_settings` does through a Java node.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/settings/put/UpdateSettingsRequest.java`
//! at 3.10.0 and its parents `AcknowledgedRequest` and
//! `ClusterManagerNodeRequest`: the parent task, the manager timeout, the
//! acknowledgement timeout, the indices (a null array written empty), the
//! indices options, the settings and `preserveExisting`. The answer is
//! `AcknowledgedResponse`, one boolean. Settings are written as Java's
//! `Settings.writeSettingsToStream`: a count, then each key and its value
//! as a generic value; only string values are written or read here.

use oss_transport::stream::{Input, Output, TaskId};

pub mod get;

use crate::Error;
use crate::common::TimeValue;
use crate::search::context::IndicesOptions;

/// The action names.
pub mod actions {
    /// `UpdateSettingsAction.NAME`.
    pub const UPDATE: &str = "indices:admin/settings/update";
    /// `GetSettingsAction.NAME`.
    pub const GET: &str = "indices:monitor/settings/get";
}

/// The generic value type of a string (`StreamOutput.writeGenericValue`).
const GENERIC_STRING: u8 = 0;

/// The most settings read in one request.
pub const MAX_SETTINGS: usize = 1024;

/// `indices:admin/settings/update`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateSettingsRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager.
    pub cluster_manager_timeout: TimeValue,
    /// How long the manager waits for the nodes to acknowledge.
    pub timeout: TimeValue,
    /// The indices, by name or expression.
    pub indices: Vec<String>,
    /// How the names resolve.
    pub options: IndicesOptions,
    /// The settings, flat keys and string values, in the order written.
    pub settings: Vec<(String, String)>,
    /// Whether settings already set are kept.
    pub preserve_existing: bool,
}

impl UpdateSettingsRequest {
    const WHAT: &'static str = "an update settings request";

    /// The 30 s both timeouts default to (`TimeValue.timeValueSeconds(30)`).
    pub const DEFAULT_TIMEOUT: TimeValue = TimeValue {
        duration: 30,
        unit: 3,
    };

    /// The request's default indices options,
    /// `IndicesOptions.fromOptions(false, false, true, true)`: no option,
    /// wildcards expand to open and closed indices.
    pub const DEFAULT_OPTIONS: IndicesOptions = IndicesOptions {
        options: 0,
        expand_wildcards: 0b11,
    };

    /// A request setting `settings` on `indices`, with the defaults a
    /// `PUT <index>/_settings` gets.
    pub fn new(indices: Vec<String>, settings: Vec<(String, String)>) -> Self {
        Self {
            parent: TaskId::EMPTY,
            cluster_manager_timeout: Self::DEFAULT_TIMEOUT,
            timeout: Self::DEFAULT_TIMEOUT,
            indices,
            options: Self::DEFAULT_OPTIONS,
            settings,
            preserve_existing: false,
        }
    }

    /// `UpdateSettingsRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; a setting value that is not a string, more than
    /// the bound of settings, or bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let timeout = TimeValue::read(input)?;
        let indices = input.string_array(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        // A setting takes at least a key length, a value type and a value length.
        let count = input.count(3, Self::WHAT)?;
        if count > MAX_SETTINGS {
            return Err(Error::malformed(Self::WHAT, "more settings than the bound"));
        }
        // ALLOC: at most MAX_SETTINGS settings, read from a bounded frame.
        let mut settings = Vec::with_capacity(count);
        for _ in 0..count {
            let key = input.string(Self::WHAT)?;
            let kind = input.byte(Self::WHAT)?;
            if kind != GENERIC_STRING {
                return Err(Error::unsupported(
                    Self::WHAT,
                    format!("setting value type {kind}"),
                ));
            }
            settings.push((key, input.string(Self::WHAT)?));
        }
        let preserve_existing = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            timeout,
            indices,
            options,
            settings,
            preserve_existing,
        })
    }

    /// `UpdateSettingsRequest.writeTo`.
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
        out.count(self.settings.len())?;
        for (key, value) in &self.settings {
            out.string(key)?;
            out.byte(GENERIC_STRING)?;
            out.string(value)?;
        }
        out.bool(self.preserve_existing)?;
        Ok(())
    }
}

/// `AcknowledgedResponse(StreamInput)`: whether every node acknowledged
/// the change within the timeout (the change is made either way).
///
/// # Errors
///
/// As the stream reads; bytes left over.
pub fn read_acknowledged(input: &mut Input<'_>) -> Result<bool, Error> {
    let acknowledged = input.bool("an acknowledged response")?;
    input.finish("an acknowledged response")?;
    Ok(acknowledged)
}
