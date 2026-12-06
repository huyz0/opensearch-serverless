//! Starting a reader node: the service, its routes and the server.

use std::sync::Arc;

use lucene_store::page_cache::PageCache;
use oss_blob::{BlobStore, PooledStore};
use oss_mem::Pool;
use oss_rest::Router;

use super::{SearchService, StartError, routes};

/// Starts a reader node: `_search` over the indexes under `base` in
/// `store`, served on `listener`, every server buffer and open index charged
/// to `budget`.
pub fn start_reader<S: BlobStore + 'static>(
    listener: std::net::TcpListener,
    config: oss_rest::ServerConfig,
    store: Arc<PooledStore<S>>,
    base: &str,
    node_id: &str,
    budget: &oss_mem::MemoryBudget,
) -> Result<(oss_rest::Server, Arc<SearchService<S>>), StartError> {
    if budget.limit(Pool::OpenIndexes) == 0 {
        return Err(StartError::NoOpenIndexes);
    }
    let cache = PageCache::new(lucene_store::page_cache::PageCacheConfig::default())
        .map_err(|e| StartError::Cache(e.to_string()))?;
    // ALLOC: startup only.
    let service = Arc::new(SearchService::new(
        store,
        Arc::new(cache),
        base,
        node_id,
        budget,
    ));
    let (router, cat_help) = routes(Router::new(), Arc::clone(&service))
        .and_then(crate::cat_help::reserve)
        .map_err(StartError::Route)?;
    cat_help.capture(&router);
    let server =
        oss_rest::Server::start(listener, config, router, budget).map_err(StartError::Server)?;
    Ok((server, service))
}
