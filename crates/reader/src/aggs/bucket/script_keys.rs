//! A `terms` over a script with string keys, the answer of a script without a
//! `value_type` or with `string` (`ValuesSource.Bytes.Script` and
//! `MapStringTermsAggregator` at OpenSearch 3.10.0): each value the script
//! gives a document is written as `String.valueOf` writes it, and a value a
//! document gives twice counts it once.
//!
//! The engine counts numbers, so each distinct key is given an id the first
//! time a document gives it, and the engine's numeric `terms` keeps every id
//! as `MapStringTermsAggregator` keeps every key. Once the shard is
//! collected, [`convert`](super::script_keys_convert::convert) writes the
//! keys back and keeps the best `shard_size` by the request's order, so the
//! shard answers a keyword `terms`, which merges across shards by key.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use lucene_aggs::bucket_aggs::{AggNode, ScriptValues, ScriptValuesSource, TermsOrder};
use lucene_engine::painless_score::{Leaf, PainlessAggValues, ScriptScores, Spec, scripts};
use lucene_engine::query_blob::Cursor;
use lucene_painless::api::doc::DocValues;
use lucene_painless::value::Value;
use lucene_search::directory_reader::SegmentReader;

use crate::aggs::bucket::BUCKET_LIMIT;
use crate::aggs::metric::MetricAgg;
use crate::failure::Failure;
use crate::mapping::Mapping;
use crate::search::ShardError;

/// The most bytes the distinct keys of one aggregation hold together on a shard.
pub const MAX_KEY_BYTES: usize = 1 << 20;

/// The most distinct keys one such `terms` holds on a shard.
pub const MAX_KEYS: usize = 8_192;

/// The most distinct keys one such `terms` with sub-aggregations holds on a
/// shard: each key holds a set of sub-aggregation states until the cut.
pub const MAX_KEYS_WITH_SUBS: usize = 1_024;

/// What each key costs beyond its text: its entries by id and by text, the
/// engine's bucket, and the shard's ranking of it.
const PER_KEY_BYTES: usize = 192;

/// The most distinct keys `agg` holds on a shard.
pub fn max_keys(agg: &MetricAgg) -> usize {
    if agg.subs.is_empty() {
        MAX_KEYS
    } else {
        MAX_KEYS_WITH_SUBS
    }
}

/// The most keys `agg` makes on `shard`, under one parent bucket: no more
/// than it holds, and no more than the documents that can give one, each read
/// as giving one value as a field's metadata counts them.
pub fn buckets<S: oss_blob::BlobStore + 'static>(
    shard: &crate::OpenShard<S>,
    agg: &MetricAgg,
) -> usize {
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(usize::MAX);
    max_keys(agg).min(docs)
}

/// What a shard reserves for the keys of `agg`: each key's entries, and its
/// text three times (by id, by text, and as the shard's answer).
pub fn state_bytes(agg: &MetricAgg) -> usize {
    max_keys(agg)
        .saturating_mul(PER_KEY_BYTES)
        .saturating_add(MAX_KEY_BYTES.saturating_mul(3))
}

/// The keys of one such `terms`, by id; shared by every segment's run of
/// one shard search.
pub struct ScriptKeys {
    inner: Mutex<Interner>,
    limit: usize,
}

impl Default for ScriptKeys {
    fn default() -> Self {
        Self::with_limit(MAX_KEYS)
    }
}

#[derive(Default)]
struct Interner {
    ids: HashMap<String, i64>,
    keys: Vec<String>,
    bytes: usize,
}

impl std::fmt::Debug for ScriptKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptKeys")
    }
}

/// The keys are collection state, not part of the request: two requests
/// that ask the same are equal whatever their keys hold.
impl PartialEq for ScriptKeys {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl ScriptKeys {
    /// No keys yet, at most `limit` of them.
    pub fn with_limit(limit: usize) -> Self {
        Self {
            inner: Mutex::default(),
            limit,
        }
    }

    /// The id of `key`, given now if it has none. Past the limit, the
    /// shard has made too many buckets; past [`MAX_KEY_BYTES`], its keys are
    /// too large.
    pub(crate) fn id(&self, key: String) -> lucene_search::Result<i64> {
        let mut keys = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(&id) = keys.ids.get(&key) {
            return Ok(id);
        }
        let made = keys.keys.len();
        if made >= self.limit {
            return Err(lucene_search::Error::TooManyBuckets(
                made.saturating_add(1),
                self.limit,
            ));
        }
        let bytes = keys.bytes.saturating_add(key.len());
        if bytes > MAX_KEY_BYTES {
            // ALLOC: error path; one message.
            return Err(lucene_search::Error::AggregationExecution(format!(
                "the keys of a [terms] script are over {MAX_KEY_BYTES} bytes on this shard"
            )));
        }
        let id = i64::try_from(made).unwrap_or(i64::MAX);
        keys.bytes = bytes;
        // ALLOC: one copy a distinct key, within MAX_KEY_BYTES and the limit.
        keys.keys.push(key.clone());
        keys.ids.insert(key, id);
        Ok(id)
    }

