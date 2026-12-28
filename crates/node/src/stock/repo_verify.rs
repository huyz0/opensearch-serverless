//! `internal:admin/repository/verify`: the cluster manager asks every
//! cluster-manager-eligible and data node to verify a repository after it
//! is registered or on `POST _snapshot/<repo>/_verify`, and any node's
//! failure fails the whole verification
//! (`docs/specs/stock-repository-verify`). A member answers what
//! [`plan`](repo_check::plan) and its read find, on a lane of its own, within
//! [`DEADLINE`]: the manager sets no timeout on the request, so a member
//! that never answered would hang the client's call.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::Duration;

use oss_stock_cluster_state::customs::repositories::Repositories;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Handlers, Lane, Request};
use oss_transport::stream::{Input, Output, TaskId};

use super::committed::Committed;
use super::data_plane::Sources;
use repo_check::{Planned, Verdict, plan};

/// `VerifyNodeRepositoryAction.ACTION_NAME`.
pub(crate) const VERIFY: &str = "internal:admin/repository/verify";

/// `RepositoryMissingException`'s registry id.
const REPOSITORY_MISSING: i32 = 107;
/// `RepositoryVerificationException`'s registry id.
const REPOSITORY_VERIFICATION: i32 = 120;

/// The stream's key for `IllegalArgumentException`.
const ILLEGAL_ARGUMENT: i32 = 6;

/// How long a check may take before the member answers that it failed.
pub(crate) const DEADLINE: Duration = Duration::from_secs(30);

/// The store reads running at once, at most, those still running past
/// their deadline included. A store that hangs (a dead mount) holds a
/// thread each; with this many running, a check that would read fails at
/// once, while one that reads nothing is still answered.
const MAX_READS: usize = 4;

/// The lane's threads: Java's `snapshot` pool runs verifications too, and
/// they are rare.
const WORKERS: usize = 2;
/// The verifications waiting, at most; one past it is refused (429), which
/// fails that verification.
const QUEUE: usize = 64;

/// The lane verifications run on, apart from the shared workers that carry
/// the manager's publications: a check reads a store.
pub(crate) fn lane() -> Lane {
    Lane {
        // ALLOC: one action name, once a member.
        actions: vec![VERIFY.to_owned()],
        workers: WORKERS,
        queue: QUEUE,
        header: None,
    }
}

/// Adds the handler and its lane on a member serving a storage mode (only
/// a data node is asked to verify), reading repositories from the roots
/// the member's node configuration names.
pub(crate) fn wire(
    (handlers, lanes): (&mut Handlers, &mut Vec<Lane>),
    config: &super::MemberConfig,
    committed: &Arc<Committed>,
) {
    let Some(data) = config.data.as_deref() else {
        return;
    };
    let me = config.local(config.bind);
    let snapshots = &data.snapshots;
    let sources = Sources {
        roots: oss_blob::SourceRoots::parse(&snapshots.stock_fs_roots, &snapshots.stock_s3_roots),
        s3: crate::boot::config::snapshots::source_s3(&data.store)
            .map(|s3| (s3, data.base.clone())),
    };
    // ALLOC: the node's name and id, once a member.
    add(
        handlers,
        format!("{{{}}}{{{}}}", me.name, me.id),
        committed,
        sources,
    );
    lanes.push(lane());
}

/// Adds the handler: node `node` (its `{name}{id}`), checking the
/// repositories `committed`'s applied state names through `sources`.
pub(crate) fn add(
    handlers: &mut Handlers,
    node: String,
    committed: &Arc<Committed>,
    sources: Sources,
) {
    handlers.insert(
        VERIFY.to_owned(),
        Arc::new(Verify {
            node,
            committed: Arc::clone(committed),
            sources: Arc::new(sources),
            reads: Arc::new(AtomicUsize::new(0)),
            deadline: DEADLINE,
        }),
    );
}

/// The verify handler.
pub(crate) struct Verify {
    pub(crate) node: String,
    pub(crate) committed: Arc<Committed>,
    pub(crate) sources: Arc<Sources>,
    /// The store reads running now.
    pub(crate) reads: Arc<AtomicUsize>,
    pub(crate) deadline: Duration,
}

