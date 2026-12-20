//! Asking one holder to keep one commit: its parts in order, a whole list
//! again once when it needs one, and what it confirmed remembered.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use super::window::Window;

use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::{CopyConfirmResponse, CopyFile, Refusal, split_files};

use super::plan::{Key, Remembered, Send, held_after, plan};
use oss_transport::actions::copy_confirm::CopyConfirmRequest;

use super::{LinkError, ShardGate};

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
    /// No source named held the files, or none could be named (an index on
    /// node disks): the sources are at fault, so it does not cool down.
    NoSource,
}

/// How one list is sent.
#[derive(Clone, Copy)]
struct Sent {
    /// The key the holder's set is moved from, `None` for a whole list.
    base: Option<Key>,
    /// When the writer stops waiting for the holder.
    deadline: Instant,
    /// The longest a call waits for a slot.
    slot_by: Instant,
    /// Whether this is the whole list sent again.
    resent: bool,
    /// A drain's or a repair's ask.
    bulk: bool,
    /// A spare's ask: bounded by the node's spare budget, it takes no call
    /// slot, so it never makes a counted ask wait.
    spare: bool,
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
        window: Window,
    ) -> Vec<(String, Answer)> {
        // ALLOC: one id a holder asked, at most the rule's asked.
        let id = |lease: &NodeLease| lease.node_id.clone();
        if let [lease] = ask {
            // ALLOC: one answer.
            return vec![(id(lease), self.ask(lease, key, all, window))];
        }
        std::thread::scope(|scope| {
            let started: Vec<_> = ask
                .iter()
                .map(|lease| {
                    let spawned = std::thread::Builder::new()
                        .name("copy-gate".to_owned())
                        .spawn_scoped(scope, move || self.ask(lease, key, all, window));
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
        let config = self.gates.config();
        let most = self
            .rule(&config)
            .max_asked()
            .saturating_add(self.spare(&config))
            .saturating_mul(2);
        let mut state = self.state();
        // A late answer (a spare's) never replaces a newer commit's.
        if state
            .remembered
            .iter()
            .any(|(n, r)| n == node && r.key > held.key)
        {
            return;
        }
        state.remembered.retain(|(n, _)| n != node);
        // ALLOC: one entry a holder, at most twice the rule's asked and
        // the spares.
        state.remembered.push((node.to_owned(), held));
        let over = state.remembered.len().saturating_sub(most);
        state.remembered.drain(..over);
    }

    /// Asks `holder` to keep the commit at `key` whose extents are `all`,
    /// waiting for it by `window` and the bytes each list sends it.
    pub(super) fn ask(
        &self,
        holder: &NodeLease,
        key: Key,
        all: &Arc<[CopyFile]>,
        window: Window,
    ) -> Answer {
        self.ask_as(holder, key, all, window, false)
    }

    /// [`Self::ask`], as a spare's ask when `spare`.
    pub(super) fn ask_as(
        &self,
        holder: &NodeLease,
        key: Key,
        all: &Arc<[CopyFile]>,
        window: Window,
        spare: bool,
    ) -> Answer {
        let remembered = self.remembered(&holder.node_id);
        let mut send = plan(remembered.as_ref(), &holder.ephemeral_id, key, all);
        let mut resent = false;
        loop {
            let (base, files) = match send {
                Send::Whole(files) => (None, files),
                Send::Over(base, files) => (Some(base), files),
            };
            // A whole list resent is waited for as a whole list.
            let deadline = window.for_files(&files);
            let sent = Sent {
                base,
                deadline,
                slot_by: window.round,
                resent,
                bulk: window.bulk,
                spare,
            };
            match self.pass(holder, key, files, &sent) {
                Pass::Done(Answer::Confirmed(ephemeral)) => {
                    if ephemeral != holder.ephemeral_id {
                        // A process the view does not know: counts nothing.
                        return Answer::Refused;
                    }
                    let files = held_after(remembered.as_ref(), &ephemeral, key, all);
                    self.remember(
                        &holder.node_id,
                        Remembered {
                            key,
                            ephemeral: ephemeral.clone(),
                            files,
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
    fn pass(&self, holder: &NodeLease, key: Key, files: Vec<CopyFile>, sent: &Sent) -> Pass {
        let Sent {
            base,
            deadline,
            slot_by,
            resent,
            bulk,
            spare,
        } = *sent;
        let mut parts = split_files(files);
        if parts.is_empty() {
            // An increment adding nothing still moves the holder's set to
            // the new key.
            parts.push(Vec::new());
        }
        let mut answered: Option<String> = None;
        let mut mixed = false;
        let sources = self.sources(&holder.node_id, key);
        if sources.as_ref().is_some_and(Vec::is_empty) {
            return Pass::Done(Answer::NoSource);
        }
        for part in parts {
            let mut request = request(self, key, base, part);
            if let Some(sources) = &sources {
                // ALLOC: at most MAX_CONFIRM_SOURCES short ids a part.
                request.sources = sources.clone();
            }
            // A slot is waited for no longer than the round's timeout, so a
            // big list does not keep other shards waiting longer than that.
            let _slot = if spare {
                None
            } else {
                let Some(slot) = self.gates.slots.take(slot_by.min(deadline)) else {
                    return Pass::Done(Answer::Busy);
                };
                Some(slot)
            };
            match self.call(holder, &mut request, deadline, bulk) {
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
                Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy)) => {
                    return Pass::Done(Answer::NoSource);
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

impl ShardGate {
    /// Sends `request` to `holder` with the deadline and, for a drain's or
    /// a repair's ask, the bulk mark, unless the holder's process could not
    /// read them before; one that cannot is asked again at once without
    /// them, and not sent them again. A request naming sources is never
    /// sent without them: a holder that cannot read it is refused.
    fn call(
        &self,
        holder: &NodeLease,
        request: &mut CopyConfirmRequest,
        deadline: Instant,
        bulk: bool,
    ) -> Result<CopyConfirmResponse, LinkError> {
        let g = &self.gates;
        let flagged = !g.older.knows(&holder.ephemeral_id);
        if flagged {
            let left = deadline.saturating_duration_since(Instant::now());
            request.deadline_millis = Some(
                u64::try_from(left.as_millis())
                    .unwrap_or(u64::MAX)
                    .clamp(1, u64::from(u32::MAX)),
            );
            request.bulk = bulk;
        }
        g.stats.calls.fetch_add(1, Ordering::Relaxed);
        match g.link.confirm(holder, request, deadline) {
            Err(LinkError::Malformed) if flagged && request.sources.is_empty() => {
                g.older.note(&holder.ephemeral_id);
                g.stats.older_asks.fetch_add(1, Ordering::Relaxed);
                request.deadline_millis = None;
                request.bulk = false;
                g.stats.calls.fetch_add(1, Ordering::Relaxed);
                g.link.confirm(holder, request, deadline)
            }
            answer => answer,
        }
    }
}

/// The request for one part of a commit's list.
pub(super) fn request(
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
        release: false,
        // Set as the call is sent, for a holder that reads them.
        deadline_millis: None,
        bulk: false,
        sources: Vec::new(),
        claim: gate.claims(key),
    }
}
