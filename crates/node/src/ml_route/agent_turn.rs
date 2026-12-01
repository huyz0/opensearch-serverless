//! One turn of an agent's conversation: the message the question is written as, the steps
//! traced under it, and the answer written back to it.

use oss_ml::memory::{message_update, new_memory, new_message};
use oss_rest::{Request, RestError};
use serde_json::{Map, Value, json};

use super::MlService;
use super::memory::{MESSAGE, META, refused, stamp};

/// The conversation an agent run writes to.
pub(super) struct Turn {
    /// The memory the turn is in.
    pub(super) memory: String,
    /// The turn's own message.
    pub(super) parent: String,
    doc: Map<String, Value>,
    trace: i64,
}

impl MlService {
    /// Opens a turn for `question`: in memory `given` (which must exist), or a new memory named
    /// by the question.
    pub(super) fn open_turn(
        &self,
        req: &mut Request<'_>,
        given: Option<&str>,
        question: &str,
    ) -> Result<Turn, RestError> {
        let store = self.memory_store()?;
        let memory = if let Some(id) = given {
            self.memory_doc(id)?;
            id.to_owned()
        } else {
            self.ensure_memory(req)?;
            let mut body = Map::new();
            body.insert("name".into(), Value::String(question.to_owned()));
            let doc = new_memory(&body, &stamp()).map_err(refused)?;
            store.put(META, None, &Value::Object(doc))?
        };
        let mut body = Map::new();
        body.insert("input".into(), Value::String(question.to_owned()));
        body.insert("additional_info".into(), json!({}));
        let doc = new_message(&memory, &body, &stamp()).map_err(refused)?;
        let parent = store.put(MESSAGE, None, &Value::Object(doc.clone()))?;
        Ok(Turn {
            memory,
            parent,
            doc,
            trace: 0,
        })
    }

    /// Writes one step of the turn.
    pub(super) fn trace_step(
        &self,
        turn: &mut Turn,
        input: &str,
        response: &str,
        origin: &str,
    ) -> Result<(), RestError> {
        turn.trace = turn.trace.saturating_add(1);
        let mut body = Map::new();
        body.insert("input".into(), input.into());
        body.insert("response".into(), response.into());
        body.insert("origin".into(), origin.into());
        body.insert("parent_message_id".into(), turn.parent.clone().into());
        body.insert("trace_number".into(), turn.trace.into());
        let message = new_message(&turn.memory, &body, &stamp()).map_err(refused)?;
        self.memory_store()?
            .put(MESSAGE, None, &Value::Object(message))?;
        Ok(())
    }

    /// Writes `words` as the turn's answer and stamps the memory.
    pub(super) fn close_turn(&self, turn: &Turn, words: &str) -> Result<(), RestError> {
        let now = stamp();
        let mut body = Map::new();
        body.insert("response".into(), words.into());
        body.insert("additional_info".into(), json!({}));
        let mut doc = turn.doc.clone();
        doc.extend(message_update(&turn.doc, &body, &now));
        let store = self.memory_store()?;
        store.put(MESSAGE, Some(&turn.parent), &Value::Object(doc))?;
        let mut meta = self.memory_doc(&turn.memory)?;
        meta.insert("updated_time".into(), now.into());
        store.put(META, Some(&turn.memory), &Value::Object(meta))?;
        Ok(())
    }
}
