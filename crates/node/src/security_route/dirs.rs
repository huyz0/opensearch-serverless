//! Reads and writes of one stored document, whichever form its kind is in:
//! internal users are flat below 1000 names and sharded after
//! ([ADR 0190](../../../../docs/adr/0190-sharded-security-directory-sets.md)).

use oss_coordinator::security::{Answer, Kind};
use oss_meta::{Directory, MetaError};
use oss_rest::Request;

use super::SecurityService;
use crate::route_util::refuse;
use oss_rest::RestError;

/// What a failed store call answers.
pub(super) fn failure(e: &MetaError) -> RestError {
    match e {
        MetaError::TooManyDocs => refuse(400, "too_many_documents", e.to_string()),
        MetaError::Refused {
            status,
            kind,
            reason,
        } => refuse(*status, kind, reason.clone()),
        MetaError::InvalidDocName(_) | MetaError::InvalidArgument(_) => {
            refuse(400, "illegal_argument_exception", e.to_string())
        }
        // ALLOC: error path; one message.
        other => refuse(500, "security_config_failure", other.to_string()),
    }
}

/// The most documents one page of a moved set asks for.
pub(super) const MAX_PAGE: usize = 1000;

/// Why a list could not be answered as asked.
pub(super) enum ListRefusal {
    /// The request itself is refused.
    Answer(Answer),
    /// The store failed.
    Meta(MetaError),
}

impl From<MetaError> for ListRefusal {
    fn from(e: MetaError) -> Self {
        Self::Meta(e)
    }
}

fn bad_page(reason: &str) -> ListRefusal {
    ListRefusal::Answer(Answer {
        status: 400,
        // ALLOC: error path; one message.
        body: format!(r#"{{"status":"BAD_REQUEST","message":"{reason}"}}"#),
    })
}

impl SecurityService {
    fn directory(&self, kind: Kind) -> Option<&Directory> {
        match kind {
            Kind::InternalUsers => Some(&self.users),
            Kind::Tenants => Some(&self.tenants),
            _ => None,
        }
    }

    /// The document `name` of `kind` read into the front of `doc`.
    pub(super) fn doc_get(
        &self,
        kind: Kind,
        name: &str,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Option<usize>, MetaError> {
        let Some(dir) = self.directory(kind) else {
            return self.set(kind).get(name, marker, doc);
        };
        if !dir.is_moved() {
            match dir.flat().get(name, marker, doc) {
                Err(MetaError::Moved) => dir.note_moved(),
                done => return done,
            }
        }
        let Some(found) = dir.get(name, 0, marker, doc)? else {
            return Ok(None);
        };
        let target = doc
            .get_mut(..found.len())
            .ok_or(MetaError::InvalidArgument("a stored document does not fit"))?;
        target.copy_from_slice(&found);
        Ok(Some(found.len()))
    }

    /// Refuses a change while the configuration is the stock cluster's mirror:
    /// it is changed in the stock cluster, and a change here would never apply.
    pub(super) fn not_mirrored(&self) -> Result<(), MetaError> {
        if self.state.as_ref().is_some_and(|s| s.mirrored()) {
            return Err(MetaError::Refused {
                status: 400,
                kind: "security_exception",
                // ALLOC: error path; one message.
                reason: "the security configuration is the stock cluster's \
                         ([serverless.security.source] is [stock]): change it there"
                    .to_owned(),
            });
        }
        Ok(())
    }

    /// Stores `bytes` as `name`.
    pub(super) fn doc_put(
        &self,
        kind: Kind,
        name: &str,
        bytes: &[u8],
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<(), MetaError> {
        self.not_mirrored()?;
        match self.directory(kind) {
            Some(dir) => dir.put(name, bytes, false, marker, doc).map(|_| ()),
            None => self.set(kind).put(name, bytes, false, marker),
        }
    }

    /// Removes `name`; whether there was one.
    pub(super) fn doc_delete(
        &self,
        kind: Kind,
        name: &str,
        marker: &mut [u8],
    ) -> Result<bool, MetaError> {
        self.not_mirrored()?;
        match self.directory(kind) {
            Some(dir) => dir.delete(name, marker),
            None => self.set(kind).delete(name, marker),
        }
    }

    /// Visits every document of `kind` in name order while its set is flat; a
    /// moved set needs `size` (at most [`MAX_PAGE`]) and may take `from`, and
    /// is visited by whole shards. Returns whether this is the first page
    /// and where the next starts.
    pub(super) fn list_docs(
        &self,
        kind: Kind,
        req: &Request<'_>,
        marker: &mut [u8],
        doc: &mut [u8],
        visit: &mut dyn FnMut(&str, &[u8]),
    ) -> Result<(bool, Option<u32>), ListRefusal> {
        let Some(dir) = self.directory(kind) else {
            self.set(kind).for_each(marker, doc, visit)?;
            return Ok((true, None));
        };
        if !dir.is_moved() {
            match dir.flat().for_each(marker, doc, visit) {
                Ok(()) => return Ok((true, None)),
                Err(MetaError::Moved) => dir.note_moved(),
                Err(e) => return Err(e.into()),
            }
        }
        let number = |name: &str| req.param(name).map(|v| v.parse::<usize>());
        let Some(Ok(size)) = number("size") else {
            return Err(bad_page(
                "this set has more than 1000 names: list it with size (at most 1000) and from",
            ));
        };
        if size == 0 || size > MAX_PAGE {
            return Err(bad_page("size is between 1 and 1000"));
        }
        let from = match number("from") {
            None => 0,
            Some(Ok(from)) => {
                u32::try_from(from).map_err(|_| bad_page("from is a shard number"))?
            }
            Some(Err(_)) => return Err(bad_page("from is a shard number")),
        };
        let next = dir
            .page(from, size, marker, doc, visit)
            .map_err(|e| match e {
                MetaError::InvalidArgument(_) => bad_page("from is a shard number"),
                other => ListRefusal::Meta(other),
            })?;
        Ok((from == 0, next))
    }
}
