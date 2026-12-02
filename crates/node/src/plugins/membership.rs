//! A plugin that serves the `membership` point as the node's membership
//! provider (docs/specs/membership-plugin-point).
//!
//! Each call goes through the plugin's guard like any other point's, so the
//! bulkhead, the breaker and the panic fence apply, and a plugin whose
//! breaker is open is not called at all.

use std::sync::Arc;
use std::time::Duration;

use oss_cluster::provider::{Candidate, Candidates, MembershipProvider, ProviderError, Token};
use oss_ext::membership::{Answer, Call, Candidate as Wire, MAX_CANDIDATES};
use oss_ext::point;

use super::registry::{Plugin, Registry, State};

/// The point's name.
pub const POINT: &str = "membership";

/// The membership provider a loaded plugin makes.
pub struct PluginProvider {
    plugin: Arc<Plugin>,
    period: Duration,
    now: fn() -> u64,
}

impl PluginProvider {
    /// The provider for plugin `id` of `registry`, polled every `period`.
    ///
    /// # Errors
    ///
    /// Why the plugin cannot be one: it is not in the policy, was refused, or does not
    /// serve the point.
    pub fn of(
        registry: &Registry,
        id: &str,
        period: Duration,
        now: fn() -> u64,
    ) -> Result<Self, String> {
        let plugin = registry
            .plugins()
            .iter()
            .find(|p| p.id() == id)
            .ok_or_else(|| format!("plugin {id} is not in the policy"))?;
        if let State::Refused(why) = plugin.state() {
            return Err(format!("plugin {id} is refused: {why}"));
        }
        let serves = plugin
            .manifest()
            .is_some_and(|m| m.points().iter().any(|p| p.name() == POINT));
        if !serves {
            return Err(format!("plugin {id} does not serve the {POINT} point"));
        }
        Ok(Self {
            plugin: Arc::clone(plugin),
            period,
            now,
        })
    }

    fn ask(&self, call: &Call) -> Result<Vec<u8>, ProviderError> {
        let max_out = point(POINT).map_or(0, |p| usize::try_from(p.max_out).unwrap_or(0));
        self.plugin
            .call("", POINT, &call.encode(), max_out, self.now)
            .map_err(|e| ProviderError::Unavailable(format!("{e:?}")))
    }

    fn answer(&self, call: &Call) -> Result<Answer, ProviderError> {
        Answer::decode(&self.ask(call)?).map_err(|e| ProviderError::Malformed(format!("{e:?}")))
    }
}

fn wire(c: &Candidate) -> Wire {
    Wire {
        // ALLOC: this node's id and address, a call.
        node_id: c.node_id.clone(),
        address: c.address.clone(),
    }
}

fn candidates(answer: Answer) -> Option<Candidates> {
    let items = answer.items?;
    Some(Candidates {
        token: Token(answer.token),
        // ALLOC: the answer's candidates, at most MAX_CANDIDATES.
        items: items
            .into_iter()
            .take(MAX_CANDIDATES)
            .map(|c| Candidate {
                node_id: c.node_id,
                address: c.address,
            })
            .collect(),
    })
}

impl MembershipProvider for PluginProvider {
    fn period(&self) -> Option<Duration> {
        Some(self.period)
    }

    fn start(&self, me: &Candidate) -> Result<Candidates, ProviderError> {
        let answer = self.answer(&Call::Start(wire(me)))?;
        Ok(candidates(answer).unwrap_or(Candidates {
            token: Token::default(),
            // ALLOC: none, an empty list.
            items: Vec::new(),
        }))
    }

    fn poll(&self, after: Token) -> Result<Option<Candidates>, ProviderError> {
        Ok(candidates(self.answer(&Call::Poll(after.0))?))
    }

    fn stop(&self, me: &Candidate) {
        let _ = self.ask(&Call::Stop(wire(me)));
    }
}

#[cfg(test)]
mod tests;
