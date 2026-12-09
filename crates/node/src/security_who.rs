//! The security snapshot's view of a request's identity: a stored user by
//! name, or a token's user with the backend roles its token carried.

use oss_coordinator::security::{Role, Who};
use oss_rest::Identity;

/// What `identity` is to the security configuration.
pub fn who(identity: &Identity) -> Who<'_> {
    let who = match identity.token_roles() {
        Some(roles) => Who::token(identity.name(), roles),
        None => Who::stored(identity.name()),
    }
    .with_attributes(identity.attributes());
    match identity.permissions().and_then(|p| p.get::<Role>()) {
        Some(role) => who.with_permissions(role),
        None => who,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_rest::Permissions;
    use std::sync::Arc;

    #[test]
    fn an_api_token_identity_carries_its_own_role_into_who() {
        let role = Role::default();
        let token = Identity::api_token(
            Arc::from("t"),
            vec!["b".to_owned()],
            Permissions::new(role.clone()),
        );
        let who = who(&token);
        assert_eq!(who.permissions, Some(&role));
        assert_eq!(who.token, Some(["b".to_owned()].as_slice()));
        let plain = Identity::stored(Arc::from("u"));
        assert_eq!(super::who(&plain).permissions, None);
    }
}
