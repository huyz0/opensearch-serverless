//! A node listening: what `Assembled::start` returns, holding the server and
//! the timers for as long as the node runs.

use std::net::SocketAddr;
use std::sync::Arc;

use oss_blob::Shared;
use oss_rest::Server;

use crate::assemble_writer::Drain;
use crate::search::SearchService;
use crate::tail_node::TailNode;
use crate::writer::{JanitorTimer, PublishTimer, WriterRole};

/// A node listening.
pub struct Running {
    pub(crate) server: Server,
    /// The search service every `_search` goes through.
    pub search: Arc<SearchService<Shared>>,
    /// The role the write routes write through.
    pub role: Arc<WriterRole>,
    pub(crate) _timer: PublishTimer,
    pub(crate) _janitor: JanitorTimer,
    pub(crate) _drain: Drain,
    pub(crate) tail: Option<TailNode>,
    pub(crate) _cache_records: Option<oss_mem::Reservation>,
}

impl Running {
    /// What the tail overlay holds, when it is on.
    pub fn tail(&self) -> Option<&TailNode> {
        self.tail.as_ref()
    }

    /// The address the node listens on.
    pub fn addr(&self) -> SocketAddr {
        self.server.local_addr()
    }
}
