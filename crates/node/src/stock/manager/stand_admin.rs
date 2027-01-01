//! The cluster-manager actions the coordination thread serves: the pending
//! tasks list, and the metadata changes the leader runs as tasks. Each is
//! refused with `NodeClosedException` by a member that does not lead, which
//! the sender's retry takes to the next elected manager.

use oss_stock_coordination::{Follower, Millis, RequestId};
use oss_stock_wire::cluster_tasks::actions::PENDING;
use oss_stock_wire::index_delete::ACTION as DELETE;

use super::lead::{Asker, wall_ms};
use super::{Out, Stand};
use crate::profile::stock::applier::StateApplier;
use crate::profile::stock::manager::serve_health::not_leading;
use crate::profile::stock::manager::{serve_delete, serve_pending};

/// `AcknowledgedResponse(true)`: its one boolean.
const ACKNOWLEDGED: [u8; 1] = [1];

impl Stand {
    /// Takes a cluster-manager action served here; `false` for any other.
    pub(super) fn manager_request(
        &mut self,
        follower: &mut Follower<StateApplier>,
        now: Millis,
        (request, action): (RequestId, &str),
        body: &[u8],
    ) -> bool {
        let leading = self.leads() && follower.halted().is_none();
        let lead = self.lead.as_mut().filter(|_| leading);
        match action {
            PENDING => {
                let answer = serve_pending::answer(request, body, || {
                    lead.map(|lead| lead.leader.pending_tasks(now))
                });
                self.out.push_back(answer);
            }
            DELETE => {
                let Some(lead) = lead else {
                    self.fail(request, not_leading());
                    return true;
                };
                match serve_delete::prepare(lead.leader.state(), body, wall_ms()) {
                    Ok(Some((op, timeouts))) => {
                        let asker = Asker {
                            request,
                            shard: None,
                        };
                        lead.leader.admin(asker, op, timeouts, now);
                        self.lead_drain(follower, now);
                    }
                    Ok(None) => self.out.push_back(Out::Reply {
                        request,
                        // ALLOC: the one byte of the answer.
                        result: Ok(ACKNOWLEDGED.to_vec()),
                    }),
                    Err(exception) => self.fail(request, exception),
                }
            }
            _ => return false,
        }
        true
    }

    fn fail(&mut self, request: RequestId, exception: oss_transport::exception::RemoteException) {
        self.out.push_back(Out::Fail {
            request,
            exception: Box::new(exception),
        });
    }
}
