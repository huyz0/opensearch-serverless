//! Creating an index that is not there yet, for a plugin route that writes
//! to a named index.

use oss_coordinator::indices::admin::check_name;
use oss_coordinator::indices::create::parse;
use oss_meta::Target;
use oss_rest::{Request, RestError};
use serde_json::json;

use super::{IndexService, refusal, refuse};

impl IndexService {
    /// Creates `index` with `field` mapped as a `geo_point` when no index or
    /// alias has that name; true when it was created. An existing index is
    /// left as it is.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a lookup that fails, or the create's own refusal.
    pub(crate) fn ensure_geo_point(
        &self,
        req: &mut Request<'_>,
        index: &str,
        field: &str,
    ) -> Result<bool, RestError> {
        let body = json!({"mappings": {"properties": {field: {"type": "geo_point"}}}});
        self.ensure_index(req, index, &body)
    }

    /// Creates `index` as `body` says (mappings and settings, as a create takes them) when
    /// no index or alias has that name; true when it was created. An existing index is left
    /// as it is.
    ///
    /// # Errors
    ///
    /// A name that is not valid, a lookup that fails, or the create's own refusal.
    pub(crate) fn ensure_index(
        &self,
        req: &mut Request<'_>,
        index: &str,
        body: &serde_json::Value,
    ) -> Result<bool, RestError> {
        check_name(index, true).map_err(refusal)?;
        // ALLOC: one read buffer a request, the descriptor budget.
        let mut buf = vec![0u8; self.buffer_bytes];
        let held = self
            .descriptors
            .resolve(index, &mut buf)
            .map_err(|e| refuse(500, "index_lookup_failure", e.to_string()))?;
        if !matches!(held.target, Target::Absent) {
            return Ok(false);
        }
        let asked = parse(1, Some(body.to_string().as_bytes())).map_err(refusal)?;
        self.create_asked(req, index, asked)?;
        Ok(true)
    }
}
