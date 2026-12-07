//! Cancel the caller's running tasks through the registries that own them.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_transport::actions::tasks::bulk_cancel::{BulkCancelRequest, BulkCancelResponse};

use super::node_selectors::NodeSelectors;
use super::tasks::Tasks;
use super::tasks::bulk_cancel::CANCEL_REPLY_BYTES;
use super::tasks_wait::DEFAULT_TIMEOUT;
use super::{ByQueryService, TaskSend, now_millis};
use crate::forward::ForwardError;

mod report;
mod selectors;
use report::Report;
use selectors::{Group, Selection};

/// The number of simultaneous peer mutations or waits held by a request.
const FANOUT: usize = 32;
const PEER_TIMEOUT: Duration = Duration::from_secs(3);
const WAIT_OVERALL: Duration = Duration::from_secs(35);

enum PeerAnswer {
    Answer(BulkCancelResponse),
    Failed(ForwardError),
    Panicked,
    OutsideWaitDeadline,
}

impl PeerAnswer {
    fn send_to<W: std::io::Write>(&self, node: &str, include_tasks: bool, report: &mut Report<W>) {
        match self {
            Self::Answer(reply) if reply.response.status == 200 => {
                if include_tasks {
                    report.record(node, &reply.response.body);
                }
            }
            Self::Answer(reply) => report.fail_response(node, reply.response.body.as_bytes()),
            Self::Failed(ForwardError::NoPeer | ForwardError::Gone) => report.fail(node, "", true),
            Self::Failed(error) => report.fail(node, &error.to_string(), false),
            Self::Panicked => report.fail(node, "the task cancellation call panicked", false),
            Self::OutsideWaitDeadline => {
                report.fail(node, "timed out waiting for cancellation", false)
            }
        }
    }
}

pub(super) fn routes(router: Router, service: Arc<ByQueryService>) -> Result<Router, RouteError> {
    router.route_with_deferred_query_params(
        Method::Post,
        "/_tasks/_cancel",
        &[
            "nodes",
            "actions",
            "task_id",
            "parent_task_id",
            "group_by",
            "wait_for_completion",
        ],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            // ALLOC: decoded query strings and a selector entry for each name
            // in the already bounded request target.
            let query_bytes = req.raw_query().len();
            req.body().reserve(query_bytes.saturating_mul(64))?;
            let selection = Selection::read(req)?;
            cancel(&service.tasks, selection, req, resp)
        },
    )
}

fn cancel(
    tasks: &Tasks,
    selection: Selection,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let group = selection.group;
    let parent_filtered = selection.parent.is_some();
    let forward = tasks.forwarder().map(Arc::as_ref);
    let local_id = tasks.node();
    let selectors = selection.nodes.as_deref();
    let mut destinations = match selection.task.as_ref() {
        Some(task) => {
            req.body()
                .reserve(task.node.len().saturating_add(size_of::<String>()))?;
            vec![task.node.clone()]
        }
        None => {
            if let Some(forward) = forward {
                forward.cancel_peers(selectors, local_id, &mut |bytes| req.body().reserve(bytes))?
            } else {
                let mut selectors = NodeSelectors::new(selectors);
                selectors.prepare(std::iter::empty(), local_id)?;
                if selectors.contains_id(local_id, true) {
                    req.body()
                        .reserve(local_id.len().saturating_add(size_of::<String>()))?;
                    vec![local_id.to_owned()]
                } else {
                    Vec::new()
                }
            }
        }
    };
    if destinations.is_empty() || (parent_filtered && selection.task.is_none()) {
        let body = match group {
            Group::Nodes => br#"{"nodes":{}}"#.as_slice(),
            Group::Parents => br#"{"tasks":{}}"#.as_slice(),
            Group::None => br#"{"tasks":[]}"#.as_slice(),
        };
        return resp.send(200, JSON, body);
    }
    destinations.sort();
    destinations.dedup();
    let local_selected =
        if let Ok(at) = destinations.binary_search_by(|node| node.as_str().cmp(local_id)) {
            destinations.remove(at);
            true
        } else {
            false
        };
    // ALLOC: retain bounded receipts through the mutation phase, plus one
    // wave of wait replies and one decoded owner response during output.
    let receipts = destinations
        .len()
        .saturating_mul(CANCEL_REPLY_BYTES.saturating_add(32 << 10));
    let waiting = if selection.wait { receipts } else { 0 };
    let decoded = CANCEL_REPLY_BYTES.saturating_mul(12);
    req.body()
        .reserve(receipts.saturating_add(waiting).saturating_add(decoded))?;

    let viewer = req.principal().unwrap_or_default();
    let number = selection.task.as_ref().map(|task| task.number);
    let actions = selection.actions.as_deref();
    let local = local_selected.then(|| {
        tasks.cancel_matching(number, actions, Some(viewer), parent_filtered, now_millis())
    });
    let mut receipts = dispatch(
        forward,
        &destinations,
        number,
        actions,
        viewer,
        parent_filtered,
    );
    // All admitted owners have now been asked to cancel. Neither completion
    // waits nor a slow recipient of the HTTP body can stop that dispatch.
    let started = Instant::now();
    let waits = if selection.wait {
        await_peers(forward, &destinations, &mut receipts, viewer, started)
    } else {
        Vec::new()
    };
    let local_wait = if selection.wait {
        local
            .as_ref()
            .and_then(|outcome| outcome.as_ref().ok())
            .map(|receipt| {
                let left = WAIT_OVERALL.saturating_sub(started.elapsed());
                tasks.wait_for_cancelled(&receipt.ids, Some(viewer), left.min(DEFAULT_TIMEOUT))
            })
    } else {
        None
    };
    let mut report = Report::start(resp.start(200, Some(JSON), Length::Chunked, &[])?, group)?;
    if let Some(local) = local {
        match local {
            Ok(receipt) => report.record(local_id, &receipt.body),
            Err(error) => report_local_error(&mut report, local_id, error),
        }
    }
    if let Some(Err(error)) = local_wait {
        report_local_error(&mut report, local_id, error);
    }
    for (node, outcome) in destinations.iter().zip(receipts) {
        outcome.send_to(node, true, &mut report);
    }
    for (node, outcome) in waits {
        outcome.send_to(node, false, &mut report);
    }
    report.finish()?.finish()
}

