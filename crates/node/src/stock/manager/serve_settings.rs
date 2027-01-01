//! `indices:monitor/settings/get` (`TransportGetSettingsAction`), served
//! by a leading member from the state it applied, as a Java manager
//! answers a node that forwarded `GET <index>/_settings` or `_cat/indices`.
//!
//! Names resolve as the Java's `IndexNameExpressionResolver` does, with
//! data streams resolved to their backing indices, then blocks are
//! checked as Java's `checkBlock` does: a retryable metadata-read block on
//! the cluster or a resolved index is answered with `NodeClosedException`,
//! which the sender retries after its next state as Java's manager waits
//! for one; any other refuses the request. What this port does not answer
//! is refused by name rather than answered differently, after resolution
//! and blocks as Java would fail first: the defaults of unset settings
//! (`include_defaults`), the readable forms `?human` adds (Java sets it
//! for any `human` parameter, `false` included), and the
//! `ClusterBlockException` itself, whose own fields this node does not
//! write (the refusal names the block, with status 500 where Java's has
//! the block's). Resolution failures are Java's exceptions without their
//! `opensearch.index` metadata, which this node's exceptions do not carry:
//! the REST error has no `index` field, and an `IndexClosedException`'s
//! reason is `closed` alone. The manager's `SettingsFilter`, which only
//! plugins fill, is not applied.
//!
//! Ported from `server/src/main/java/org/opensearch/action/admin/indices/settings/get/TransportGetSettingsAction.java`
//! at 3.10.0.

use std::borrow::Cow;
use std::sync::Arc;

use oss_stock_cluster_state::blocks::ClusterBlock;
use oss_stock_cluster_state::resolve::{self, Options, ResolveError, simple_match};
use oss_stock_cluster_state::{ClusterState, Settings};
use oss_stock_wire::index_settings::actions::GET;
use oss_stock_wire::index_settings::get::{GetSettingsRequest, write_response};
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

use super::super::committed::Committed;
use super::serve_health::{illegal, not_leading};
use super::{Answering, Unserved};

/// Registry ids of the Java exceptions a resolution fails with.
const INDEX_CLOSED: i32 = 6;
const INDEX_NOT_FOUND: i32 = 16;
const INVALID_INDEX_NAME: i32 = 32;
/// `NodeClosedException`, which the sender retries after its next state.
const NODE_CLOSED: i32 = 9;
/// `OpenSearchException` itself, for what is refused by name.
const OPENSEARCH: i32 = 68;
/// `ClusterBlockLevel.METADATA_READ`'s ordinal.
const METADATA_READ: i32 = 2;

/// Answers forwarded get settings requests while this node leads.
pub(crate) struct GetSettings {
    pub(crate) mode: Arc<Answering>,
    pub(crate) committed: Arc<Committed>,
}

impl Handler for GetSettings {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let wire = GetSettingsRequest::read(&mut Input::new(request.message))
            // ALLOC: one message per refused request.
            .map_err(|e| illegal(format!("an unreadable get settings request: {e}")))?;
        let state = match (self.mode.get(), self.committed.get()) {
            (Unserved::Leading, Some(state)) => state,
            _ => return Err(not_leading()),
        };
        answer(&state, &wire, out)
    }
}

