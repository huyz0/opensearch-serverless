//! The templates a create request inherits from.
//!
//! Reads the index and component template sets through the node-local
//! snapshot cache, resolves the template that wins the new index's name, and
//! layers it under the request (`oss_coordinator::indices::create_inherit`).

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_coordinator::indices::create::CreateRequest;
use oss_coordinator::indices::create_inherit::inherit;
use oss_coordinator::route::resolve::Refusal;
use oss_coordinator::templates::{Inherited, matching_template_names, resolve};
use oss_format::{DocKind, MAX_DOC_BYTES, MAX_DOC_SET_MARKER_BYTES};
use oss_meta::{DocSet, DocSetCache, MetaError};
use oss_rest::{Body, RestError};

/// The two template sets and what the node keeps of them.
pub struct TemplateSets {
    index: DocSet,
    component: DocSet,
    index_cache: DocSetCache,
    component_cache: DocSetCache,
}

impl TemplateSets {
    /// Sets read through `index` and `component`, each cached on this node.
    pub fn new(index: DocSet, component: DocSet) -> Arc<Self> {
        // ALLOC: one holder, once, at boot.
        Arc::new(Self {
            index,
            component,
            index_cache: DocSetCache::new(),
            component_cache: DocSetCache::new(),
        })
    }

    /// The sets of the deployment at `base` in `store`.
    ///
    /// # Errors
    ///
    /// [`MetaError`] for a base that is not empty and does not end in `/`.
    pub fn open(store: &Arc<dyn BlobStore>, base: &str) -> Result<Arc<Self>, MetaError> {
        Ok(Self::new(
            DocSet::new(Arc::clone(store), base, DocKind::IndexTemplate)?,
            DocSet::new(Arc::clone(store), base, DocKind::ComponentTemplate)?,
        ))
    }

    /// `request` with the template that matches `index` layered under it.
    ///
    /// One GET of the index template marker when the set is unchanged and
    /// nothing matches; the component marker is read only when a template
    /// is stored. `marker` and `body` are scratch buffers.
    ///
    /// # Errors
    ///
    /// A [`Refusal`] for an unreadable store or template, or one `inherit`
    /// refuses.
    pub fn apply(
        &self,
        index: &str,
        request: CreateRequest,
        marker: &mut [u8],
        body: &mut [u8],
    ) -> Result<CreateRequest, Refusal> {
        match self.inherited(index, marker, body)? {
            Some(inherited) => inherit(request, &inherited),
            None => Ok(request),
        }
    }

    /// What the template that matches `name` gives an index; `None` when no
    /// template is stored. The requests are those of [`TemplateSets::apply`].
    ///
    /// # Errors
    ///
    /// A [`Refusal`] for an unreadable store or template.
    pub fn inherited(
        &self,
        name: &str,
        marker: &mut [u8],
        body: &mut [u8],
    ) -> Result<Option<Inherited>, Refusal> {
        let templates = self
            .index
            .snapshot(&self.index_cache, marker, body)
            .map_err(failed)?;
        let mut docs = templates.docs().peekable();
        if docs.peek().is_none() {
            return Ok(None);
        }
        let components = self
            .component
            .snapshot(&self.component_cache, marker, body)
            .map_err(failed)?;
        resolve(docs, |n| components.get(n), name)
            .map(Some)
            .map_err(|e| Refusal::new(400, "invalid_index_template_exception", e.to_string()))
    }
    pub(crate) fn inventory_names(
        &self,
        names: &[&str],
        request: &mut Body<'_>,
    ) -> Result<Vec<(String, String)>, RestError> {
        request.reserve(
            MAX_DOC_SET_MARKER_BYTES
                .saturating_mul(4)
                .saturating_add(MAX_DOC_BYTES),
        )?;
        // ALLOC: one template marker register and one document scratch, reserved above.
        let mut marker = vec![0; MAX_DOC_SET_MARKER_BYTES];
        let mut scratch = vec![0; MAX_DOC_BYTES];
        let snapshot = self
            .index
            .snapshot_reserving(&self.index_cache, &mut marker, &mut scratch, |bytes| {
                request.reserve(bytes).map_err(InventoryError)
            })
            .map_err(|e| e.0)?;
        // The matcher holds one parsed template at a time. The input length
        // bounds the number of JSON nodes and the total string bytes.
        let largest = snapshot
            .docs()
            .map(|(_, source)| source.len())
            .max()
            .unwrap_or(0);
        request.reserve(largest.saturating_mul(64))?;
        matching_template_names(snapshot.docs(), names).map_err(|error| {
            // ALLOC: one message describing a malformed composable template.
            crate::route_util::refused(Refusal::new(
                400,
                "invalid_index_template_exception",
                error.to_string(),
            ))
        })
    }
}

struct InventoryError(RestError);

impl From<MetaError> for InventoryError {
    fn from(error: MetaError) -> Self {
        Self(crate::route_util::refused(failed(error)))
    }
}

fn failed(e: MetaError) -> Refusal {
    // ALLOC: error path; one message.
    Refusal::new(500, "index_create_failure", format!("templates: {e}"))
}
