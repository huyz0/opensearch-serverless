//! Deprecated path prefixes: a request under an old prefix is served by the
//! route registered under its successor, as OpenSearch plugins keep serving
//! `/_opendistro/...` beside `/_plugins/...`. The successor route's pattern is
//! what the authorizer sees, so one action-table row covers both spellings.

use super::{PathParam, Resolved, RouteError, Router, split};
use crate::method::Method;

/// An old prefix, the prefix that replaced it, and the `Warning` value an
/// answer under the old one carries.
pub(crate) struct LegacyPrefix {
    old: &'static str,
    new: &'static str,
    warning: &'static str,
}

impl Router {
    /// Serves paths under `old` by the routes under `new`, each answer with
    /// `warning` as its `Warning` header. Both prefixes must have the same
    /// number of segments, so path parameters bind at the same positions.
    ///
    /// # Errors
    ///
    /// The prefixes differ in segments, or `old` is already registered.
    pub fn with_legacy_prefix(
        mut self,
        old: &'static str,
        new: &'static str,
        warning: &'static str,
    ) -> Result<Self, RouteError> {
        let segments = |p: &str| split(p).count();
        if segments(old) == 0 || segments(old) != segments(new) {
            return Err(RouteError::BadPattern(old));
        }
        if self.legacy.iter().any(|l| l.old == old) {
            return Err(RouteError::BadPattern(old));
        }
        // ALLOC: startup only; one entry a prefix.
        self.legacy.push(LegacyPrefix { old, new, warning });
        Ok(self)
    }

    /// Resolves `method` on the raw `path`, binding path parameters into
    /// `bound` (cleared first; it never holds more than [`MAX_SEGMENTS`](super::MAX_SEGMENTS)).
    pub(crate) fn resolve<'r>(
        &'r self,
        method: Option<Method>,
        path: &str,
        bound: &mut Vec<PathParam>,
    ) -> Resolved<'r> {
        let found = self.resolve_as(method, path, path, bound);
        if matches!(found, Resolved::Found(_)) {
            return found;
        }
        match self.successor_path(path) {
            Some(successor) => match self.resolve_as(method, &successor, path, bound) {
                Resolved::NotFound => found,
                again => again,
            },
            None => found,
        }
    }

    /// The legacy prefix `path` is under, on whole segments.
    fn legacy_for(&self, path: &str) -> Option<&LegacyPrefix> {
        self.legacy.iter().find(|l| {
            path.strip_prefix(l.old)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    /// `path` with its legacy prefix replaced by the successor's.
    fn successor_path(&self, path: &str) -> Option<String> {
        let l = self.legacy_for(path)?;
        let rest = path.get(l.old.len()..)?;
        // ALLOC: one path a request on a deprecated prefix, the path's length
        // plus at most the difference between the prefixes.
        let mut out = String::with_capacity(l.new.len().saturating_add(rest.len()));
        out.push_str(l.new);
        out.push_str(rest);
        Some(out)
    }

    /// The `Warning` an answer to `path` carries, when it is under a legacy prefix.
    pub(crate) fn deprecation(&self, path: &str) -> Option<&'static str> {
        self.legacy_for(path).map(|l| l.warning)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::Request;
    use crate::response::Response;

    fn ok(_: &mut Request<'_>, _: &mut Response<'_>) -> Result<(), crate::error::RestError> {
        Ok(())
    }

    fn router() -> Router {
        Router::new()
            .route(Method::Get, "/_plugins/_security/api/roles/{name}", &[], ok)
            .and_then(|r| r.route(Method::Get, "/_plugins/_security/authinfo", &[], ok))
            .and_then(|r| {
                r.with_legacy_prefix("/_opendistro/_security", "/_plugins/_security", "w")
            })
            .expect("router")
    }

    #[test]
    fn a_legacy_path_finds_the_successor_route_and_binds_its_own_segments() {
        let r = router();
        let path = "/_opendistro/_security/api/roles/r1";
        let mut bound = Vec::new();
        let Resolved::Found(route) = r.resolve(Some(Method::Get), path, &mut bound) else {
            panic!("not found");
        };
        assert_eq!(route.pattern(), "/_plugins/_security/api/roles/{name}");
        assert_eq!(bound.len(), 1);
        assert_eq!(&path[bound[0].1.clone()], "r1");
        assert_eq!(r.deprecation(path), Some("w"));
        assert_eq!(r.deprecation("/_plugins/_security/authinfo"), None);
    }

    #[test]
    fn only_whole_segments_match_and_other_paths_are_untouched() {
        let r = router();
        let mut bound = Vec::new();
        for path in [
            "/_opendistro/_securityx/authinfo",
            "/_opendistro/_alerting/x",
        ] {
            assert!(matches!(
                r.resolve(Some(Method::Get), path, &mut bound),
                Resolved::NotFound
            ));
            assert_eq!(r.deprecation(path), None, "{path}");
        }
        assert!(matches!(
            r.resolve(
                Some(Method::Post),
                "/_opendistro/_security/authinfo",
                &mut bound
            ),
            Resolved::OtherMethods(_)
        ));
    }

    #[test]
    fn prefixes_must_have_the_same_segments_and_be_registered_once() {
        assert!(Router::new().with_legacy_prefix("/a", "/b/c", "w").is_err());
        assert!(Router::new().with_legacy_prefix("/", "/", "w").is_err());
        let once = Router::new()
            .with_legacy_prefix("/a", "/b", "w")
            .expect("once");
        assert!(once.with_legacy_prefix("/a", "/c", "w").is_err());
    }
}
