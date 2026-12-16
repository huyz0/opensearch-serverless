//! SAML 2.0 sign-in as stock's `HTTPSamlAuthenticator` offers it (docs/adr/0146): an IdP's signed
//! response is exchanged at `_plugins/_security/api/authtoken` for an HS512 token, which then
//! authenticates like any bearer token. Checks are local: the IdP metadata is fetched in the
//! background, never on a request.

pub mod conditions;
pub mod exchange;
pub mod live;
pub mod metadata;
pub mod request;
pub mod response;
pub mod service;
pub mod settings;
pub mod slot;
#[cfg(test)]
pub(crate) mod test_idp;
pub mod token;
