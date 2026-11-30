//! Which indices name a k-NN model, so a delete of a model in use is
//! refused without scanning mappings ([ADR 0087] decision 9).
//!
//! Each model has its own small document set, one document an index naming
//! it, and a tombstone set. A create or put-mapping adds its reference
//! before the descriptor and then reads the tombstone; a model delete
//! writes the tombstone and then reads the references. Either the create
//! sees the tombstone and backs out, or the delete sees the reference: a
//! crash leaves a stale reference, never a missing one.
//!
//! [ADR 0087]: ../../../docs/adr/0087-knn-ivf-and-pq-search-from-a-shared-model.md

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::DocKind;
use oss_meta::{DocSet, MetaError};
use oss_rest::RestError;

use crate::route_util::refuse;

/// The name of the one document of a model's tombstone set.
const TOMBSTONE: &str = "deleting";

fn failed(e: &MetaError) -> RestError {
    // ALLOC: error path; one message.
    refuse(500, "knn_model_store_failure", e.to_string())
}

/// The model ids `mapping` names, each once. Read from the mapping's JSON,
/// since the mapping parser refuses a model-mapped field until the node
/// serves one.
pub(crate) fn model_ids(mapping: &str) -> Vec<String> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(mapping) else {
        return Vec::new();
    };
    // ALLOC: one id per model-mapped field, bounded by the mapping's size.
    let mut ids = Vec::new();
    collect(&root, &mut ids);
    ids.sort();
    ids.dedup();
    ids
}

fn collect(node: &serde_json::Value, ids: &mut Vec<String>) {
    let Some(fields) = node
        .get("properties")
        .and_then(serde_json::Value::as_object)
    else {
        return;
    };
    for field in fields.values() {
        if field.get("type").and_then(serde_json::Value::as_str) == Some("knn_vector")
            && let Some(id) = field.get("model_id").and_then(serde_json::Value::as_str)
            && !id.is_empty()
        {
            // ALLOC: one id a model-mapped field.
            ids.push(id.to_owned());
        }
        collect(field, ids);
    }
}

/// The references to the models of one deployment.
pub struct ModelRefs {
    store: Arc<dyn BlobStore>,
    base: String,
    buffer_bytes: usize,
}

impl ModelRefs {
    /// References under `base` in `store`; a call holds one `buffer_bytes`
    /// marker buffer.
    pub fn new(store: &Arc<dyn BlobStore>, base: &str, buffer_bytes: usize) -> Self {
        Self {
            store: Arc::clone(store),
            // ALLOC: one copy of the base, once.
            base: base.to_owned(),
            buffer_bytes,
        }
    }

    fn set(&self, model: &str, kind: DocKind) -> Result<DocSet, RestError> {
        DocSet::new(
            Arc::clone(&self.store),
            &format!("{}knn/model-refs/{model}/", self.base),
            kind,
        )
        .map_err(|e| failed(&e))
    }

    fn marker(&self) -> Vec<u8> {
        // ALLOC: one marker buffer a call, buffer_bytes.
        vec![0u8; self.buffer_bytes]
    }

    /// Records that `index` names `model`; refused when the model is being
    /// deleted, in which case nothing stays recorded.
    ///
    /// # Errors
    ///
    /// 400 for a model that is being deleted, 500 for a store failure.
    pub fn add(&self, model: &str, index: &str) -> Result<(), RestError> {
        let refs = self.set(model, DocKind::KnnModelRefs)?;
        let mut marker = self.marker();
        refs.put(index, b"{}", false, &mut marker)
            .map_err(|e| match e {
                MetaError::TooManyDocs => refuse(
                    400,
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!("model [{model}] is already named by the most indices a model can be"),
                ),
                other => failed(&other),
            })?;
        let tomb = self.set(model, DocKind::KnnModelTombstone)?;
        let deleting = tomb
            .names(&mut marker)
            .map_err(|e| failed(&e))?
            .iter()
            .any(|n| n == TOMBSTONE);
        if deleting {
            self.remove(model, index);
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("model [{model}] is being deleted"),
            ));
        }
        Ok(())
    }

    /// Forgets that `index` names `model`; best effort, a stale reference
    /// is pruned by the next delete of the model.
    pub fn remove(&self, model: &str, index: &str) {
        if let Ok(refs) = self.set(model, DocKind::KnnModelRefs) {
            let _ = refs.delete(index, &mut self.marker());
        }
    }

    /// Marks `model` as being deleted and tells the indices that name it.
    ///
    /// # Errors
    ///
    /// 500 for a store failure.
    pub fn begin_delete(&self, model: &str) -> Result<Vec<String>, RestError> {
        let mut marker = self.marker();
        self.set(model, DocKind::KnnModelTombstone)?
            .put(TOMBSTONE, b"{}", false, &mut marker)
            .map_err(|e| failed(&e))?;
        self.set(model, DocKind::KnnModelRefs)?
            .names(&mut marker)
            .map_err(|e| failed(&e))
    }

    /// Ends a delete of `model`: the tombstone goes, so indices may name
    /// the model again (it was kept) or a model of the same id later.
    pub fn end_delete(&self, model: &str) {
        if let Ok(tomb) = self.set(model, DocKind::KnnModelTombstone) {
            let _ = tomb.delete(TOMBSTONE, &mut self.marker());
        }
    }
}

#[cfg(test)]
#[path = "knn_model_refs_tests.rs"]
mod tests;