/// `VerifyNodeRepositoryRequest`: the parent task, the repository, the
/// verification token.
pub(crate) fn read(message: &[u8]) -> Result<(String, String), RemoteException> {
    const WHAT: &str = "a repository verification";
    let mut input = Input::new(message);
    let parts = TaskId::read(&mut input)
        .and_then(|_| Ok((input.string(WHAT)?, input.string(WHAT)?)))
        .and_then(|parts| input.finish(WHAT).map(|()| parts));
    parts.map_err(|e| RemoteException {
        kind: Some(ExceptionKind::Jdk(ILLEGAL_ARGUMENT)),
        // ALLOC: one message a malformed request.
        message: Some(format!("{WHAT} is malformed: {e}")),
        complete: true,
        ..RemoteException::default()
    })
}

impl Handler for Verify {
    fn handle(&self, request: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        let (name, seed) = read(request.message)?;
        let state = self.committed.get();
        let repository = state.as_deref().and_then(|state| {
            state
                .metadata
                .customs
                .get("repositories")
                .and_then(|c| c.as_any().downcast_ref::<Repositories>())
                .and_then(|r| r.repositories.iter().find(|r| r.name == name))
                .cloned()
        });
        let Some(repository) = repository else {
            // ALLOC: one message a missing repository.
            return Err(repository_exception(
                REPOSITORY_MISSING,
                &name,
                "missing".to_owned(),
            ));
        };
        let verdict = match plan(&repository, &seed, &self.sources) {
            Ok(planned) => self.within_deadline(planned),
            Err(verdict) => verdict,
        };
        match verdict {
            Verdict::Verified => Ok(()),
            Verdict::Unchecked(why) => {
                oss_obs::info!(
                    "a repository this member does not read is not verified here",
                    repository = name.as_str(),
                    why = why.as_str()
                );
                Ok(())
            }
            Verdict::Failed(why) => {
                oss_obs::warn!(
                    "a repository failed verification on this member",
                    repository = name.as_str(),
                    why = why.as_str()
                );
                Err(repository_exception(REPOSITORY_VERIFICATION, &name, why))
            }
        }
    }
}

impl Verify {
    /// The read, on a thread of its own, or a failure once `deadline`
    /// passes while it still runs.
    fn within_deadline(&self, planned: Planned) -> Verdict {
        let taken = self
            .reads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                n.checked_add(1).filter(|_| n < MAX_READS)
            });
        if taken.is_err() {
            // ALLOC: one message a failed verification.
            return Verdict::Failed(format!(
                "earlier verifications on the node [{}] still wait on their stores",
                self.node
            ));
        }
        let held = Held(Arc::clone(&self.reads));
        let (tx, rx) = sync_channel(1);
        let (sources, node) = (Arc::clone(&self.sources), self.node.clone());
        let spawned = std::thread::Builder::new()
            // ALLOC: one thread name a verification.
            .name("stock-repo-verify".to_owned())
            .spawn(move || {
                let _held = held;
                let _ = tx.send(planned.read(&sources, &node));
            });
        if let Err(e) = spawned {
            // ALLOC: one message a failed verification.
            return Verdict::Failed(format!("the check could not start: {e}"));
        }
        rx.recv_timeout(self.deadline).unwrap_or_else(|e| match e {
            // ALLOC: one message a failed verification.
            RecvTimeoutError::Timeout => Verdict::Failed(format!(
                "the store did not answer the node [{}] within {:?}",
                self.node, self.deadline
            )),
            // ALLOC: one message a failed verification.
            RecvTimeoutError::Disconnected => Verdict::Failed(format!(
                "the check on the node [{}] stopped without an answer",
                self.node
            )),
        })
    }
}

/// One running store read, given back when its thread ends, even by a
/// panic.
struct Held(Arc<AtomicUsize>);

impl Drop for Held {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A repository exception, its message as Java's `RepositoryException`
/// writes it: `[repository] why`.
fn repository_exception(id: i32, repository: &str, why: String) -> RemoteException {
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(id)),
        // ALLOC: one message a refused verification.
        message: Some(format!("[{repository}] {why}")),
        complete: true,
        ..RemoteException::default()
    }
}

#[path = "repo_check.rs"]
mod repo_check;
#[cfg(test)]
#[path = "repo_verify_tests.rs"]
mod tests;
