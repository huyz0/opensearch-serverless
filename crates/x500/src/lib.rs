//! Certificate subject names printed exactly as Java prints them: `rfc2253` as
//! `X500Principal.getName()` does, `principal` as the security plugin's
//! `DefaultPrincipalExtractor` does. Recorded Java output pins both
//! (`fixtures/x500-names/`).

pub mod principal;
pub mod rfc2253;
