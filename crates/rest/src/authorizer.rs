//! A check a request passes once its route is found and before anything of
//! it is read: how a node with authorization refuses what a user may not do.

use std::borrow::Cow;

use crate::guard::{Denial, Identity};
use crate::method::Method;
use crate::query::decode_component;
use crate::router::PathParam;
use crate::tenant::RequestedTenant;

/// What an authorizer sees of a request that found its route.
#[derive(Debug, Clone, Copy)]
pub struct Authorization<'a> {
    pub(crate) identity: Option<&'a Identity>,
    pub(crate) method: Option<Method>,
    pub(crate) pattern: &'static str,
    pub(crate) prefix: bool,
    pub(crate) path: &'a str,
    pub(crate) params: &'a [PathParam],
    pub(crate) tenant: RequestedTenant<'a>,
    pub(crate) remote: Option<std::net::SocketAddr>,
}

impl<'a> Authorization<'a> {
    /// Who the request acts as, as the guard said; none when no guard ran.
    pub fn principal(&self) -> Option<&'a str> {
        self.identity.map(Identity::name)
    }

    /// The client's address: a trusted proxy's forwarded one for the identity, else the one
    /// the edge vouched for.
    pub fn remote_address(&self) -> Option<std::net::SocketAddr> {
        match self.identity.and_then(Identity::forwarded_for) {
            Some(forwarded) => forwarded,
            None => self.remote,
        }
    }

    /// Original TCP endpoint from the authenticated edge preface, before identity forwarding.
    #[must_use]
    pub fn edge_peer(&self) -> Option<std::net::SocketAddr> {
        self.remote
    }

    /// Who the request acts as, with the roles a token carried.
    pub fn identity(&self) -> Option<&'a Identity> {
        self.identity
    }

    /// The tenant the request names with its `securitytenant` header.
    pub fn tenant(&self) -> RequestedTenant<'a> {
        self.tenant
    }

    /// The request path, without the query.
    pub fn path(&self) -> &'a str {
        self.path
    }

    /// The method, or `None` for one this server does not know.
    pub fn method(&self) -> Option<Method> {
        self.method
    }

    /// The route's pattern as registered; a prefix route's prefix.
    pub fn pattern(&self) -> &'static str {
        self.pattern
    }

    /// Whether the route is a prefix route, which takes any method and path
    /// under its prefix.
    pub fn is_prefix(&self) -> bool {
        self.prefix
    }

    /// The path parameter `name`, percent-decoded as the handler will read
    /// it: `None` when the route has no such parameter, and `Some(None)`
    /// when its bytes do not decode.
    pub fn path_param(&self, name: &str) -> Option<Option<Cow<'a, str>>> {
        self.params
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, r)| decode_component(&self.path[r.clone()], false).ok())
    }
}

/// A resource held through the last response write. False stops the stream.
pub type RequestPermit = Box<dyn Fn() -> bool>;

/// Additional deployment policy after authentication and route resolution.
pub trait RequestGate: Send + Sync {
    /// Register this operation or refuse before dispatch. The permit must
    /// remain alive through the final response write.
    ///
    /// # Errors
    /// Authorization denied or coordination unavailable.
    fn enter(
        &self,
        request: &Authorization<'_>,
        authorization: Option<&str>,
    ) -> Result<Option<RequestPermit>, Denial>;
}

/// Decides, for each request that found a route, whether it may run.
pub trait Authorizer: Send + Sync {
    /// `None` lets the request run; a [`Denial`] is sent in its place.
    fn authorize(&self, req: &Authorization<'_>) -> Option<Denial>;
}
