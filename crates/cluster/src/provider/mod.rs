//! Who might be a member: a platform's own answer, as a hint.
//!
//! A [`MembershipProvider`] tells the node that something changed and names
//! who. It never reports liveness or load, never adds an address to the
//! fleet view and never decides a takeover: the lease does all three. What
//! the node does with a change is run the refresh it already has, through
//! the [`Trigger`]'s gate.

mod s3_lease;
mod seeds;
mod trigger;

use std::fmt;
use std::time::Duration;

pub use s3_lease::S3LeaseProvider;
pub use seeds::{SEEDS, SeedsProvider};
pub use trigger::{Pending, Trigger};

/// The shortest period a provider is polled at.
pub const MIN_PERIOD: Duration = Duration::from_secs(1);

/// The longest period a provider is polled at.
pub const MAX_PERIOD: Duration = Duration::from_secs(30);

/// The period a provider is polled at when the setting does not say.
pub const DEFAULT_PERIOD: Duration = Duration::from_secs(2);

/// What a provider says about one possible member.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    /// The node id, when the platform can name it.
    pub node_id: Option<String>,
    /// Where the platform says it is. Never dialled: only a lease's address is.
    pub address: String,
}

/// An opaque mark of one answer; the next `poll` passes the last it saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Token(pub u64);

/// One answer: the mark of this state of the platform and who it lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidates {
    /// The mark of this answer.
    pub token: Token,
    /// The candidates, at most the cluster's `max_members` once the node has
    /// read them.
    pub items: Vec<Candidate>,
}

/// Why a provider call did not answer.
#[derive(Debug, PartialEq, Eq)]
pub enum ProviderError {
    /// The platform or the provider's process could not be asked.
    Unavailable(String),
    /// The answer was not one a provider gives.
    Malformed(String),
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(why) => write!(f, "membership provider unavailable: {why}"),
            Self::Malformed(why) => write!(f, "membership provider answered badly: {why}"),
        }
    }
}

impl std::error::Error for ProviderError {}

/// A source of hints about who is in the fleet. Every call returns at once:
/// a provider with a real watch holds it on its own thread and answers from
/// what it has, and none of these makes a store request.
pub trait MembershipProvider: Send + Sync {
    /// How often the node calls [`MembershipProvider::poll`], clamped to
    /// [`MIN_PERIOD`] to [`MAX_PERIOD`]; `None` when there is nothing to poll.
    fn period(&self) -> Option<Duration>;

    /// Announces this node and gives the first list.
    ///
    /// # Errors
    ///
    /// [`ProviderError`] when the platform cannot be asked; the node starts
    /// on its own lease reads.
    fn start(&self, me: &Candidate) -> Result<Candidates, ProviderError>;

    /// What changed since `after`: `None` when nothing did.
    ///
    /// # Errors
    ///
    /// [`ProviderError`] when the platform cannot be asked; the node
    /// changes nothing.
    fn poll(&self, after: Token) -> Result<Option<Candidates>, ProviderError>;

    /// Leaves now, best effort.
    fn stop(&self, me: &Candidate);
}

/// The names `serverless.membership.provider` takes in this build.
pub const PROVIDER_NAMES: &[&str] = &["s3-lease", SEEDS];

/// The provider `name` stands for, or `None` for a name this build lacks.
pub fn by_name(name: &str) -> Option<std::sync::Arc<dyn MembershipProvider>> {
    match name {
        "s3-lease" => Some(std::sync::Arc::new(S3LeaseProvider)),
        SEEDS => Some(std::sync::Arc::new(SeedsProvider)),
        _ => None,
    }
}
