//! The roles a node binary can serve, and which this build has.

/// A role a node can serve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Serves searches from published segments (`reader` feature).
    Reader,
    /// Makes writes durable and publishes segments (`writer` feature).
    Writer,
    /// Routes, fans out and reduces requests (`coordinator` feature).
    Coordinator,
}

impl Role {
    /// The role's name, as used in configuration and logs.
    pub const fn name(self) -> &'static str {
        match self {
            Role::Reader => "reader",
            Role::Writer => "writer",
            Role::Coordinator => "coordinator",
        }
    }
}

/// Whether this build runs a route node's divert to a stock cluster and
/// its health check: a build with every role (ADR 0218 section 9). Read
/// only by the boot, which builds with the reader and writer.
#[cfg(all(feature = "reader", feature = "writer"))]
pub const ROUTES_STOCK: bool = cfg!(all(
    feature = "reader",
    feature = "writer",
    feature = "coordinator"
));

/// The roles this binary was built with, in a fixed order.
pub fn enabled_roles() -> Vec<Role> {
    let mut roles = Vec::with_capacity(3);
    if cfg!(feature = "reader") {
        roles.push(Role::Reader);
    }
    if cfg!(feature = "writer") {
        roles.push(Role::Writer);
    }
    if cfg!(feature = "coordinator") {
        roles.push(Role::Coordinator);
    }
    roles
}
