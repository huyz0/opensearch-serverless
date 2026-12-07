//! The node's conversational memory store: writes go through the `_bulk` service with a
//! refresh, so the next read sees them, and reads through the node's own search.

use std::sync::Arc;

use oss_rest::{Request, RestError};
use oss_writer::bulk::{Defaults, doc_status};
use serde_json::{Value, json};

use crate::ad_route::WindowSearch;
use crate::bulk_route::BulkService;
use crate::ml_route::MemoryStore;
use crate::route_util::refuse;

/// A memory store over the node's bulk and search services.
pub struct NodeMemory {
    bulk: Arc<BulkService>,
    search: Arc<dyn WindowSearch>,
    #[cfg(feature = "coordinator")]
    indices: Option<Arc<crate::index_route::IndexService>>,
    known: std::sync::Mutex<std::collections::HashSet<String>>,
}

impl NodeMemory {
    /// A store writing through `bulk` and reading through `search`.
    #[must_use]
    pub fn new(bulk: Arc<BulkService>, search: Arc<dyn WindowSearch>) -> Self {
        Self {
            bulk,
            search,
            #[cfg(feature = "coordinator")]
            indices: None,
            known: std::sync::Mutex::new(std::collections::HashSet::new()),
        }
    }

    /// Creates the two indexes through `indices` the first time one is written.
    #[cfg(feature = "coordinator")]
    #[must_use]
    pub fn with_indices(mut self, indices: Arc<crate::index_route::IndexService>) -> Self {
        self.indices = Some(indices);
        self
    }

    fn run(&self, index: &str, lines: &[Value]) -> Result<Vec<oss_writer::bulk::Item>, RestError> {
        // ALLOC: one request's lines, a document or a page of ids.
        let mut body = Vec::new();
        for line in lines {
            body.extend_from_slice(line.to_string().as_bytes());
            body.push(b'\n');
        }
        let defaults = Defaults {
            index: Some(index.to_owned()),
            routing: None,
            pipeline: None,
            require_alias: false,
            index_map: None,
        };
        self.bulk.apply_refreshing(&defaults, &body, true)
    }
}

fn failed(status: u16) -> RestError {
    refuse(
        if status >= 500 { 500 } else { status },
        "ml_memory_failure",
        // ALLOC: error path; one message.
        format!("the memory store refused the write with status {status}"),
    )
}

impl MemoryStore for NodeMemory {
    fn ensure(
        &self,
        req: &mut Request<'_>,
        index: &str,
        mappings: &Value,
    ) -> Result<(), RestError> {
        let mut known = self
            .known
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if known.contains(index) {
            return Ok(());
        }
        #[cfg(feature = "coordinator")]
        if let Some(indices) = &self.indices {
            indices.ensure_index(req, index, mappings)?;
        }
        #[cfg(not(feature = "coordinator"))]
        let _ = (req, mappings);
        // ALLOC: one entry an index, two.
        known.insert(index.to_owned());
        Ok(())
    }

    fn put(&self, index: &str, id: Option<&str>, source: &Value) -> Result<String, RestError> {
        let mut action = serde_json::Map::new();
        if let Some(id) = id {
            action.insert("_id".into(), id.into());
        }
        let items = self.run(index, &[json!({ "index": action }), source.clone()])?;
        let item = items.first().ok_or_else(|| {
            refuse(
                500,
                "ml_memory_failure",
                "the memory store answered nothing",
            )
        })?;
        let status = doc_status(item);
        if status >= 300 {
            return Err(failed(status));
        }
        Ok(item.id.clone())
    }

    fn delete(&self, index: &str, ids: &[String]) -> Result<(), RestError> {
        let lines: Vec<Value> = ids
            .iter()
            .map(|id| json!({"delete": {"_id": id}}))
            .collect();
        for item in self.run(index, &lines)? {
            let status = doc_status(&item);
            if status >= 300 && status != 404 {
                return Err(failed(status));
            }
        }
        Ok(())
    }

    fn exists(&self, index: &str) -> Result<bool, RestError> {
        match self.search.search(
            &[index.to_owned()],
            &json!({"size": 0, "query": {"match_none": {}}}),
        ) {
            Err(e) if e.status() == 404 => Ok(false),
            Err(e) => Err(e),
            Ok(_) => Ok(true),
        }
    }

    fn search(&self, index: &str, body: &Value) -> Result<Value, RestError> {
        match self.search.search(&[index.to_owned()], body) {
            Err(e) if e.status() == 404 => {
                Ok(json!({"hits": {"total": {"value": 0, "relation": "eq"}, "hits": []}}))
            }
            other => other,
        }
    }
}
