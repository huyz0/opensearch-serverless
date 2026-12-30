//! A routed request, as a handler sees it.
//!
//! The path, query string and headers borrow the worker's head buffer, so
//! reading them allocates nothing unless a value carries percent-escapes.
//! The body streams; see [`Body`].

use std::borrow::Cow;
use std::sync::Arc;

use crate::body::Body;
use crate::checks::check_allowed;
use crate::error::RestError;
use crate::guard::Identity;
use crate::head::Head;
use crate::method::Method;
use crate::query::{QueryParams, decode_component};
use crate::router::{PathParam, Route};
use crate::tenant::RequestedTenant;

/// A path parameter a handler renamed, and what it stood for when it resolved one.
#[derive(Debug)]
pub(crate) struct Renamed {
    name: &'static str,
    value: String,
    from: Option<String>,
}

/// One request.
#[derive(Debug)]
pub struct Request<'a> {
    pub(crate) method: Method,
    pub(crate) route: &'a Route,
    pub(crate) path: &'a str,
    pub(crate) query: &'a str,
    pub(crate) params: &'a QueryParams,
    pub(crate) path_params: &'a [PathParam],
    pub(crate) head: &'a Head,
    pub(crate) principal: Option<Arc<Identity>>,
    pub(crate) head_buf: &'a [u8],
    pub(crate) body: Body<'a>,
    pub(crate) renamed: Option<Renamed>,
    pub(crate) index_map: Option<crate::namespace::Held>,
    pub(crate) item_place: Option<crate::namespace::Placer>,
    pub(crate) remote: Option<std::net::SocketAddr>,
}

impl<'a> Request<'a> {
    /// The method.
    pub fn method(&self) -> Method {
        self.method
    }

