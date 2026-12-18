//! `POST|GET /{index}/_refresh` over the shards this node writes: each
//! shard of the index is refreshed, and the answer counts them as
//! `RestRefreshAction` does.

use std::io::Write;
use std::sync::Arc;

use oss_meta::DescriptorStore;
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_writer::bulk::IndexInfo;

use crate::get_route::index_not_found;
use crate::writer::WriterRole;

mod broadcast;
mod root;

/// Serves `_refresh` over a [`WriterRole`].
pub struct RefreshService {
    role: Arc<WriterRole>,
    catalog: Option<root::Catalog>,
}

impl RefreshService {
    /// A service refreshing shards of `role`.
    pub fn new(role: Arc<WriterRole>) -> Self {
        Self {
            role,
            catalog: None,
        }
    }

    /// Uses the deployment register budget for root and query selections.
    #[must_use]
    pub fn with_catalog(mut self, store: DescriptorStore, buffer_bytes: usize) -> Self {
        self.catalog = Some(root::Catalog::new(store, buffer_bytes));
        self
    }

    /// A refresh service for the catalog used by an assembled deployment.
    #[cfg(feature = "reader")]
    pub(crate) fn for_deployment(
        config: &crate::assemble_config::Config,
        store: &Arc<dyn oss_blob::BlobStore>,
        role: &Arc<WriterRole>,
    ) -> Result<Arc<Self>, crate::assemble_error::AssembleError> {
        let descriptors = config
            .registers
            .descriptors(Arc::clone(store), &config.base, config.delete_mode)
            .map_err(|error| crate::assemble_error::AssembleError::Store(error.to_string()))?;
        Ok(Arc::new(
            Self::new(Arc::clone(role)).with_catalog(descriptors, config.pit_buffer_bytes),
        ))
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req.path_param("index").unwrap_or_default();
        let index = self
            .role
            .index_info(&name)
            .ok_or_else(|| index_not_found(&name))?;
        let (_, successful) = self.refresh_index(&index);
        send(resp, index.shards, successful)
    }

    fn handle_root(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let catalog = self.catalog.as_ref().ok_or_else(|| {
            RestError::illegal_argument("this node has no deployment index catalog")
        })?;
        let indexes = catalog.plan(req)?;
        // ALLOC: at most 1,024 admitted pairs of a descriptor and a shard.
        let shards: Vec<_> = indexes
            .iter()
            .flat_map(|index| {
                index
                    .info
                    .live_shards()
                    .into_iter()
                    .map(|shard| (&index.info, shard))
            })
            .collect();
        let results = oss_meta::fan_out(4, &shards, |(index, shard)| {
            self.role
                .refresh_owned_outcome(index, *shard)
                .map_err(broadcast::bounded)
        });
        broadcast::send(resp, &shards, &results)
    }

    fn refresh_index(&self, index: &IndexInfo) -> (u32, u32) {
        let (mut total, mut successful) = (0u32, 0u32);
        for shard in index.live_shards() {
            total = total.saturating_add(1);
            let done = self.role.refresh_owned(index, shard).is_ok();
            successful = successful.saturating_add(u32::from(done));
        }
        (total, successful)
    }
}

fn send(resp: &mut Response<'_>, total: u32, successful: u32) -> Result<(), RestError> {
    let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
    write!(
        out,
        "{{\"_shards\":{{\"total\":{total},\"successful\":{successful},\"failed\":{}}}}}",
        total.saturating_sub(successful)
    )?;
    out.flush()?;
    out.finish()
}

/// The routes of `_refresh`: by `POST` and `GET`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<RefreshService>) -> Result<Router, RouteError> {
    let mut router = router;
    for method in [Method::Post, Method::Get] {
        if service.catalog.is_some() {
            let root = Arc::clone(&service);
            router = router.route(
                method,
                "/_refresh",
                root::PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| root.handle_root(req, resp),
            )?;
        }
        let service = Arc::clone(&service);
        router = router.route(
            method,
            "/{index}/_refresh",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
        )?;
    }
    Ok(router)
}
