//! A check every request passes before its route is looked up: how a node
//! with authentication refuses what carries no valid credentials, even for a
//! path nothing serves.

use std::sync::Arc;

use crate::method::Method;
use crate::tenant::RequestedTenant;

/// What a guard sees of a request: its method, path and credentials.
#[derive(Debug, Clone, Copy)]
pub struct Admission<'a> {
    pub(crate) method: Option<Method>,
    pub(crate) path: &'a str,
    pub(crate) authorization: Option<&'a str>,
    pub(crate) facts: Option<&'a crate::preface::EdgeFacts>,
    pub(crate) tenant: RequestedTenant<'a>,
    pub(crate) query: &'a str,
    pub(crate) proxy: Option<&'a crate::proxy_claims::ProxyClaims<'a>>,
    pub(crate) head: &'a crate::head::Head,
    pub(crate) buf: &'a [u8],
    pub(crate) url_token: Option<&'a str>,
}

impl<'a> Admission<'a> {
    /// The method, or `None` for one this server does not know.
    pub fn method(&self) -> Option<Method> {
        self.method
    }

    /// The raw path, without the query.
    pub fn path(&self) -> &'a str {
        self.path
    }

    /// The verified client-certificate subject a trusted front vouched for.
    pub fn subject(&self) -> Option<&'a str> {
        self.facts.and_then(|f| f.subject.as_deref())
    }

    /// Whether [`Self::subject`] is the certificate's whole subject DN rather than one
    /// attribute's value
    /// ([ADR 0144](../../../docs/adr/0144-a-client-certificate-can-name-its-user-by-the-whole-subject-dn.md)).
    pub fn subject_is_dn(&self) -> bool {
        self.facts
            .is_some_and(|f| f.subject.is_some() && f.subject_dn)
    }

    /// The client's address as the edge saw it; `None` for a connection the edge did not vouch
    /// for.
    pub fn remote_address(&self) -> Option<std::net::SocketAddr> {
        self.facts.map(|f| f.addr)
    }

    /// How the client reached the edge; `None` for a connection the edge did not vouch for.
    pub fn transport(&self) -> Option<crate::preface::Transport> {
        self.facts.map(|f| f.transport)
    }

    /// The `Authorization` header, if any.
    pub fn authorization(&self) -> Option<&'a str> {
        self.authorization
    }

    /// The tenant the request names with its `securitytenant` header.
    pub fn tenant(&self) -> RequestedTenant<'a> {
        self.tenant
    }

    /// The value of query parameter `name`, percent-decoded, the last if repeated as stock
    /// reads it; `None` when absent or when it does not decode.
    pub fn query_param(&self, name: &str) -> Option<std::borrow::Cow<'a, str>> {
        let raw = self.query.split('&').rev().find_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (crate::query::decode_component(key, true).ok()? == name).then_some(value)
        })?;
        crate::query::decode_component(raw, true).ok()
    }

    /// The first value of header `name`, compared case-insensitively, and whether the
    /// request repeats it.
    pub fn header(&self, name: &str) -> (Option<&'a str>, bool) {
        let mut values = self.head.headers(self.buf, name);
        (values.next(), values.next().is_some())
    }

    /// The value of the credential query parameter the router takes out, when the request
    /// sent it (the last, percent-decoded).
    pub fn url_token(&self) -> Option<&'a str> {
        self.url_token
    }

    /// The proxy headers taken out of the request, when a proxy domain is configured.
    pub fn proxy_claims(&self) -> Option<&'a crate::proxy_claims::ProxyClaims<'a>> {
        self.proxy
    }
}

/// A role an identity carries of its own, opaque here: the security layer that made it reads it.
#[derive(Clone)]
pub struct Permissions(Arc<dyn std::any::Any + Send + Sync>);

impl Permissions {
    /// Wraps `role`.
    pub fn new<T: std::any::Any + Send + Sync>(role: T) -> Self {
        Self(Arc::new(role))
    }

    /// The role, if it is a `T`.
    pub fn get<T: std::any::Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl std::fmt::Debug for Permissions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Permissions(..)")
    }
}

impl PartialEq for Permissions {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for Permissions {}

/// Who a request acts as: a name, and for a request a token vouched for the
/// backend roles that token carried. A token identity takes its roles only
/// from those, never from a stored user of the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    name: Arc<str>,
    token_roles: Option<Arc<[String]>>,
    attributes: Arc<[(Box<str>, Box<str>)]>,
    permissions: Option<Permissions>,
    forwarded_for: Option<Option<std::net::SocketAddr>>,
    delegated: bool,
}

