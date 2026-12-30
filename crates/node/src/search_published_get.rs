//! A get answered from a shard's published commit, as a routed search
//! opens it, for an index no writer may open: a follower of cross-cluster
//! replication (docs/specs/replication AC-16).

use oss_blob::BlobStore;
use oss_reader::published_get::published_doc;
use oss_rest::{Exception, RestError};
use oss_writer::index::Fetched;

use crate::get_route::published::PublishedGets;
use crate::search::{Answer, SearchService};

impl<S: BlobStore + 'static> PublishedGets for SearchService<S> {
    fn published(
        &self,
        index: &str,
        uuid: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Fetched>, RestError> {
        let (_, (held, fresh)) = self
            .document_shard(index, Some(id), routing)
            .map_err(rest)?;
        let open = fresh.as_deref().unwrap_or(&held.shard);
        // The name may have been deleted and made again since the get
        // resolved it: another incarnation's documents are not this one's.
        if open.meta.uuid != uuid {
            return Err(unavailable(format!(
                "[{index}] was opened as another index than the get resolved; retry"
            )));
        }
        let found = published_doc(open, id)
            .map_err(|e| refusal(e.status, e.failure.kind, e.failure.reason))?;
        Ok(found.map(|doc| Fetched {
            version: doc.version,
            seq_no: doc.seq_no,
            primary_term: doc.primary_term,
            source: doc.source,
            routing: doc.routing,
        }))
    }
}

/// The answer as the get's error: a refusal as it was, a shard that could
/// not be read 503.
fn rest(answer: Answer) -> RestError {
    match answer {
        Answer::Rest(e) => e,
        Answer::Search(e) => refusal(e.status, e.failure.kind, e.failure.reason),
    }
}

/// A refusal of the request kept as it was; a failure to read 503.
fn refusal(status: u16, kind: &'static str, reason: String) -> RestError {
    if status < 500 {
        RestError::exception(status, Exception::new(kind, reason))
    } else {
        unavailable(reason)
    }
}

fn unavailable(reason: String) -> RestError {
    RestError::exception(
        503,
        Exception::new("no_shard_available_action_exception", reason),
    )
}
