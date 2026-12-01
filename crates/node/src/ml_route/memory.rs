//! `memory`: conversations and their messages, as documents of `.plugins-ml-memory-meta` and
//! `.plugins-ml-memory-message`, read and written through the node's [`MemoryStore`]. A write
//! costs what a one-document bulk costs and an idle memory makes no request.

use oss_ml::memory::{
    Refused, memory_update, memory_view, message_update, message_view, new_memory, new_message,
    page, paging,
};
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::memory_store::MemoryStore;
use super::{MlService, bad, now_millis, refuse};

/// The index holding one document a memory.
pub(super) const META: &str = ".plugins-ml-memory-meta";
/// The index holding one document a message or trace.
pub(super) const MESSAGE: &str = ".plugins-ml-memory-message";
/// The most rounds a delete of one memory's messages makes, a thousand messages each.
const MAX_DELETE_ROUNDS: usize = 1_000;

/// The mappings an index is created with: its ids and times typed, its texts analysed, and
/// `additional_info`, whose keys are the caller's, not indexed.
fn mappings(index: &str) -> Value {
    let properties = if index == META {
        json!({
            "name": {"type": "text"},
            "application_type": {"type": "keyword"},
            "user": {"type": "keyword"},
            "additional_info": {"type": "object", "enabled": false},
            "create_time": {"type": "date"},
            "updated_time": {"type": "date"},
        })
    } else {
        json!({
            "memory_id": {"type": "keyword"},
            "parent_message_id": {"type": "keyword"},
            "trace_number": {"type": "long"},
            "input": {"type": "text"},
            "prompt_template": {"type": "text"},
            "response": {"type": "text"},
            "origin": {"type": "keyword"},
            "additional_info": {"type": "object", "enabled": false},
            "create_time": {"type": "date"},
            "updated_time": {"type": "date"},
        })
    };
    json!({"mappings": {"properties": properties}})
}

pub(super) fn refused(r: Refused) -> RestError {
    bad(r.0)
}

fn not_found(reason: String) -> RestError {
    refuse(404, "resource_not_found_exception", reason)
}

pub(super) fn stamp() -> String {
    crate::knn_model_doc::iso(now_millis())
}

fn written(index: &str, id: &str) -> Value {
    json!({
        "_index": index, "_id": id, "_version": 1, "result": "updated",
        "forced_refresh": true,
        "_shards": {"total": 1, "successful": 1, "failed": 0},
        "_seq_no": 0, "_primary_term": 1,
    })
}

/// The documents of a search response: id and source.
pub(super) fn hits(found: &Value) -> Vec<(String, Map<String, Value>)> {
    found
        .pointer("/hits/hits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|h| {
            let id = h.get("_id")?.as_str()?.to_owned();
            let source = h.get("_source")?.as_object()?.clone();
            Some((id, source))
        })
        .collect()
}

fn in_memory(memory_id: &str) -> Value {
    json!({"term": {"memory_id": memory_id}})
}

fn turns_of(memory_id: &str) -> Value {
    json!({"bool": {"filter": [in_memory(memory_id)],
        "must_not": [{"exists": {"field": "trace_number"}}]}})
}

impl MlService {
    pub(super) fn memory_store(&self) -> Result<&dyn MemoryStore, RestError> {
        self.memory.as_deref().ok_or_else(|| {
            refuse(
                501,
                "not_implemented",
                "this node has no store for conversational memory",
            )
        })
    }

    /// The source of document `id` of `index`, if there is one.
    pub(super) fn memory_get(
        &self,
        index: &str,
        id: &str,
    ) -> Result<Option<Map<String, Value>>, RestError> {
        let found = self.memory_store()?.search(
            index,
            &json!({"query": {"ids": {"values": [id]}}, "size": 1}),
        )?;
        Ok(hits(&found).into_iter().next().map(|(_, s)| s))
    }

