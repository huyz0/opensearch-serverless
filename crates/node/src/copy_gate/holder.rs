//! Asking one holder to keep one commit: its parts in order, a whole list
//! again once when it needs one, and what it confirmed remembered.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::{CopyConfirmResponse, CopyFile, Refusal, split_files};

use super::plan::{Key, Remembered, Send, plan};
use oss_transport::actions::copy_confirm::CopyConfirmRequest;

use super::ShardGate;

/// How a holder answered a whole commit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Answer {
    /// Every part confirmed by this process, the one its lease names.
    Confirmed(String),
    /// It keeps a newer generation: the register is past this one.
    Stale,
    /// Refused, failed or timed out: ask another node, and not this one
    /// first for a while.
    Refused,
    /// No call slot freed up on this node in time: the holder is not at
    /// fault, so it does not cool down.
    Busy,
}

/// How one pass over the parts ended.
enum Pass {
    Done(Answer),
    /// Send the whole list once more.
    Again,
}

impl ShardGate {
    /// Asks every holder of `ask` at once: inline when there is one, else
    /// each on its own scoped thread; a thread that cannot start or that
    /// panics answers `Refused`.
    pub(super) fn ask_all(
        &self,
        ask: &[&NodeLease],
        key: Key,
        all: &Arc<[CopyFile]>,
        deadline: Instant,
    ) -> Vec<(String, Answer)> {
        // ALLOC: one id a holder asked, at most the rule's asked.
        let id = |lease: &NodeLease| lease.node_id.clone();
        if let [lease] = ask {
            // ALLOC: one answer.
            return vec![(id(lease), self.ask(lease, key, all, deadline))];
        }
        std::thread::scope(|scope| {
            let started: Vec<_> = ask
                .iter()
                .map(|lease| {
                    let spawned = std::thread::Builder::new()
                        .name("copy-gate".to_owned())
                        .spawn_scoped(scope, move || self.ask(lease, key, all, deadline));
                    (id(lease), spawned)
                })
                // ALLOC: one handle a holder asked.
                .collect();
            started
                .into_iter()
                .map(|(node, spawned)| {
                    let answer = spawned
                        .ok()
                        .and_then(|h| h.join().ok())
                        .unwrap_or(Answer::Refused);
                    (node, answer)
                })
                // ALLOC: one answer a holder asked.
                .collect()
        })
    }

    /// What the gate remembers of `node`.
    fn remembered(&self, node: &str) -> Option<Remembered> {
        self.state()
            .remembered
            .iter()
            .find(|(n, _)| n == node)
            .map(|(_, r)| r.clone())
    }

    /// Remembers what `node` confirmed, within the bound.
    pub(super) fn remember(&self, node: &str, held: Remembered) {
        let most = self
            .rule(&self.gates.config())
            .max_asked()
            .saturating_mul(2);
        let mut state = self.state();
        state.remembered.retain(|(n, _)| n != node);
        // ALLOC: one entry a holder, at most twice the rule's asked.
        state.remembered.push((node.to_owned(), held));
        let over = state.remembered.len().saturating_sub(most);
        state.remembered.drain(..over);
    }

    /// Asks `holder` to keep the commit at `key` whose extents are `all`.
    pub(super) fn ask(
        &self,
        holder: &NodeLease,
        key: Key,
        all: &Arc<[CopyFile]>,
        deadline: Instant,
    ) -> Answer {
        let remembered = self.remembered(&holder.node_id);
        let mut send = plan(remembered.as_ref(), &holder.ephemeral_id, key, all);
        let mut resent = false;
        loop {
            let (base, files) = match send {
                Send::Whole(files) => (None, files),
                Send::Over(base, files) => (Some(base), files),
            };
            match self.pass(holder, key, base, files, deadline, resent) {
                Pass::Done(Answer::Confirmed(ephemeral)) => {
                    if ephemeral != holder.ephemeral_id {
                        // A process the view does not know: counts nothing.
                        return Answer::Refused;
                    }
                    self.remember(
                        &holder.node_id,
                        Remembered {
                            key,
                            ephemeral: ephemeral.clone(),
                            files: Arc::clone(all),
                        },
                    );
                    return Answer::Confirmed(ephemeral);
                }
                Pass::Done(answer) => return answer,
                Pass::Again => {
                    self.gates
                        .stats
                        .resent_whole
                        .fetch_add(1, Ordering::Relaxed);
                    resent = true;
                    // ALLOC: one copy of the commit's extents a resent holder.
                    send = Send::Whole(all.to_vec());
                }
            }
        }
    }

    /// Sends the parts of one list in order.
    fn pass(
        &self,
        holder: &NodeLease,
        key: Key,
        base: Option<Key>,
        files: Vec<CopyFile>,
        deadline: Instant,
        resent: bool,
    ) -> Pass {
        let mut parts = split_files(files);
        if parts.is_empty() {
            // An increment adding nothing still moves the holder's set to
            // the new key.
            parts.push(Vec::new());
        }
        let mut answered: Option<String> = None;
        let mut mixed = false;
        for part in parts {
            let request = request(self, key, base, part);
            let Some(_slot) = self.gates.slots.take(deadline) else {
                return Pass::Done(Answer::Busy);
            };
            self.gates.stats.calls.fetch_add(1, Ordering::Relaxed);
            match self.gates.link.confirm(holder, &request, deadline) {
                Ok(CopyConfirmResponse::Confirmed { ephemeral_id }) => match &answered {
                    None => answered = Some(ephemeral_id),
                    Some(first) if *first != ephemeral_id => mixed = true,
                    Some(_) => {}
                },
                Ok(CopyConfirmResponse::Refused(Refusal::NeedWhole)) if !resent => {
                    return Pass::Again;
                }
                Ok(CopyConfirmResponse::Refused(Refusal::Stale)) => {
                    return Pass::Done(Answer::Stale);
                }
                _ => return Pass::Done(Answer::Refused),
            }
        }
        match answered {
            _ if mixed && !resent => Pass::Again,
            Some(ephemeral) if !mixed => Pass::Done(Answer::Confirmed(ephemeral)),
            _ => Pass::Done(Answer::Refused),
        }
    }
}

/// The request for one part of a commit's list.
fn request(
    gate: &ShardGate,
    key: Key,
    base: Option<Key>,
    files: Vec<CopyFile>,
) -> CopyConfirmRequest {
    CopyConfirmRequest {
        parent: oss_transport::stream::TaskId::default(),
        // ALLOC: one uuid a request.
        index_uuid: gate.uuid.clone(),
        // ALLOC: the index name, once a request.
        index_name: Some(gate.index.clone()),
        shard: gate.shard,
        term: key.0,
        generation: key.1,
        base,
        files,
    }
}
