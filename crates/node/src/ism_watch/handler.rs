//! What a writer does when the owner of a managed index names the document
//! count at which to report a shard (`internal:serverless/ism/watch`): keeps
//! the watch, and reports at once when the shard's last commit already holds
//! that many documents.

use std::sync::Arc;

use oss_format::CommitManifest;
use oss_transport::actions::watch::WatchRequest;
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::CountWatch;
use crate::writer::WriterRole;

/// The documents of the commit a shard last published, from memory.
pub trait LastDocs: Send + Sync {
    /// The live documents of the shard's newest commit, when this node holds
    /// the shard and the commit says.
    fn docs(&self, uuid: &str, shard: u32) -> Option<u64>;
}

impl LastDocs for WriterRole {
    fn docs(&self, uuid: &str, shard: u32) -> Option<u64> {
        let manifest = self.newest_commit(uuid, shard)?;
        CommitManifest::parse(&manifest)
            .ok()
            .and_then(|m| u64::try_from(m.docs).ok())
    }
}

/// Answers `internal:serverless/ism/watch` on a writer.
pub struct WatchHandler {
    watch: Arc<CountWatch>,
    docs: Arc<dyn LastDocs>,
}

impl WatchHandler {
    /// A handler keeping watches in `watch`, reading counts from `docs`.
    #[must_use]
    pub fn new(watch: Arc<CountWatch>, docs: Arc<dyn LastDocs>) -> Self {
        Self { watch, docs }
    }
}

impl Handler for WatchHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let asked = WatchRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed watch", "BAD_REQUEST"))?;
        let shard = u32::try_from(asked.shard).unwrap_or(u32::MAX);
        let docs = self.docs.docs(&asked.uuid, shard);
        self.watch
            .watch(&asked, docs)
            .write(out)
            .map_err(|_| RemoteException::status("watch answer", "INTERNAL_SERVER_ERROR"))
    }
}

#[cfg(test)]
#[path = "handler_tests.rs"]
mod tests;