    pub(super) fn memory_doc(&self, id: &str) -> Result<Map<String, Value>, RestError> {
        self.memory_get(META, id)?
            // ALLOC: error path; one message.
            .ok_or_else(|| not_found(format!("Memory [{id}] not found")))
    }

    fn message_doc(&self, id: &str, missing: String) -> Result<Map<String, Value>, RestError> {
        self.memory_get(MESSAGE, id)?
            .ok_or_else(|| not_found(missing))
    }

    fn memory_id(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("memory_id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a memory id is required"))
    }

    fn message_id(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("message_id")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a message id is required"))
    }

    /// Writes `doc` to `index`, creating the index first when this node has not.
    fn put_doc(
        &self,
        req: &mut Request<'_>,
        index: &str,
        id: Option<&str>,
        doc: Map<String, Value>,
    ) -> Result<String, RestError> {
        let store = self.memory_store()?;
        store.ensure(req, index, &mappings(index))?;
        store.put(index, id, &Value::Object(doc))
    }

    /// Makes sure both memory indexes exist, creating them the first time a node needs them.
    pub(super) fn ensure_memory(&self, req: &mut Request<'_>) -> Result<(), RestError> {
        let store = self.memory_store()?;
        store.ensure(req, MESSAGE, &mappings(MESSAGE))?;
        store.ensure(req, META, &mappings(META))
    }

    /// `POST /memory`.
    pub(crate) fn create_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = Self::body_or_empty(req)?;
        let doc = new_memory(&body, &stamp()).map_err(refused)?;
        // Both indexes, so a message written later by an agent has one to go to.
        let store = self.memory_store()?;
        store.ensure(req, MESSAGE, &mappings(MESSAGE))?;
        let id = self.put_doc(req, META, None, doc)?;
        resp.send(200, JSON, json!({"memory_id": id}).to_string().as_bytes())
    }

    /// `GET /memory`: newest first.
    pub(crate) fn list_memories(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (max, from) = paging(
            req.param("max_results").as_deref(),
            req.param("next_token").as_deref(),
            "conversations",
        )
        .map_err(refused)?;
        let found = self.memory_store()?.search(
            META,
            &json!({"query": {"match_all": {}}, "sort": [{"updated_time": {"order": "desc"}}],
                    "from": from, "size": max}),
        )?;
        let items = hits(&found)
            .iter()
            .map(|(id, doc)| memory_view(id, doc))
            .collect();
        resp.send(
            200,
            JSON,
            page("memories", items, max, from).to_string().as_bytes(),
        )
    }

    /// `GET /memory/{id}`.
    pub(crate) fn get_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        let doc = self.memory_doc(&id)?;
        resp.send(200, JSON, memory_view(&id, &doc).to_string().as_bytes())
    }

    /// `PUT /memory/{id}`.
    pub(crate) fn update_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(bad("Failed to update conversation: Request body is empty"));
        }
        let mut doc = self.memory_doc(&id)?;
        doc.extend(memory_update(&doc, &body, &stamp()));
        self.put_doc(req, META, Some(&id), doc)?;
        resp.send(200, JSON, written(META, &id).to_string().as_bytes())
    }

    /// `DELETE /memory/{id}`: the memory and its messages.
    pub(crate) fn delete_memory(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        self.memory_doc(&id)?;
        let store = self.memory_store()?;
        for _ in 0..MAX_DELETE_ROUNDS {
            let found = store.search(
                MESSAGE,
                &json!({"query": turns_of(&id), "size": oss_ml::memory::MAX_PAGE}),
            )?;
            let ids: Vec<String> = hits(&found).into_iter().map(|(i, _)| i).collect();
            if ids.is_empty() {
                break;
            }
            store.delete(MESSAGE, &ids)?;
        }
        store.delete(META, std::slice::from_ref(&id))?;
        resp.send(200, JSON, br#"{"success":true}"#)
    }

    /// `POST|GET /memory/_search`.
    pub(crate) fn search_memories(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = Self::body_or_empty(req)?;
        let found = self.memory_store()?.search(META, &Value::Object(body))?;
        resp.send(200, JSON, found.to_string().as_bytes())
    }

    /// `POST|GET /memory/{id}/_search`: a search of that memory's messages.
    pub(crate) fn search_messages(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        let mut body = Self::body_or_empty(req)?;
        self.memory_doc(&id)?;
        let query = body
            .remove("query")
            .unwrap_or_else(|| json!({"match_all": {}}));
        body.insert(
            "query".into(),
            json!({"bool": {"must": [in_memory(&id), query]}}),
        );
        let found = self.memory_store()?.search(MESSAGE, &Value::Object(body))?;
        resp.send(200, JSON, found.to_string().as_bytes())
    }

    /// `POST /memory/{id}/messages`.
    pub(crate) fn add_message(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(bad("request body is required"));
        }
        let now = stamp();
        let message = new_message(&id, &body, &now).map_err(refused)?;
        let mut memory = self.memory_doc(&id)?;
        let message_id = self.put_doc(req, MESSAGE, None, message)?;
        memory.insert("updated_time".into(), now.into());
        self.put_doc(req, META, Some(&id), memory)?;
        resp.send(
            200,
            JSON,
            json!({"message_id": message_id}).to_string().as_bytes(),
        )
    }

    /// `GET /memory/{id}/messages`: the turns, oldest first.
    pub(crate) fn list_messages(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::memory_id(req)?;
        let (max, from) = paging(
            req.param("max_results").as_deref(),
            req.param("next_token").as_deref(),
            "interactions",
        )
        .map_err(refused)?;
        self.memory_doc(&id)?;
        let found = self.memory_store()?.search(
            MESSAGE,
            &json!({"query": turns_of(&id), "sort": [{"create_time": {"order": "asc"}}],
                    "from": from, "size": max}),
        )?;
        let items = hits(&found)
            .iter()
            .map(|(i, d)| message_view(i, d, false))
            .collect();
        resp.send(
            200,
            JSON,
            page("messages", items, max, from).to_string().as_bytes(),
        )
    }

    /// `GET /memory/message/{id}`.
    pub(crate) fn get_message(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::message_id(req)?;
        let doc = self.message_doc(&id, format!("Message [{id}] not found"))?;
        resp.send(
            200,
            JSON,
            message_view(&id, &doc, true).to_string().as_bytes(),
        )
    }

    /// `PUT /memory/message/{id}`.
    pub(crate) fn update_message(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::message_id(req)?;
        let body = Self::body_or_empty(req)?;
        if body.is_empty() {
            return Err(bad("Failed to update interaction: Request body is empty"));
        }
        let mut doc = self.message_doc(&id, format!("message [{id}] not found"))?;
        doc.extend(message_update(&doc, &body, &stamp()));
        self.put_doc(req, MESSAGE, Some(&id), doc)?;
        resp.send(200, JSON, written(MESSAGE, &id).to_string().as_bytes())
    }

    /// `GET /memory/message/{id}/traces`: the steps taken to answer a message, in order.
    pub(crate) fn get_traces(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::message_id(req)?;
        let (max, from) = paging(
            req.param("max_results").as_deref(),
            req.param("next_token").as_deref(),
            "traces",
        )
        .map_err(refused)?;
        self.message_doc(&id, format!("Message [{id}] not found"))?;
        let found = self.memory_store()?.search(
            MESSAGE,
            &json!({"query": {"bool": {"filter": [
                        {"term": {"parent_message_id": id}},
                        {"exists": {"field": "trace_number"}}]}},
                    "sort": [{"trace_number": {"order": "asc"}}], "from": from, "size": max}),
        )?;
        let items = hits(&found)
            .iter()
            .map(|(i, d)| message_view(i, d, true))
            .collect();
        resp.send(
            200,
            JSON,
            page("traces", items, max, from).to_string().as_bytes(),
        )
    }
}