fn report_local_error<W: std::io::Write>(report: &mut Report<W>, node: &str, error: RestError) {
    // ALLOC: one local node failure under the response reservation.
    let mut body = Vec::new();
    let _ = error.write_body(&mut body);
    report.fail_response(node, &body);
}

fn dispatch(
    forward: Option<&dyn TaskSend>,
    destinations: &[String],
    number: Option<i64>,
    actions: Option<&str>,
    viewer: &str,
    parent_filtered: bool,
) -> Vec<PeerAnswer> {
    let Some(forward) = forward else {
        return destinations
            .iter()
            .map(|_| PeerAnswer::Failed(ForwardError::NoPeer))
            .collect();
    };
    let mut receipts = Vec::with_capacity(destinations.len());
    for wave in destinations.chunks(FANOUT) {
        let requests = wave.iter().map(|node| {
            (
                node.as_str(),
                BulkCancelRequest::Cancel {
                    number,
                    actions: actions.map(str::to_owned),
                    viewer: viewer.to_owned(),
                    parent_filtered,
                },
            )
        });
        receipts.extend(
            ask(forward, requests, PEER_TIMEOUT)
                .into_iter()
                .map(|(_, outcome)| outcome),
        );
    }
    receipts
}

fn await_peers<'a>(
    forward: Option<&dyn TaskSend>,
    destinations: &'a [String],
    receipts: &mut [PeerAnswer],
    viewer: &str,
    started: Instant,
) -> Vec<(&'a str, PeerAnswer)> {
    let Some(forward) = forward else {
        return Vec::new();
    };
    let mut waits = Vec::new();
    for (nodes, outcomes) in destinations.chunks(FANOUT).zip(receipts.chunks_mut(FANOUT)) {
        let requests = nodes
            .iter()
            .zip(outcomes.iter_mut())
            .filter_map(|(node, outcome)| match outcome {
                PeerAnswer::Answer(reply) if !reply.ids.is_empty() => Some((
                    node.as_str(),
                    BulkCancelRequest::Wait {
                        ids: std::mem::take(&mut reply.ids),
                        viewer: viewer.to_owned(),
                    },
                )),
                _ => None,
            });
        let left = WAIT_OVERALL.saturating_sub(started.elapsed());
        if left.is_zero() {
            waits.extend(requests.map(|(node, _)| (node, PeerAnswer::OutsideWaitDeadline)));
        } else {
            waits.extend(ask(forward, requests, left));
        }
    }
    waits
}

fn ask<'a>(
    forward: &dyn TaskSend,
    requests: impl Iterator<Item = (&'a str, BulkCancelRequest)>,
    timeout: Duration,
) -> Vec<(&'a str, PeerAnswer)> {
    // ALLOC: one scoped request and transport call per peer in this wave.
    std::thread::scope(|scope| {
        let running: Vec<_> = requests
            .map(|(node, request)| {
                (
                    node,
                    scope.spawn(move || forward.cancel_selected(node, request, timeout)),
                )
            })
            .collect();
        running
            .into_iter()
            .map(|(node, handle)| {
                let result = match handle.join() {
                    Ok(Ok(reply)) => PeerAnswer::Answer(reply),
                    Ok(Err(error)) => PeerAnswer::Failed(error),
                    Err(_) => PeerAnswer::Panicked,
                };
                (node, result)
            })
            .collect()
    })
}
