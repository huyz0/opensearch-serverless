//! What the follower asks its host to do, and the calls it waits on.

use std::collections::{BTreeMap, VecDeque};

use oss_transport::node::{DiscoveryNode, TransportAddress};

use super::{CallId, Effect, RequestId};
use crate::settings::Millis;
use crate::wire::{MAX_MESSAGE_BYTES, Rejection, encode};
use oss_transport::WireError;
use oss_transport::stream::Output;

/// Why a call was made, so its answer reaches the right part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Purpose {
    /// A peers request to the peer at this address.
    Peers(TransportAddress),
    /// A join request; its key in the pending joins.
    Join(u64),
    /// A leader check of this checker generation.
    LeaderCheck(u64),
}

/// A call in flight.
#[derive(Debug)]
struct Pending {
    purpose: Purpose,
    deadline: Option<Millis>,
    /// The ephemeral id of the node called, to fail its calls when its
    /// connection drops.
    to: String,
}

/// The most calls in flight: a peers request per probed peer, one leader
/// check, a few joins.
pub(crate) const MAX_CALLS: usize = 4_096;

/// The effects not yet taken by the host, and the calls in flight.
#[derive(Debug, Default)]
pub(crate) struct Outbox {
    effects: VecDeque<Effect>,
    calls: BTreeMap<CallId, Pending>,
    next_call: u64,
}

impl Outbox {
    /// Queues an effect.
    pub(crate) fn push(&mut self, effect: Effect) {
        // ALLOC: the host drains the queue after each input; a few effects each.
        self.effects.push_back(effect);
    }

    /// The next effect, oldest first.
    pub(crate) fn pop(&mut self) -> Option<Effect> {
        self.effects.pop_front()
    }

    /// Sends `action` to `to`, failing it as timed out at `deadline`.
    /// Returns `None` when the message could not be written or too many
    /// calls are in flight: the caller treats it as a failed call.
    pub(crate) fn call(
        &mut self,
        to: &DiscoveryNode,
        action: &'static str,
        purpose: Purpose,
        deadline: Option<Millis>,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    ) -> Option<CallId> {
        if self.calls.len() >= MAX_CALLS {
            return None;
        }
        let body = encode(MAX_MESSAGE_BYTES, write).ok()?;
        let call = CallId(self.next_call);
        self.next_call = self.next_call.wrapping_add(1);
        self.calls.insert(
            call,
            Pending {
                purpose,
                deadline,
                // ALLOC: one id per call, at most MAX_CALLS.
                to: to.ephemeral_id.clone(),
            },
        );
        self.push(Effect::Send {
            call,
            // ALLOC: one node per call.
            to: to.clone(),
            action,
            body,
        });
        Some(call)
    }

    /// Takes a call's purpose when its answer arrives; `None` for a call
    /// already answered or timed out.
    pub(crate) fn answered(&mut self, call: CallId) -> Option<Purpose> {
        self.calls.remove(&call).map(|pending| pending.purpose)
    }

    /// Takes every call whose deadline is at or before `now`.
    pub(crate) fn expired(&mut self, now: Millis) -> Vec<Purpose> {
        let due: Vec<CallId> = self
            .calls
            .iter()
            .filter(|(_, pending)| pending.deadline.is_some_and(|at| at <= now))
            .map(|(call, _)| *call)
            .collect();
        due.into_iter()
            .filter_map(|call| self.answered(call))
            .collect()
    }

    /// The calls in flight to the node with this ephemeral id.
    pub(crate) fn calls_to(&self, ephemeral_id: &str) -> Vec<CallId> {
        // ALLOC: at most MAX_CALLS ids.
        self.calls
            .iter()
            .filter(|(_, pending)| pending.to == ephemeral_id)
            .map(|(call, _)| *call)
            .collect()
    }

    /// The earliest call deadline.
    pub(crate) fn next_deadline(&self) -> Option<Millis> {
        self.calls
            .values()
            .filter_map(|pending| pending.deadline)
            .min()
    }

    /// Answers request `request` with `body`.
    pub(crate) fn reply(&mut self, request: RequestId, result: Result<Vec<u8>, Rejection>) {
        self.push(Effect::Reply { request, result });
    }

    /// Answers request `request` with a message written by `write`.
    pub(crate) fn reply_with(
        &mut self,
        request: RequestId,
        write: impl FnOnce(&mut Output<'_>) -> Result<(), WireError>,
    ) {
        let result = encode(MAX_MESSAGE_BYTES, write).map_err(|err| Rejection {
            kind: crate::wire::RejectionKind::IllegalState,
            // ALLOC: one message per failed reply.
            message: format!("failed to write the response: {err}"),
        });
        self.reply(request, result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oss_transport::node::NodeRole;
    use oss_transport::version::WireVersion;
    use std::net::{IpAddr, Ipv4Addr};

    fn node() -> DiscoveryNode {
        DiscoveryNode {
            name: "m1".into(),
            id: "m1".into(),
            ephemeral_id: "m1".into(),
            host_name: "m1".into(),
            host_address: "10.0.0.1".into(),
            address: TransportAddress {
                ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
                host: "10.0.0.1".into(),
                port: 9300,
            },
            stream_address: None,
            attributes: Vec::new(),
            roles: vec![NodeRole::new("cluster_manager", "m", false)],
            version: WireVersion::SHELL,
        }
    }

    #[test]
    fn calls_past_the_bound_are_not_made() {
        let mut outbox = Outbox::default();
        for _ in 0..MAX_CALLS {
            assert!(
                outbox
                    .call(&node(), "a", Purpose::Join(0), None, |_| Ok(()))
                    .is_some()
            );
        }
        assert!(
            outbox
                .call(&node(), "a", Purpose::Join(0), None, |_| Ok(()))
                .is_none()
        );
    }

    #[test]
    fn a_reply_that_cannot_be_written_is_a_failure() {
        let mut outbox = Outbox::default();
        outbox.reply_with(RequestId(3), |out| {
            out.bytes(&vec![0; MAX_MESSAGE_BYTES + 1])
        });
        match outbox.pop() {
            Some(Effect::Reply {
                request,
                result: Err(rejection),
            }) => {
                assert_eq!(request, RequestId(3));
                assert!(
                    rejection
                        .message
                        .starts_with("failed to write the response")
                );
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_leader_check_that_cannot_be_sent_counts_as_failed() {
        use super::super::leader::{LeaderChecker, Verdict};
        use crate::settings::CheckSettings;
        let mut outbox = Outbox::default();
        let settings = CheckSettings {
            interval: 1_000,
            timeout: 10_000,
            retry_count: 1,
        };
        let mut checker = LeaderChecker::default();
        for _ in 0..MAX_CALLS {
            outbox.call(&node(), "a", Purpose::Join(0), None, |_| Ok(()));
        }
        let verdict = checker.update(Some(node()), &node(), &settings, 0, &mut outbox);
        assert_eq!(verdict, Verdict::Failed("failed consecutive checks"));
        assert!(
            checker.leader().is_none(),
            "one failed check of one allowed fails the leader"
        );
        assert_eq!(
            checker.wake(&node(), &settings, 5, &mut outbox),
            Verdict::Fine
        );
    }
}
