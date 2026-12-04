//! `GET /_plugins/_query/settings`: the SQL plugin's settings as stock names
//! them, read from this node's switches and limits
//! (docs/specs/sql-query-settings/SPEC.md).

use oss_rest::{JSON, Request, Response, RestError};

use super::SqlService;

impl SqlService {
    /// The settings read: `plugins.sql.enabled`, `plugins.ppl.enabled` and
    /// `plugins.query.size_limit`, under `persistent`.
    pub(super) fn settings(
        &self,
        _: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = format!(
            "{{\"persistent\":{{\"plugins\":{{\"sql\":{{\"enabled\":{}}},\
             \"ppl\":{{\"enabled\":{}}},\"query\":{{\"size_limit\":{}}}}}}},\"transient\":{{}}}}",
            self.enabled(false),
            self.enabled(true),
            self.limits.size_limit
        );
        resp.send(200, JSON, body.as_bytes())
    }
}
