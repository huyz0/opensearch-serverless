//! REST retrieval of stored features, sets, and models.

use oss_meta::MetaError;
use oss_rest::{Request, Response, RestError};
use serde_json::{Value, json};

use super::{JSON, LtrService, Object, bad, failed, index_name, missing, objects};

impl LtrService {
    fn read_exported(
        &self,
        store: &str,
        object: Object,
        name: &str,
        buffers: (&mut [u8], &mut [u8]),
        req: &mut Request<'_>,
    ) -> Result<Option<Value>, RestError> {
        let found = self.read(store, object, name, buffers, |n| req.body().reserve(n))?;
        if object == Object::Model {
            found
                .map(|source| objects::export_model(source, |n| req.body().reserve(n)))
                .transpose()
        } else {
            Ok(found)
        }
    }

    /// `GET /_ltr/_featureset/{name}` and `/_ltr/_model/{name}`.
    pub(crate) fn get(
        &self,
        object: Object,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (store, name) = (Self::store_of(req)?, Self::name_of(req)?);
        let mut marker = self.marker(req, 0)?;
        if object == Object::Feature {
            self.require_store(&store, &mut marker)?;
        }
        let mut doc = self.doc_buffer(req, object)?;
        let found = self.read_exported(&store, object, &name, (&mut marker, &mut doc), req)?;
        let id = Self::id(object, &name);
        let (status, body) = match found {
            Some(source) => (
                200,
                json!({"_index": index_name(&store), "_id": id, "found": true, "_source": source}),
            ),
            None => (
                404,
                json!({"_index": index_name(&store), "_id": id, "found": false}),
            ),
        };
        resp.send(status, JSON, body.to_string().as_bytes())
    }

    /// `GET /_ltr/_featureset` and `/_ltr/_model`: a page of the objects in
    /// name order, optionally those with a `prefix`.
    pub(crate) fn page(
        &self,
        object: Object,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let store = Self::store_of(req)?;
        let prefix = req
            .param("prefix")
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default();
        let number = |name: &str, default: usize| -> Result<usize, RestError> {
            req.param(name).map_or(Ok(default), |v| {
                v.parse::<usize>()
                    .map_err(|_| bad(format!("[{name}] must be a number")))
            })
        };
        let (from, size) = (number("from", 0)?, number("size", 20)?.min(100));
        let mut marker = self.marker(req, 0)?;
        if object == Object::Feature {
            self.require_store(&store, &mut marker)?;
        }
        let names = match self.set(&store, object)?.names(&mut marker) {
            Ok(n) => n,
            Err(MetaError::NoSuchSet) => return Err(missing(&store)),
            Err(e) => return Err(failed(&e)),
        };
        let matching: Vec<&String> = names.iter().filter(|n| n.starts_with(&prefix)).collect();
        let mut doc = self.doc_buffer(req, object)?;
        // ALLOC: one entry per hit, at most the page size, 100.
        let mut hits = Vec::new();
        for name in matching.iter().skip(from).take(size) {
            if let Some(source) =
                self.read_exported(&store, object, name, (&mut marker, &mut doc), req)?
            {
                hits.push(json!({"_index": index_name(&store), "_id": Self::id(object, name), "_score": 1.0, "_source": source}));
            }
        }
        let body = json!({"took": 0, "timed_out": false, "hits": {
            "total": {"value": matching.len(), "relation": "eq"}, "max_score": 1.0, "hits": hits}});
        resp.send(200, JSON, body.to_string().as_bytes())
    }
}
