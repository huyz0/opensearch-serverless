//! The `version` and `version_type` of a get: a realtime read of a document
//! whose version is not the one asked for is a 409, as the engine answers it
//! (`VersionType.isVersionConflictForReads`). A document that is not there is
//! not a conflict.

use oss_rest::{Exception, Meta, Request, RestError};
use oss_writer::bulk::IndexInfo;
use oss_writer::index::{Fetched, MATCH_ANY, VersionType};

use super::shard_of;

/// The version a get expects. Every `version_type` reads alike: the document's
/// version must be the one asked.
pub(crate) struct VersionAsk {
    version: i64,
}

impl VersionAsk {
    /// The request's `version` and `version_type`, validated as
    /// `GetRequest.validate` does.
    pub(crate) fn parse(req: &Request<'_>) -> Result<Self, RestError> {
        let version = match req.param("version") {
            None => MATCH_ANY,
            Some(text) => text.parse::<i64>().map_err(|_| {
                // ALLOC: error path; one message.
                RestError::illegal_argument(format!(
                    "Failed to parse long parameter [version] with value [{text}]"
                ))
            })?,
        };
        let kind = match req.param("version_type") {
            None => VersionType::Internal,
            Some(text) => VersionType::parse(&text).ok_or_else(|| {
                // ALLOC: error path; one message.
                RestError::illegal_argument(format!("No version type match [{text}]"))
            })?,
        };
        let (valid, name) = match kind {
            VersionType::Internal => (version > 0, "INTERNAL"),
            VersionType::External => (version >= 0, "EXTERNAL"),
            VersionType::ExternalGte => (version >= 0, "EXTERNAL_GTE"),
        };
        if version != MATCH_ANY && !valid {
            return Err(RestError::exception(
                400,
                Exception::new(
                    "action_request_validation_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "Validation Failed: 1: illegal version value [{version}] for version type [{name}];"
                    ),
                ),
            ));
        }
        Ok(Self { version })
    }

    /// The version a multi get item names, as the engine reads it: no
    /// validation, `-3` is any, and every `version_type` reads alike.
    pub(crate) fn of(version: i64) -> Self {
        Self { version }
    }

    /// Whether the request names a version at all.
    pub(super) fn asked(&self) -> bool {
        self.version != MATCH_ANY
    }

    /// Refuses a found document of another version.
    pub(crate) fn check(
        &self,
        index: &IndexInfo,
        id: &str,
        routing: Option<&str>,
        found: Option<&Fetched>,
    ) -> Result<(), RestError> {
        let Some(doc) = found.filter(|_| self.asked()) else {
            return Ok(());
        };
        if doc.version == self.version {
            return Ok(());
        }
        let shard = shard_of(index, id, routing)?;
        Err(RestError::exception(
            409,
            Exception::new(
                "version_conflict_engine_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{id}]: version conflict, current version [{}] is different than the one provided [{}]",
                    doc.version, self.version
                ),
            )
            // ALLOC: error path; three names.
            .with_meta("index_uuid", Meta::Str(index.uuid.clone()))
            // ALLOC: error path; one name.
            .with_meta("shard", Meta::Str(shard.to_string()))
            // ALLOC: error path; one name.
            .with_meta("index", Meta::Str(index.name.clone())),
        ))
    }
}
