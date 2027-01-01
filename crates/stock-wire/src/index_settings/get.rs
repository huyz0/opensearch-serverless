//! `indices:monitor/settings/get`: a node asks the elected cluster manager
//! for the settings of named indices, as `GET <index>/_settings` and
//! `_cat/indices` do through a Java node without `local=true`.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/settings/get/GetSettingsRequest.java`
//! and `GetSettingsResponse.java` at 3.10.0. The answer is two maps from
//! index name to `Settings`, the settings and the defaults; a writer of
//! settings is passed in, as this crate does not own their type.

use oss_transport::stream::{Input, Output, TaskId};

use crate::Error;
use crate::common::TimeValue;
use crate::search::context::IndicesOptions;

/// `indices:monitor/settings/get`'s request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GetSettingsRequest {
    /// The request's parent task.
    pub parent: TaskId,
    /// How long the request may wait for a manager.
    pub cluster_manager_timeout: TimeValue,
    /// Whether the receiving node answers from its own state.
    pub local: bool,
    /// The indices, by name or expression; none means all.
    pub indices: Vec<String>,
    /// How the names resolve.
    pub options: IndicesOptions,
    /// Setting name patterns the answer keeps; none keeps every setting.
    pub names: Vec<String>,
    /// Whether dates and versions are added in readable form.
    pub human_readable: bool,
    /// Whether the defaults of unset settings are answered too.
    pub include_defaults: bool,
}

impl GetSettingsRequest {
    const WHAT: &'static str = "a get settings request";

    /// `GetSettingsRequest(StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; bytes left over.
    pub fn read(input: &mut Input<'_>) -> Result<Self, Error> {
        let parent = TaskId::read(input)?;
        let cluster_manager_timeout = TimeValue::read(input)?;
        let local = input.bool(Self::WHAT)?;
        let indices = input.string_array(Self::WHAT)?;
        let options = IndicesOptions::read(input)?;
        let names = input.string_array(Self::WHAT)?;
        let human_readable = input.bool(Self::WHAT)?;
        let include_defaults = input.bool(Self::WHAT)?;
        input.finish(Self::WHAT)?;
        Ok(Self {
            parent,
            cluster_manager_timeout,
            local,
            indices,
            options,
            names,
            human_readable,
            include_defaults,
        })
    }

    /// `GetSettingsRequest.writeTo`.
    ///
    /// # Errors
    ///
    /// Past the writer's limit.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), Error> {
        self.parent.write(out)?;
        self.cluster_manager_timeout.write(out)?;
        out.bool(self.local)?;
        write_strings(out, &self.indices)?;
        self.options.write(out)?;
        write_strings(out, &self.names)?;
        out.bool(self.human_readable)?;
        out.bool(self.include_defaults)?;
        Ok(())
    }
}

fn write_strings(out: &mut Output<'_>, strings: &[String]) -> Result<(), Error> {
    out.count(strings.len())?;
    for s in strings {
        out.string(s)?;
    }
    Ok(())
}

/// `GetSettingsResponse.writeTo` with no defaults: each index's name, then
/// its settings as `settings` writes them (`Settings.writeSettingsToStream`).
///
/// # Errors
///
/// Past the writer's limit, or as `settings` fails.
pub fn write_response<S>(
    out: &mut Output<'_>,
    indices: &[(&str, S)],
    mut settings: impl FnMut(&S, &mut Output<'_>) -> Result<(), Error>,
) -> Result<(), Error> {
    out.count(indices.len())?;
    for (name, value) in indices {
        out.string(name)?;
        settings(value, out)?;
    }
    // The defaults: none.
    out.count(0)?;
    Ok(())
}
