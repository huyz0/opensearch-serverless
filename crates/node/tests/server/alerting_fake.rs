//! A small document store for the alerting replays: documents added by
//! `_bulk` bodies, matched by `field:value` queries, in per-index sequence.

use std::sync::Mutex;

use oss_coordinator::docs::by_query::Hit;
use oss_node::ad_route::WindowSearch;
use oss_node::shard_matches::ShardMatches;
use oss_rest::RestError;
use serde_json::{Map, Value, json};

/// A document: index, id, sequence number in its index, and its fields.
type Doc = (String, String, i64, Map<String, Value>);

#[derive(Default)]
pub(crate) struct Fake(Mutex<Vec<Doc>>);

impl Fake {
    /// Adds the documents of an `index` action bulk body to `index`.
    pub(crate) fn bulk(&self, index: &str, ndjson: &str) {
        let mut lines = ndjson.lines();
        while let (Some(action), Some(source)) = (lines.next(), lines.next()) {
            let action: Value = serde_json::from_str(action).unwrap();
            let fields = serde_json::from_str::<Value>(source)
                .unwrap()
                .as_object()
                .cloned()
                .unwrap();
            let id = action["index"]["_id"].as_str().unwrap().to_owned();
            let mut held = self.0.lock().unwrap();
            let seq = i64::try_from(held.iter().filter(|d| d.0 == index).count()).unwrap();
            held.push((index.to_owned(), id, seq, fields));
        }
    }
}

impl ShardMatches for Fake {
    fn newest(&self, index: &str, _: u32, _: &str) -> Result<Option<i64>, RestError> {
        let held = self.0.lock().unwrap();
        Ok(held.iter().filter(|d| d.0 == index).map(|d| d.2).max())
    }

    fn page(
        &self,
        index: &str,
        _: u32,
        query: &str,
        up_to: i64,
        after: Option<i64>,
        size: usize,
    ) -> Result<Vec<Hit>, RestError> {
        let wanted: Value = serde_json::from_str(query).unwrap();
        let text = wanted["query_string"]["query"].as_str().unwrap();
        let (field, value) = text.split_once(':').unwrap();
        let held = self.0.lock().unwrap();
        let mut hits: Vec<Hit> = held
            .iter()
            .filter(|d| d.0 == index && d.2 <= up_to && after.is_none_or(|a| d.2 > a))
            .filter(|d| d.3.get(field).and_then(Value::as_str) == Some(value))
            .map(|d| Hit {
                id: d.1.clone(),
                seq_no: d.2,
                primary_term: 1,
            })
            .collect();
        hits.sort_by_key(|h| h.seq_no);
        hits.truncate(size);
        Ok(hits)
    }
}

/// A search with no documents: the replays here run document-level monitors.
pub(crate) struct NoSearch;

impl WindowSearch for NoSearch {
    fn search(&self, _: &[String], _: &Value) -> Result<Value, RestError> {
        Ok(json!({"took": 1, "timed_out": false,
            "hits": {"total": {"value": 0, "relation": "eq"}, "hits": []}}))
    }
}
