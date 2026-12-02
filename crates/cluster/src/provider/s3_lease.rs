//! Discovery by the leases alone: today's behaviour behind the trait.

use std::time::Duration;

use super::{Candidate, Candidates, MembershipProvider, ProviderError, Token};

/// Lists nothing and never reports a change: the node finds its peers by
/// reading the members index and the leases at its own cadence, as it does
/// with no provider at all.
#[derive(Clone, Copy, Debug, Default)]
pub struct S3LeaseProvider;

impl MembershipProvider for S3LeaseProvider {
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

    fn me() -> Candidate {
        Candidate {
            node_id: Some("a".to_owned()),
            address: "10.0.0.1:9300".to_owned(),
        }
    }

    #[test]
    fn it_lists_nothing_reports_no_change_and_declares_no_period() {
        let provider = S3LeaseProvider;
        assert!(provider.start(&me()).expect("start").items.is_empty());
        assert_eq!(provider.poll(Token(7)), Ok(None));
        assert_eq!(provider.period(), None);
        provider.stop(&me());
    }
}
