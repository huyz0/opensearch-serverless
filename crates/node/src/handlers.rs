//! The transport handlers a node serves, each behind the signature check.

use std::sync::Arc;

use oss_transport::auth::{Authenticator, Guarded};
use oss_transport::server::{Handler, Handlers};

/// An action that already has a handler.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Duplicate(pub String);

impl std::fmt::Display for Duplicate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "a handler is registered for [{}] already", self.0)
    }
}

impl std::error::Error for Duplicate {}

/// What a node serves over its transport, by action.
pub struct Registry {
    auth: Arc<Authenticator>,
    handlers: Handlers,
}

impl Registry {
    /// An empty registry whose handlers verify requests with `auth`.
    #[must_use]
    pub fn new(auth: Arc<Authenticator>) -> Self {
        Self {
            auth,
            handlers: Handlers::new(),
        }
    }

    /// Registers `handler` for `action`, behind the signature check.
    ///
    /// # Errors
    ///
    /// [`Duplicate`] when `action` has a handler; it keeps it.
    pub fn add(&mut self, action: &str, handler: impl Handler + 'static) -> Result<(), Duplicate> {
        let guarded = Guarded::new(Arc::clone(&self.auth), handler);
        self.insert(action, Arc::new(guarded))
    }

    /// Registers `handler` for `action` behind the signature check without
    /// the once-only replay check ([`Guarded::redelivery_safe`]): only for a
    /// handler that takes a redelivered request as the network's duplicate.
    ///
    /// # Errors
    ///
    /// [`Duplicate`] when `action` has a handler; it keeps it.
    pub fn add_redelivery_safe(
        &mut self,
        action: &str,
        handler: impl Handler + 'static,
    ) -> Result<(), Duplicate> {
        let guarded = Guarded::redelivery_safe(Arc::clone(&self.auth), handler);
        self.insert(action, Arc::new(guarded))
    }

    fn insert(&mut self, action: &str, handler: Arc<dyn Handler>) -> Result<(), Duplicate> {
        if self.handlers.contains_key(action) {
            // ALLOC: one action name, in the error, once.
            return Err(Duplicate(action.to_owned()));
        }
        // ALLOC: one entry an action, at start-up.
        self.handlers.insert(action.to_owned(), handler);
        Ok(())
    }

    /// The registered actions, sorted.
    #[must_use]
    pub fn actions(&self) -> Vec<&str> {
        // ALLOC: one reference an action, a handful.
        let mut actions: Vec<&str> = self.handlers.keys().map(String::as_str).collect();
        actions.sort_unstable();
        actions
    }

    /// The handlers, for the transport server.
    #[must_use]
    pub fn into_handlers(self) -> Handlers {
        self.handlers
    }
}

#[cfg(test)]
mod tests {
    use oss_transport::auth::{AuthConfig, SecretSource, Secrets};
    use oss_transport::exception::RemoteException;
    use oss_transport::server::Request;
    use oss_transport::stream::Output;

    use super::*;

    struct None_;

    impl SecretSource for None_ {
        fn secrets(&self) -> Option<Arc<Secrets>> {
            None
        }

        fn refresh(&self) {}
    }

    struct Answer;

    impl Handler for Answer {
        fn handle(&self, _: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
            Ok(())
        }
    }

    #[test]
    fn a_redelivery_safe_action_is_registered_once_beside_the_others() {
        let auth = Authenticator::new(
            AuthConfig {
                identity: "n1".to_owned(),
                window_millis: 60_000,
                replay_capacity: 8,
            },
            Arc::new(None_),
            Arc::new(|| 0),
        );
        let mut registry = Registry::new(Arc::new(auth));
        registry.add_redelivery_safe("b", Answer).expect("b");
        registry.add("a", Answer).expect("a");
        assert_eq!(
            registry.add_redelivery_safe("a", Answer),
            Err(Duplicate("a".to_owned()))
        );
        assert_eq!(registry.add("b", Answer), Err(Duplicate("b".to_owned())));
        assert_eq!(registry.actions(), vec!["a", "b"]);
    }
}