impl Identity {
    /// A stored user, whose roles the security snapshot holds.
    pub fn stored(name: Arc<str>) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: None,
            attributes: Arc::new([]),
            permissions: None,
            forwarded_for: None,
            delegated: false,
        })
    }

    /// A user a token vouched for, holding `backend_roles`.
    pub fn token(name: Arc<str>, backend_roles: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: Some(backend_roles.into()),
            attributes: Arc::new([]),
            permissions: None,
            forwarded_for: None,
            delegated: false,
        })
    }

    /// A user a token vouched for, holding `backend_roles`, with the claims stock exposes as
    /// attributes (`attr.jwt.<claim>`).
    pub fn token_with(
        name: Arc<str>,
        backend_roles: Vec<String>,
        attributes: Vec<(Box<str>, Box<str>)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: Some(backend_roles.into()),
            attributes: attributes.into(),
            permissions: None,
            forwarded_for: None,
            delegated: false,
        })
    }

    /// A user a trusted proxy vouched for: its backend roles, its attributes (named as stock
    /// names them, `attr.proxy.<name>`) and the client address the proxy forwarded:
    /// `None` when it forwarded none, `Some(None)` when what it forwarded did not parse.
    pub fn proxied(
        name: Arc<str>,
        backend_roles: Vec<String>,
        attributes: Vec<(Box<str>, Box<str>)>,
        forwarded_for: Option<Option<std::net::SocketAddr>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: Some(backend_roles.into()),
            attributes: attributes.into(),
            permissions: None,
            forwarded_for,
            delegated: false,
        })
    }

    /// A user an on-behalf-of or API token stands for. Such an identity may
    /// not mint another token.
    pub fn delegated(name: Arc<str>, backend_roles: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: Some(backend_roles.into()),
            attributes: Arc::new([]),
            permissions: None,
            forwarded_for: None,
            delegated: true,
        })
    }

    /// Whether a minted token, not a sign-in, vouched for this identity.
    pub fn is_delegated(&self) -> bool {
        self.delegated
    }

    /// An API token's identity: its backend roles and the permission list it was created with.
    pub fn api_token(
        name: Arc<str>,
        backend_roles: Vec<String>,
        permissions: Permissions,
    ) -> Arc<Self> {
        Arc::new(Self {
            name,
            token_roles: Some(backend_roles.into()),
            attributes: Arc::new([]),
            permissions: Some(permissions),
            forwarded_for: None,
            delegated: true,
        })
    }

    /// The role the identity carries of its own, if it carries one.
    pub fn permissions(&self) -> Option<&Permissions> {
        self.permissions.as_ref()
    }

    /// The value of attribute `name`, if the identity carries it.
    pub fn attribute(&self, name: &str) -> Option<&str> {
        self.attributes
            .iter()
            .find(|(n, _)| &**n == name)
            .map(|(_, v)| &**v)
    }

    /// The attributes the identity carries, named as stock names them.
    pub fn attributes(&self) -> &[(Box<str>, Box<str>)] {
        &self.attributes
    }

    /// The names of the attributes the identity carries, in order.
    pub fn attribute_names(&self) -> impl Iterator<Item = &str> {
        self.attributes.iter().map(|(n, _)| &**n)
    }

    /// The client address a trusted proxy forwarded for this identity: `None` when it
    /// forwarded none, `Some(None)` when what it forwarded did not parse.
    pub fn forwarded_for(&self) -> Option<Option<std::net::SocketAddr>> {
        self.forwarded_for
    }

    /// The user's name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The token's backend roles; `None` for a stored user.
    pub fn token_roles(&self) -> Option<&[String]> {
        self.token_roles.as_deref()
    }

    /// This identity with `extra` backend roles after its own, duplicates dropped, at most
    /// `cap` in all; the identity itself when nothing is added or it has no token roles.
    pub fn with_roles(self: &Arc<Self>, extra: &[String], cap: usize) -> Arc<Self> {
        let Some(own) = &self.token_roles else {
            return Arc::clone(self);
        };
        let new = |r: &&String| !own.contains(r);
        if !extra.iter().any(|r| new(&r)) || own.len() >= cap {
            return Arc::clone(self);
        }
        // ALLOC: at most `cap` role names, once a request for a looked-up user.
        let mut roles = own.to_vec();
        for role in extra {
            if roles.len() >= cap {
                break;
            }
            if !roles.contains(role) {
                roles.push(role.clone());
            }
        }
        Arc::new(Self {
            name: Arc::clone(&self.name),
            token_roles: Some(roles.into()),
            attributes: Arc::clone(&self.attributes),
            permissions: self.permissions.clone(),
            forwarded_for: self.forwarded_for,
            delegated: self.delegated,
        })
    }
}

/// A refusal: sent as it is, in place of the route's answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Denial {
    /// The HTTP status.
    pub status: u16,
    /// The `Content-Type` of the body.
    pub content_type: &'static str,
    /// The body.
    pub body: String,
    /// A `WWW-Authenticate` challenge to send with it.
    pub challenge: Option<std::borrow::Cow<'static, str>>,
}

/// What a guard decides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Serve the request; the identity, when there is one, is who it acts as.
    Allow(Option<Arc<Identity>>),
    /// Refuse it.
    Deny(Denial),
}

/// Admits or refuses every request, whether or not a route matches it.
pub trait Guard: Send + Sync {
    /// Decides for one request.
    fn admit(&self, req: &Admission<'_>) -> Verdict;
}
