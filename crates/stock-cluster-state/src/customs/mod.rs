//! The customs a node decodes: every `Metadata.Custom` and
//! `ClusterState.Custom` a default 3.10.0 distribution can write.
//!
//! This module is a stub until the customs are ported: its registry decodes
//! none, so a state that carries any custom is refused with the custom's
//! name.

use crate::custom::CustomRegistry;

/// The registry a node decodes cluster states with.
pub fn registry() -> CustomRegistry {
    CustomRegistry::empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::custom::CustomScope;
    use crate::error::StateError;

    #[test]
    fn the_stub_refuses_every_custom_by_name() {
        let registry = registry();
        for scope in [CustomScope::Metadata, CustomScope::ClusterState] {
            assert_eq!(registry.names(scope).count(), 0);
            let err = registry.codec(scope, "index-graveyard").err();
            assert_eq!(
                err,
                Some(StateError::UnknownCustom {
                    scope,
                    name: "index-graveyard".to_owned()
                })
            );
        }
    }
}
