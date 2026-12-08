//! `POST /_ltr[/{store}]/_featureset/{name}/_addfeatures/{query}`: the stored
//! features whose names match `query` join the feature set.

use oss_meta::MetaError;
use oss_rest::{Request, Response, RestError};
use serde_json::Value;

use super::objects::{self, FeatureSet};
use super::{LtrService, Object, bad, failed, missing};
use crate::route_util::refuse;

/// The query parameters this route takes besides the store routes' own.
pub(super) const PARAMS: &[&str] = &[
    "merge",
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
];

/// Whether `name` matches `query`: a trailing `*` is a prefix, else the name.
fn matches(query: &str, name: &str) -> bool {
    match query.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == query,
    }
}

impl LtrService {
    /// Copies the stored features named by the request's `query` into the
    /// set, made when absent. A name already in the set is a 400, or is
    /// replaced with `merge=true`.
    pub(crate) fn add_stored_features(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let (store, name) = (Self::store_of(req)?, Self::name_of(req)?);
        let query = req
            .path_param("query")
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| bad("a feature name query is required"))?;
        let merge = match req.param("merge").as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(other) => {
                return Err(bad(format!(
                    "Failed to parse value [{other}] as only [true] or [false] are allowed."
                )));
            }
        };
        let mut marker = self.marker(req, 0)?;
        self.require_store(&store, &mut marker)?;
        let stored = match self.set(&store, Object::Feature)?.names(&mut marker) {
            Ok(n) => n,
            Err(MetaError::NoSuchSet) => return Err(missing(&store)),
            Err(e) => return Err(failed(&e)),
        };
        let chosen: Vec<&String> = stored.iter().filter(|n| matches(&query, n)).collect();
        if chosen.is_empty() {
            return Err(refuse(
                404,
                "resource_not_found_exception",
                // ALLOC: error path; one message.
                format!("no stored feature matches [{query}]"),
            ));
        }
        let mut doc = self.doc_buffer(req, Object::Feature)?;
        // ALLOC: one feature per match, at most the store's feature cap.
        let mut added: Vec<Value> = Vec::new();
        for feature in chosen {
            if let Some(source) = self.read(
                &store,
                Object::Feature,
                feature,
                (&mut marker, &mut doc),
                |n| req.body().reserve(n),
            )? && let Some(f) = source.get("feature")
            {
                added.push(f.clone());
            }
        }
        let mut set = match self.read(
            &store,
            Object::FeatureSet,
            &name,
            (&mut marker, &mut doc),
            |n| req.body().reserve(n),
        )? {
            Some(stored) => FeatureSet::from_stored(&stored).map_err(bad)?,
            // ALLOC: one name, once.
            None => FeatureSet {
                name: name.clone(),
                features: Vec::new(),
            },
        };
        for feature in added {
            match set
                .features
                .iter()
                .position(|f| f["name"] == feature["name"])
            {
                Some(at) if merge => {
                    if let Some(slot) = set.features.get_mut(at) {
                        *slot = feature;
                    }
                }
                Some(_) => {
                    return Err(bad(format!(
                        "feature {} is already in the set [{name}]",
                        feature["name"]
                    )));
                }
                None => set.features.push(feature),
            }
        }
        if set.features.len() > oss_reader::ltr::MAX_FEATURES {
            return Err(bad("a feature set holds at most 10000 features"));
        }
        objects::check_derived(&set.features).map_err(bad)?;
        self.store_doc(
            Object::FeatureSet,
            &store,
            &name,
            &set.stored(),
            &mut marker,
            resp,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::matches;

    #[test]
    fn a_trailing_star_is_a_prefix_and_a_plain_query_is_the_name() {
        assert!(matches("ti*", "title"));
        assert!(matches("*", "anything"));
        assert!(!matches("ti*", "views"));
        assert!(matches("title", "title"));
        assert!(!matches("title", "titles"));
    }
}