/// Writes the answer to `request` over `state`.
///
/// # Errors
///
/// What is refused by name, the first resolution error, a metadata-read
/// block, or an answer larger than the transport frame.
pub(super) fn answer(
    state: &ClusterState,
    request: &GetSettingsRequest,
    out: &mut Output<'_>,
) -> Result<(), RemoteException> {
    let names = resolve::concrete_index_names(state, &options(request.options), &request.indices)
        .map_err(|e| resolve_error(&e))?;
    blocked(state, &names)?;
    if request.include_defaults {
        return Err(unserved("include_defaults"));
    }
    if request.human_readable {
        return Err(unserved("human"));
    }
    // ALLOC: one entry per resolved index, which the state bounds.
    let indices: Vec<(&str, Cow<'_, Settings>)> = names
        .iter()
        .filter_map(|name| {
            let index = state.metadata.indices.get(name)?;
            Some((name.as_str(), kept(&index.settings, &request.names)))
        })
        .collect();
    write_response(out, &indices, |settings, out| {
        settings
            .write(out)
            .map_err(|_| oss_stock_wire::Error::malformed("settings", "past the frame"))
    })
    .map_err(|_| {
        RemoteException::status(
            "the get settings answer is larger than a transport frame",
            "INTERNAL_SERVER_ERROR",
        )
    })
}

/// The resolver's options for the request's `IndicesOptions`.
pub(super) fn options(wire: IndicesOptions) -> Options {
    let option = |bit: u8| wire.options & (1 << bit) != 0;
    let wildcard = |bit: u8| wire.expand_wildcards & (1 << bit) != 0;
    Options {
        ignore_unavailable: option(0),
        ignore_aliases: option(1),
        allow_no_indices: option(2),
        allow_aliases_to_multiple_indices: !option(3),
        forbid_closed_indices: option(4),
        ignore_throttled: option(5),
        expand_open: wildcard(0),
        expand_closed: wildcard(1),
        expand_hidden: wildcard(2),
        // `includeDataStreams()` is true for both requests this serves:
        // `GetSettingsRequest` and `ClusterStateRequest`.
        include_data_streams: true,
    }
}

/// `settings`, or only the keys one of `names` matches when there are any.
fn kept<'s>(settings: &'s Settings, names: &[String]) -> Cow<'s, Settings> {
    if names.is_empty() {
        return Cow::Borrowed(settings);
    }
    // ALLOC: the matching settings of one index, a subset of its own.
    Cow::Owned(Settings(
        settings
            .0
            .iter()
            .filter(|(key, _)| names.iter().any(|n| simple_match(n, key)))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    ))
}

/// Refuses when a metadata-read block holds on the cluster or one of
/// `names`: a retryable one for a retry on a later state, else naming
/// the first, as Java's `ClusterBlockException` would.
fn blocked(state: &ClusterState, names: &[String]) -> Result<(), RemoteException> {
    let reads = |b: &&ClusterBlock| b.levels.contains(&METADATA_READ);
    let blocks = &state.blocks;
    let global = blocks.global.as_slice().iter().find(reads);
    let block = global.or_else(|| {
        names.iter().find_map(|name| {
            blocks
                .indices
                .get(name)
                .and_then(|set| set.as_slice().iter().find(reads))
        })
    });
    match block {
        None => Ok(()),
        // ALLOC: one message per refused request.
        Some(b) if b.retryable => Err(RemoteException {
            kind: Some(ExceptionKind::OpenSearch(NODE_CLOSED)),
            message: Some(format!(
                "node closed: blocked by [{}/{}/{}]; retry on a later state",
                b.status, b.id, b.description
            )),
            complete: true,
            ..RemoteException::default()
        }),
        // ALLOC: one message per refused request.
        Some(b) => Err(named(format!(
            "blocked by: [{}/{}/{}]; the Rust cluster manager does not write ClusterBlockException yet",
            b.status, b.id, b.description
        ))),
    }
}

/// The exception the Java's resolution fails with.
pub(super) fn resolve_error(error: &ResolveError) -> RemoteException {
    let (_, message) = error.java();
    let kind = match error {
        ResolveError::IndexNotFound { .. } => ExceptionKind::OpenSearch(INDEX_NOT_FOUND),
        ResolveError::InvalidIndexName { .. } => ExceptionKind::OpenSearch(INVALID_INDEX_NAME),
        ResolveError::IndexClosed(_) => ExceptionKind::OpenSearch(INDEX_CLOSED),
        ResolveError::IllegalArgument(_) => return illegal(message),
        ResolveError::Unsupported(_) => return named(message),
    };
    RemoteException {
        kind: Some(kind),
        message: Some(message),
        complete: true,
        ..RemoteException::default()
    }
}

/// The refusal of a request asking for `what` this port does not answer.
fn unserved(what: &str) -> RemoteException {
    // ALLOC: one message per refused request.
    named(format!(
        "the Rust cluster manager does not serve [{GET}] with [{what}] yet; give a Java node the cluster_manager role"
    ))
}

pub(super) fn named(message: String) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(OPENSEARCH)),
        message: Some(message),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
#[path = "serve_settings_tests.rs"]
mod tests;
