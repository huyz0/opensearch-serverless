//! The agentic memory routes under `/_plugins/_ml/memory_containers`: containers, and the
//! working memories and sessions they hold, as documents of ordinary indexes written through
//! the node's `_bulk` path and read through its search.

use oss_ml::container::{
    CONTAINER, Refusal, check_type, container_index, container_update, container_view, index_name,
    memory_update, memory_view, new_container, new_session, new_working, sessions_index,
    working_index,
};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{MlService, bad, now_millis, refuse};

fn refused(r: Refusal) -> RestError {
    refuse(r.status, r.kind, r.reason)
}

fn not_found(reason: &str) -> RestError {
    refuse(404, "status_exception", reason)
}

/// The answer of a write, in the shape of an index write.
fn answer(index: &str, id: &str, result: &str) -> Value {
    json!({
        "_index": index, "_id": id, "_version": 1, "result": result,
        "_shards": {"total": 1, "successful": 1, "failed": 0},
        "_seq_no": 0, "_primary_term": 1,
    })
}

impl MlService {
    fn container_id(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("memory_container_id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a memory container id is required"))
    }

    fn memory_type(req: &Request<'_>) -> Result<String, RestError> {
        let kind = req
            .path_param("memory_type")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a memory type is required"))?;
        check_type(&kind).map_err(refused)?;
        Ok(kind)
    }

    /// The stored container `id`, with the reason a missing one is told by.
    fn container_doc(&self, id: &str, missing: &str) -> Result<Map<String, Value>, RestError> {
        self.memory_get(CONTAINER, id)?
            .ok_or_else(|| not_found(missing))
    }

    /// The index of `kind` memories of `container`, which must exist.
    fn existing_index(
        &self,
        container: &Map<String, Value>,
        kind: &str,
    ) -> Result<String, RestError> {
        let empty = Map::new();
        let config = container
            .get("configuration")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let index = index_name(config, kind);
        if self.memory_store()?.exists(&index)? {
            Ok(index)
        } else {
            Err(not_found("Memory index not found"))
        }
    }

    /// Writes `doc` to `index` as `id` (a new id when none).
    fn put_to(
        &self,
        req: &mut Request<'_>,
        index: &str,
        create_body: &Value,
        id: Option<&str>,
        doc: Map<String, Value>,
    ) -> Result<String, RestError> {
        let store = self.memory_store()?;
        store.ensure(req, index, create_body)?;
        store.put(index, id, &Value::Object(doc))
    }

    /// `POST /memory_containers/_create`.
    pub(crate) fn create_container(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = Self::body_or_empty(req)?;
        let mut marker = self.marker(req)?;
        let mut doc_buf = Self::doc_buffer(req)?;
        let doc = new_container(&body, now_millis(), &mut |id| {
            self.stored_model(id, &mut marker, &mut doc_buf).is_ok()
        })
        .map_err(refused)?;
        let config = doc
            .get("configuration")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let id = self.put_to(req, CONTAINER, &container_index(), None, doc.clone())?;
        let store = self.memory_store()?;
        store.ensure(req, &index_name(&config, "working"), &working_index())?;
        if config.get("disable_session") != Some(&Value::Bool(true)) {
            store.ensure(req, &index_name(&config, "sessions"), &sessions_index())?;
        }
        resp.send(
            200,
            JSON,
            json!({"memory_container_id": id, "status": "created"})
                .to_string()
                .as_bytes(),
        )
    }

    /// `GET /memory_containers/{id}`.
    pub(crate) fn get_container(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::container_id(req)?;
        let missing =
            format!("Failed to find memory container with the provided memory container id: {id}");
        let stored = self.container_doc(&id, &missing)?;
        resp.send(200, JSON, container_view(&stored).to_string().as_bytes())
    }

    /// `PUT /memory_containers/{id}`.
    pub(crate) fn update_container(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::container_id(req)?;
        let body = Self::body_or_empty(req)?;
        let mut stored = self.container_doc(&id, "Memory container not found")?;
        let fields = container_update(&stored, &body, now_millis()).map_err(refused)?;
        for (k, v) in fields {
            if k == "configuration" {
                let merged = stored.entry("configuration").or_insert_with(|| json!({}));
                if let (Some(m), Some(n)) = (merged.as_object_mut(), v.as_object()) {
                    m.extend(n.iter().map(|(a, b)| (a.clone(), b.clone())));
                }
            } else {
                stored.insert(k, v);
            }
        }
        self.put_to(req, CONTAINER, &container_index(), Some(&id), stored)?;
        resp.send(
            200,
            JSON,
            answer(CONTAINER, &id, "updated").to_string().as_bytes(),
        )
    }

    /// `DELETE /memory_containers/{id}`.
    pub(crate) fn delete_container(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::container_id(req)?;
        self.container_doc(&id, "Memory container not found")?;
        self.memory_store()?
            .delete(CONTAINER, std::slice::from_ref(&id))?;
        resp.send(
            200,
            JSON,
            answer(CONTAINER, &id, "deleted").to_string().as_bytes(),
        )
    }

    /// `POST|GET /memory_containers/_search`.
    pub(crate) fn search_containers(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(refuse(
                400,
                "parse_exception",
                "request body or source parameter is required",
            ));
        }
        let found = self
            .memory_store()?
            .search(CONTAINER, &Value::Object(body))?;
        resp.send(200, JSON, found.to_string().as_bytes())
    }

    /// `POST /memory_containers/{id}/memories`: a working memory, and its session.
    pub(crate) fn add_agentic_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::container_id(req)?;
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(refuse(
                500,
                "io_exception",
                "Add memory request has empty body",
            ));
        }
        let now = now_millis();
        let working = new_working(&body, now).map_err(refused)?;
        let container = self.container_doc(&id, "Memory container not found")?;
        let empty = Map::new();
        let config = container
            .get("configuration")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        if working.infer && config.get("llm_id").is_none_or(Value::is_null) {
            return Err(refused(Refusal {
                status: 400,
                kind: "illegal_argument_exception",
                reason: "infer=true requires llm_model_id to be configured in memory storage"
                    .to_owned(),
            }));
        }
        let mut doc = working.doc;
        doc.insert("memory_container_id".into(), id.clone().into());
        let session = doc.get("session_id").cloned();
        if let Some(Value::String(session_id)) = &session
            && config.get("disable_session") != Some(&Value::Bool(true))
        {
            {
                let index = index_name(config, "sessions");
                let namespace = doc.get("namespace").cloned().unwrap_or_else(|| json!({}));
                let stored = self.memory_get(&index, session_id)?;
                let session_doc = match stored {
                    Some(mut s) => {
                        s.insert("last_updated_time".into(), now.into());
                        s
                    }
                    None => new_session(&id, &namespace, now),
                };
                self.put_to(
                    req,
                    &index,
                    &sessions_index(),
                    Some(session_id),
                    session_doc,
                )?;
            }
        }
        let index = index_name(config, "working");
        let memory_id = self.put_to(req, &index, &working_index(), None, doc)?;
        let mut out = Map::new();
        if let Some(s) = session {
            out.insert("session_id".into(), s);
        }
        out.insert("working_memory_id".into(), memory_id.into());
        resp.send(200, JSON, Value::Object(out).to_string().as_bytes())
    }

    /// The container, index and stored memory a path names.
    fn stored_memory(
        &self,
        req: &Request<'_>,
        kind: &str,
    ) -> Result<(String, String, Map<String, Value>), RestError> {
        let container =
            self.container_doc(&Self::container_id(req)?, "Memory container not found")?;
        let index = self.existing_index(&container, kind)?;
        let id = req
            .path_param("memory_id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a memory id is required"))?;
        let stored = self
            .memory_get(&index, &id)?
            .ok_or_else(|| not_found("Memory not found"))?;
        Ok((index, id, stored))
    }

    /// `GET /memory_containers/{id}/memories/{type}/{memory_id}`.
    pub(crate) fn get_agentic_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let kind = Self::memory_type(req)?;
        let (_, _, stored) = self.stored_memory(req, &kind)?;
        let view = memory_view(&kind, &stored).map_err(refused)?;
        resp.send(200, JSON, view.to_string().as_bytes())
    }

    /// `PUT /memory_containers/{id}/memories/{type}/{memory_id}`.
    pub(crate) fn update_agentic_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let kind = Self::memory_type(req)?;
        let body = Self::body_or_empty(req)?;
        let fields = memory_update(&kind, &body, now_millis()).map_err(refused)?;
        let (index, id, mut stored) = self.stored_memory(req, &kind)?;
        stored.extend(fields);
        self.memory_store()?
            .put(&index, Some(&id), &Value::Object(stored))?;
        resp.send(
            200,
            JSON,
            answer(&index, &id, "updated").to_string().as_bytes(),
        )
    }

    /// `DELETE /memory_containers/{id}/memories/{type}/{memory_id}`.
    pub(crate) fn delete_agentic_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let kind = Self::memory_type(req)?;
        let (index, id, _) = self.stored_memory(req, &kind)?;
        self.memory_store()?
            .delete(&index, std::slice::from_ref(&id))?;
        resp.send(
            200,
            JSON,
            answer(&index, &id, "deleted").to_string().as_bytes(),
        )
    }

    /// `POST|GET /memory_containers/{id}/memories/{type}/_search`.
    pub(crate) fn search_agentic_memories(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let kind = Self::memory_type(req)?;
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(bad("Search memories request has empty body"));
        }
        let container =
            self.container_doc(&Self::container_id(req)?, "Memory container not found")?;
        let empty = Map::new();
        let config = container
            .get("configuration")
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let index = index_name(config, &kind);
        let store = self.memory_store()?;
        if !store.exists(&index)? {
            return Err(refuse(
                500,
                "exception",
                "Search execution failed: index must not be null",
            ));
        }
        let found = store.search(&index, &Value::Object(body))?;
        resp.send(200, JSON, found.to_string().as_bytes())
    }
}