    /// The raw path, before percent-decoding, without the query string.
    pub fn raw_path(&self) -> &'a str {
        self.path
    }

    /// A path parameter bound by the route's `{name}`, percent-decoded.
    /// Decoding was checked when the request was routed.
    pub fn path_param(&self, name: &str) -> Option<Cow<'a, str>> {
        if let Some(renamed) = &self.renamed
            && renamed.name == name
        {
            // ALLOC: one name a renamed request.
            return Some(Cow::Owned(renamed.value.clone()));
        }
        let path = self.path;
        let raw = self
            .path_params
            .iter()
            .find(|(n, _)| *n == name)
            .and_then(|(_, r)| decode_component(&path[r.clone()], false).ok())?;
        match (&self.index_map, name) {
            // A name the map refuses is never handed on unmapped: the hook
            // refused such requests before the handler ran, so none is left.
            (Some(map), "index") => Some(match map.map(&raw) {
                Ok(Cow::Borrowed(_)) | Err(_) => raw,
                // ALLOC: one mapped name a request.
                Ok(Cow::Owned(mapped)) => Cow::Owned(mapped),
            }),
            _ => Some(raw),
        }
    }

    /// Reads the index names this request carries through `map` from now on:
    /// [`Request::path_param`] for `index` and [`Request::map_index`].
    pub fn set_index_map(&mut self, map: crate::namespace::Held) {
        self.index_map = Some(map);
    }

    /// Whether an item of this request may name `name` here: `Ok` when the
    /// router places no items.
    ///
    /// # Errors
    ///
    /// The item's refusal and its status.
    pub fn place_item(&self, name: &str) -> Result<(), (u16, crate::error::Exception)> {
        self.item_place.as_ref().map_or(Ok(()), |p| p.place(name))
    }

    /// The tag a continuation id made for this request carries
    /// ([`crate::ItemPlace::tag`]); `None` when the router places nothing.
    pub fn continuation_tag(&self) -> Option<String> {
        self.item_place.as_ref().and_then(|p| p.tag())
    }

    /// Where the continuation tagged `tag` this request names is served:
    /// an untagged one, or one on a router that places nothing, is served
    /// here.
    ///
    /// # Errors
    ///
    /// As [`crate::ItemPlace::continued`].
    pub fn continued(
        &self,
        tag: Option<&str>,
    ) -> Result<crate::namespace::Continued, crate::error::RestError> {
        match (tag, &self.item_place) {
            (Some(tag), Some(place)) => place.continued(self, tag),
            _ => Ok(crate::namespace::Continued::Here),
        }
    }

    /// Sends this request, its body already read as `body`, to the
    /// serverless cluster `tag` names ([`crate::ItemPlace::send_on`]).
    ///
    /// # Errors
    ///
    /// As [`crate::ItemPlace::send_on`]; a router that places nothing
    /// sends nothing (`400`).
    pub fn send_on(
        &mut self,
        resp: &mut crate::response::Response<'_>,
        tag: &str,
        body: Vec<u8>,
    ) -> Result<(), crate::error::RestError> {
        let Some(place) = self.item_place.clone() else {
            return Err(crate::error::RestError::illegal_argument(
                "this node sends no request to another serverless cluster",
            ));
        };
        place.send_on(self, resp, tag, body)
    }

    /// The other serverless clusters a listing of every continuation asks
    /// ([`crate::ItemPlace::others`]).
    ///
    /// # Errors
    ///
    /// As [`crate::ItemPlace::others`].
    pub fn other_clusters(&self) -> Result<Vec<String>, crate::error::RestError> {
        self.item_place
            .as_ref()
            // ALLOC: empty without a placement; no allocation.
            .map_or_else(|| Ok(Vec::new()), |p| p.others(self))
    }

    /// Asks the serverless cluster `tag` names a question on this request's
    /// behalf ([`crate::ItemPlace::ask`]).
    ///
    /// # Errors
    ///
    /// As [`crate::ItemPlace::ask`]; a router that places nothing asks
    /// nothing (`400`).
    pub fn ask_cluster(
        &mut self,
        tag: &str,
        question: (crate::method::Method, &str, &[u8]),
    ) -> Result<crate::namespace::Asked, crate::error::RestError> {
        let Some(place) = self.item_place.clone() else {
            return Err(crate::error::RestError::illegal_argument(
                "this node sends no request to another serverless cluster",
            ));
        };
        place.ask(self, tag, question)
    }

    /// The item placement set on this request, to carry into a reader that
    /// holds the body.
    pub fn item_place(&self) -> Option<crate::namespace::Placer> {
        self.item_place.clone()
    }

    /// The map set on this request, to carry into a reader that holds the body.
    pub fn index_map(&self) -> Option<crate::namespace::Held> {
        self.index_map.clone()
    }

    /// The route's pattern as registered; a prefix route's prefix.
    pub fn route_pattern(&self) -> &'static str {
        self.route.pattern()
    }

    /// Every path parameter as its name and decoded value, as a handler reads
    /// it but before any namespace maps it.
    pub fn raw_path_params(&self) -> impl Iterator<Item = (&'static str, Cow<'a, str>)> + '_ {
        let path = self.path;
        self.path_params.iter().filter_map(move |(n, r)| {
            decode_component(&path[r.clone()], false)
                .ok()
                .map(|v| (*n, v))
        })
    }

    /// The name `name` stands for in this request: itself when no namespace
    /// is set. Every reader of an index name in a body goes through here.
    ///
    /// # Errors
    ///
    /// The namespace's refusal of the name.
    pub fn map_index<'n>(&self, name: &'n str) -> Result<Cow<'n, str>, crate::error::RestError> {
        match &self.index_map {
            Some(map) => map.map(name),
            None => Ok(Cow::Borrowed(name)),
        }
    }

    /// Makes [`Request::path_param`] answer `value` for `name`, as when the
    /// path had named it: a name that stands for another, resolved.
    pub fn rename_path_param(&mut self, name: &'static str, value: String) {
        self.renamed = Some(Renamed {
            name,
            value,
            from: None,
        });
    }

    /// [`Self::rename_path_param`] for an alias resolved to its one index:
    /// `from` is the name the request gave, which [`Self::resolved_from`] keeps.
    pub fn rename_path_param_from(&mut self, name: &'static str, value: String, from: String) {
        self.renamed = Some(Renamed {
            name,
            value,
            from: Some(from),
        });
    }

    /// The name the request gave for what a resolving rename stands for: an
    /// alias before its index; none when nothing was resolved.
    pub fn resolved_from(&self) -> Option<&str> {
        self.renamed.as_ref()?.from.as_deref()
    }

    /// A query parameter, percent-decoded; the last one wins when repeated.
    pub fn param(&self, name: &str) -> Option<Cow<'a, str>> {
        self.params.get(self.query, name)
    }

    /// Checks the route's declared query parameters after excluding the ones
    /// that do not apply to this request.
    ///
    /// # Errors
    ///
    /// A 400 naming all the unknown and excluded parameters supplied.
    pub fn check_query_params(&self, excluded: &[&str]) -> Result<(), RestError> {
        check_allowed(self.params, self.route, self.path, self.query, excluded)
    }

    /// Who the request acts as, when a guard admitted it with a name.
    pub fn principal(&self) -> Option<&str> {
        self.principal.as_deref().map(Identity::name)
    }

    /// Who the request acts as, with the roles a token carried.
    pub fn identity(&self) -> Option<&Identity> {
        self.principal.as_deref()
    }

    /// The client's address: the one a trusted proxy forwarded for the identity, else the one
    /// the edge vouched for; `None` when neither did.
    pub fn remote_address(&self) -> Option<std::net::SocketAddr> {
        match self.principal.as_deref().and_then(Identity::forwarded_for) {
            Some(forwarded) => forwarded,
            None => self.remote,
        }
    }

    /// The first value of a header, compared case-insensitively.
    pub fn header(&self, name: &str) -> Option<&'a str> {
        self.head.header(self.head_buf, name)
    }

    /// Every header as a name and value, in the order sent.
    pub fn headers(&self) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.head.all(self.head_buf)
    }

    /// The tenant named by the raw `securitytenant` headers, using the same
    /// duplicate, encoding and length checks as admission and authorization.
    pub fn tenant(&self) -> RequestedTenant<'a> {
        let mut values = self.head.raw_values(self.head_buf, "securitytenant");
        match (values.next(), values.next()) {
            (None, _) => RequestedTenant::Absent,
            (Some(one), None) => crate::tenant::requested(&[one]),
            (Some(one), Some(two)) => crate::tenant::requested(&[one, two]),
        }
    }

    /// The raw query string, without the `?`.
    pub fn raw_query(&self) -> &'a str {
        self.query
    }

    /// The body.
    pub fn body(&mut self) -> &mut Body<'a> {
        &mut self.body
    }
}
