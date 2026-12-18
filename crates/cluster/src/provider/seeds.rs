//! Discovery from a list of seed addresses (`discovery.seed_hosts`) and
//! views pulled from random peers.
//!
//! The provider itself has nothing to poll: the hints a seed or a peer gives
//! are whole fleet views, and the node takes them on its lease thread as it
//! takes any peer's view ([`crate::lease::Membership::refresh_from_peer`]). A
//! joining node asks a seed for its first view, and every refresh after asks
//! a random peer of that view: gossip as anti-entropy pull, with no push
//! fan-out. It never decides liveness: the lease does.

use std::time::Duration;

use super::{Candidate, Candidates, MembershipProvider, ProviderError, Token};

/// The name that selects it.
pub const SEEDS: &str = "seeds";

/// Lists nothing and polls nothing; selecting it makes the node pull its
/// fleet view from seeds and peers.
#[derive(Clone, Copy, Debug, Default)]
pub struct SeedsProvider;

impl MembershipProvider for SeedsProvider {
    fn period(&self) -> Option<Duration> {
        None
    }

    fn start(&self, _me: &Candidate) -> Result<Candidates, ProviderError> {
        Ok(Candidates {
            token: Token::default(),
            // ALLOC: none, an empty list.
            items: Vec::new(),
        })
    }

    fn poll(&self, _after: Token) -> Result<Option<Candidates>, ProviderError> {
        Ok(None)
    }

    fn stop(&self, _me: &Candidate) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_polls_nothing_and_is_found_by_its_name() {
        let me = Candidate {
            node_id: Some("a".to_owned()),
            address: "10.0.0.1:9300".to_owned(),
        };
        let provider = SeedsProvider;
        assert!(provider.start(&me).expect("start").items.is_empty());
        assert_eq!(provider.poll(Token(3)), Ok(None));
        assert_eq!(provider.period(), None);
        provider.stop(&me);
        assert!(super::super::by_name(SEEDS).is_some());
        assert!(super::super::PROVIDER_NAMES.contains(&SEEDS));
    }
}