    /// The key of `id`.
    pub fn key(&self, id: i64) -> Option<String> {
        let keys = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let at = usize::try_from(id).ok()?;
        // ALLOC: one key a bucket the engine kept, within the limit and MAX_KEY_BYTES.
        keys.keys.get(at).cloned()
    }
}

/// `aggs` with fresh keys for each `terms` over a script with string keys, so
/// each shard search counts its own; `aggs` itself when it has none.
pub fn fresh(aggs: &[MetricAgg]) -> std::borrow::Cow<'_, [MetricAgg]> {
    fn any(aggs: &[MetricAgg]) -> bool {
        aggs.iter().any(|a| a.script_keys.is_some() || any(&a.subs))
    }
    fn renew(aggs: &mut [MetricAgg]) {
        for agg in aggs {
            if agg.script_keys.is_some() {
                // ALLOC: one set of keys such a `terms`, bounded by `state_bytes`.
                agg.script_keys = Some(Arc::new(ScriptKeys::with_limit(max_keys(agg))));
            }
            renew(&mut agg.subs);
        }
    }
    if !any(aggs) {
        return std::borrow::Cow::Borrowed(aggs);
    }
    // ALLOC: one copy of the request's aggregations, bounded by the request's.
    let mut own = aggs.to_vec();
    renew(&mut own);
    std::borrow::Cow::Owned(own)
}

/// Whether `agg` is a `terms` over a script with string keys.
pub fn is(agg: &MetricAgg) -> bool {
    agg.script_keys.is_some()
}

/// Gives `node`, the engine's numeric `terms` for `agg`, the ids of its
/// script's keys, and has it keep every bucket by id for the shard to order
/// and cut.
pub(crate) fn fill(
    node: &mut AggNode,
    agg: &MetricAgg,
    mapping: &Mapping,
) -> Result<(), ShardError> {
    let (
        Some(keys),
        Some(script),
        AggNode::NumericTerms {
            script: slot,
            shard_size,
            order,
            ..
        },
    ) = (agg.script_keys.as_ref(), agg.script.as_deref(), node)
    else {
        return Ok(());
    };
    let blob = crate::dsl::queries::function_score_painless::encode(mapping, script, 5).map_err(
        |failure| ShardError {
            status: 400,
            failure,
        },
    )?;
    let values = PainlessAggValues::decode(&mut Cursor::new(&blob), false, None).map_err(|_| {
        ShardError {
            status: 400,
            failure: Failure::plain("script_exception", "the script could not be set up"),
        }
    })?;
    *slot = Some(Arc::new(KeyIds {
        spec: values.0,
        keys: Arc::clone(keys),
    }));
    *shard_size = BUCKET_LIMIT;
    *order = TermsOrder::KeyAsc;
    Ok(())
}

/// The ids of a script's keys, as the engine's values.
#[derive(Debug)]
struct KeyIds {
    spec: Arc<Spec>,
    keys: Arc<ScriptKeys>,
}

impl ScriptValuesSource for KeyIds {
    fn open<'a>(
        &self,
        reader: &'a SegmentReader,
    ) -> lucene_search::Result<Box<dyn ScriptValues + 'a>> {
        let scores = scripts(&self.spec, reader, Leaf::Base(reader.doc_base), None)?;
        // ALLOC: one run a segment an aggregation, freed with the segment's pass.
        Ok(Box::new(SegmentIds {
            scores,
            keys: Arc::clone(&self.keys),
        }))
    }
}

/// [`KeyIds`] on one segment.
struct SegmentIds<'c> {
    scores: ScriptScores<'c>,
    keys: Arc<ScriptKeys>,
}

impl SegmentIds<'_> {
    fn push(&self, item: &Value, out: &mut Vec<i64>) -> lucene_search::Result<()> {
        // `ScriptBytesValues.set`: a null element is the empty key.
        let key = if matches!(item, Value::Null) {
            // ALLOC: empty.
            String::new()
        } else {
            // ALLOC: one key a value, within Painless' string limit; kept only when new.
            item.java_to_string()
        };
        let id = self.keys.id(key)?;
        // ALLOC: the engine's per-document buffer, one id a value.
        out.push(id);
        Ok(())
    }
}

impl ScriptValues for SegmentIds<'_> {
    fn values(&mut self, doc: i32, out: &mut Vec<i64>) -> lucene_search::Result<()> {
        self.scores.env.doc = doc;
        self.scores.env.agg_value = Value::Null;
        let value = self.scores.run_object()?;
        let from = out.len();
        // As `ScriptBytesValues` reads a result: each element of an array or
        // collection, or the value itself.
        match &value {
            Value::List(l) => {
                for item in &l.borrow().items {
                    self.push(item, out)?;
                }
            }
            Value::Set(s) => {
                for (item, _) in s.borrow().map.iter() {
                    self.push(item, out)?;
                }
            }
            Value::Array(a) => {
                for item in &a.borrow().items {
                    self.push(item, out)?;
                }
            }
            Value::Object(o) => match o.as_any().downcast_ref::<DocValues>() {
                Some(d) => {
                    for item in &d.items {
                        self.push(item, out)?;
                    }
                }
                None => self.push(&value, out)?,
            },
            // A null result is no value.
            Value::Null => {}
            _ => self.push(&value, out)?,
        }
        if let Some(added) = out.get_mut(from..) {
            added.sort_unstable();
        }
        Ok(())
    }

    fn mapped(
        &mut self,
        doc: i32,
        _inputs: &[f64],
        out: &mut Vec<i64>,
    ) -> lucene_search::Result<()> {
        self.values(doc, out)
    }
}

#[cfg(test)]
#[path = "script_keys_tests.rs"]
mod tests;
