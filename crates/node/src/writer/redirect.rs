//! Where a shard another live node holds is written: this node asks that
//! node instead of opening the shard.

use std::collections::HashMap;

use oss_rest::{Exception, Meta};
use oss_transport::actions::held::Place;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned, item_result};
use oss_writer::index::Written;

use super::{Failure, NOT_OWNER, OpenRefused, WriterRole, lock, unavailable};

/// The holder of each shard another live node holds, by index uuid and shard.
pub(super) type Redirects = HashMap<(String, u32), String>;

/// The most shards whose holder is remembered; a full memory is cleared, as
/// the steering memory's is. A forgotten holder is learned again from the
/// next refusal, so the bound costs a refused open, never a write.
pub(super) const REDIRECTS_KEPT: usize = 16_384;

/// Remembers `holder` for `key` in `map`, clearing it first when it holds
/// `cap` entries and `key` is not one; answers the holder it replaced.
pub(super) fn remember(
    map: &mut Redirects,
    key: (String, u32),
    holder: &str,
    cap: usize,
) -> Option<String> {
    if map.len() >= cap && !map.contains_key(&key) {
        map.clear();
    }
    // ALLOC: one entry a shard another node holds, bounded by `cap`.
    map.insert(key, holder.to_owned())
}

impl WriterRole {
    /// Whether the group's shard is held here; otherwise who owns it.
    pub(crate) fn owner(&self, index: &IndexInfo, shard: u32) -> Owner {
        if self.held(&index.uuid, shard) {
            Owner::Local
        } else if let Some(holder) = self.redirect(&index.uuid, shard) {
            Owner::Node(holder)
        } else {
            // Steering only moves a shard the routes would open here: one
            // another node owns stays where the routes put it.
            match self.routes.owner(index, shard) {
                Owner::Local => self.steer(index, shard).map_or(Owner::Local, Owner::Node),
                owner @ Owner::Node(_) => owner,
            }
        }
    }

    /// Where shard `shard` of index `uuid` is, as this node knows from
    /// memory alone: held here; else held by the node it lately handed the
    /// shard to, the holder a write here was refused for, or the node it
    /// steered the shard to; else not known. No head is read, so asking
    /// costs no request.
    pub fn place_of(&self, uuid: &str, shard: u32) -> Place {
        if self.held(uuid, shard) {
            return Place::Held;
        }
        self.handed_lately(uuid, shard)
            .or_else(|| self.redirect(uuid, shard))
            .or_else(|| self.steered_to(uuid, shard))
            .map_or(Place::Unknown, Place::Moved)
    }

    /// Remembers that `holder` holds `shard` of `index`, and tells the
    /// commit sink when that is news, so the readers this node keeps for the
    /// shard are named to the holder.
    pub(super) fn learn_holder(&self, index: &IndexInfo, shard: u32, holder: &str) {
        let before = remember(
            &mut lock(&self.redirects),
            (index.uuid.clone(), shard),
            holder,
            REDIRECTS_KEPT,
        );
        if before.as_deref() != Some(holder)
            && let Some(sink) = self.commits.get()
        {
            sink.held_elsewhere(&index.name, &index.uuid, shard, holder);
        }
    }

    /// Forgets the node remembered to hold `shard` of index `uuid`, after
    /// a forward or a seal there failed.
    pub(super) fn forget_holder(&self, uuid: &str, shard: u32) {
        // ALLOC: one key a forgotten holder.
        lock(&self.redirects).remove(&(uuid.to_owned(), shard));
    }

    /// The live node known to hold a shard this node does not.
    pub(super) fn redirect(&self, uuid: &str, shard: u32) -> Option<String> {
        // ALLOC: one key a lookup.
        lock(&self.redirects)
            .get(&(uuid.to_owned(), shard))
            .cloned()
    }

    /// Sends a group to `node`, and while `serverless.write.hold_millis`
    /// allows, places it again, on whoever owns the shard now, as long as it
    /// reached no one (the owner refused the connection or its lease is
    /// gone). It then waits for the new owner instead of failing.
    pub(crate) fn forward(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        self.forward_from(&super::hold::BulkHold::start(), node, index, shard, group)
    }

    /// [`Self::forward`] with the hold window counted from `started`, the
    /// start of the bulk, so groups sent in later waves share its one window.
    /// A group stops waiting once `peer`, the client of the bulk, has gone:
    /// nobody is left to read the answer.
    pub(crate) fn forward_from(
        &self,
        bulk: &super::hold::BulkHold,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        let mut results = self.forward_once(node, index, shard, group);
        let window = self.hold.window();
        if window.is_zero() || !results.first().is_some_and(reached_no_one) {
            return results;
        }
        // A group past the node's cap fails at once, as it did without the
        // hold: a held group pins a request thread.
        let Some(_place) = self.hold.enter_for(bulk) else {
            return results;
        };
        // The window counts from the first send; one that cannot be added is
        // no window.
        let Some(until) = bulk.started.checked_add(window) else {
            return results;
        };
        let mut last = node.to_owned();
        let mut attempt = 0u32;
        while results.first().is_some_and(reached_no_one) {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                break;
            }
            if bulk.client_gone() {
                break;
            }
            self.hold.sleep(super::hold::pause(attempt).min(left));
            if self.hold.stopped() || bulk.client_gone() {
                break;
            }
            attempt = attempt.saturating_add(1);
            results = match self.routes.owner(index, shard) {
                Owner::Node(next) => {
                    // A resend waits no longer than what is left of the window.
                    let left = until.saturating_duration_since(std::time::Instant::now());
                    let sent = crate::forward::capped(left.max(super::hold::MIN_RESEND), || {
                        self.forward_once(&next, index, shard, group)
                    });
                    last = next;
                    sent
                }
                // This node owns it now: one take, whose answer is final, so
                // a real open failure is not retried into the window's end.
                // A head that still names the owner that refused (its lease
                // has not run out where the head is read) is no answer yet:
                // the group waits on, and the head is read again.
                Owner::Local => match self.try_take(&last, index, shard, group, results) {
                    Taken::Answered(answer) => return answer,
                    Taken::HeldBy(refused) => refused,
                },
            };
        }
        results
    }

    /// Sends a group to `node` once, forgetting where a shard is held when
    /// the node could not apply it.
    fn forward_once(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        let mut results = self.routes.forward(node, index, shard, group);
        if results.first().is_some_and(refused_as_gone) {
            // Nothing reached the owner and its lease is revoked: place the
            // group again, once, on whoever owns the shard now.
            results = match self.routes.owner(index, shard) {
                Owner::Node(next) if next != node => {
                    self.routes.forward(&next, index, shard, group)
                }
                // The view still places the shard on the owner whose lease ran
                // out (docs/specs/host-loss-writes: a lapsed owner is not marked
                // departed): the group goes where placement names without it,
                // so the shard is taken by the next owner, which its readers
                // tell (docs/specs/reader-held-shards), not by whichever node
                // the write entered.
                // When that owner is gone too (a stopped zone), this node
                // takes the shard as before.
                Owner::Node(_) => match self.routes.owner_without(index, shard, node) {
                    Owner::Node(next) if next != node => {
                        let sent = self.routes.forward(&next, index, shard, group);
                        if sent.first().is_some_and(refused_as_gone) {
                            self.take_after_refusal(node, index, shard, group, sent)
                        } else {
                            sent
                        }
                    }
                    _ => self.take_after_refusal(node, index, shard, group, results),
                },
                // Applied here or sent where the head names, never forwarded
                // through this method again.
                Owner::Local => self.take_after_refusal(node, index, shard, group, results),
            };
        }
        if results
            .iter()
            .any(|r| matches!(r, ItemResult::Failed { status, .. } if *status >= 500))
        {
            self.forget_holder(&index.uuid, shard);
            self.unsteer(&index.uuid, shard);
        }
        if results.first().is_some_and(refused_as_not_owner) {
            return self.take_after_refusal(node, index, shard, group, results);
        }
        results
    }

    /// A peer that answered it does not own the shard: the placement named it,
    /// but the shard head does not. Reads the head as a write would and
    /// applies the group where it names, once; if the head names no one else,
    /// this node takes the shard, as the peer's own convention for a refused
    /// steered write says the sender does.
    fn take_after_refusal(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        refused: Vec<ItemResult>,
    ) -> Vec<ItemResult> {
        match self.try_take(node, index, shard, group, refused) {
            Taken::Answered(answer) | Taken::HeldBy(answer) => answer,
        }
    }

    /// [`Self::take_after_refusal`], telling a refusal because the head still
    /// names `node` from every other answer.
    fn try_take(
        &self,
        node: &str,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        refused: Vec<ItemResult>,
    ) -> Taken {
        // A node that is leaving still names itself on the head of a shard it
        // has not given back yet: the head is read again until it is, for as
        // long as the node needs to hand its shards over.
        let leaving = refused.first().is_some_and(refused_as_leaving);
        let until = std::time::Instant::now().checked_add(LEAVING_WAIT);
        let mut reads = 0u32;
        loop {
            match self.slot_or_open(index, shard) {
                Ok(slot) => {
                    let outcomes = self.group_on(slot, index, shard, group);
                    return Taken::Answered(self.answer(index, shard, group, outcomes));
                }
                Err(OpenRefused {
                    holder: Some(holder),
                    ..
                }) if holder != node => {
                    self.learn_holder(index, shard, &holder);
                    return Taken::Answered(self.routes.forward(&holder, index, shard, group));
                }
                Err(OpenRefused {
                    holder: Some(_), ..
                }) if leaving && until.is_none_or(|u| std::time::Instant::now() < u) => {
                    std::thread::sleep(leaving_pause(reads));
                    reads = reads.saturating_add(1);
                }
                Err(OpenRefused {
                    holder: Some(_), ..
                }) => return Taken::HeldBy(refused),
                Err(_) => return Taken::Answered(refused),
            }
        }
    }

    /// Applies a group to a shard held here, staged and acknowledged as a
    /// bulk answers its items.
    pub fn apply_group(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        self.apply_group_from(index, shard, group, false)
    }

    /// [`Self::apply_group`] for a group that entered at this node: one for a
    /// shard handed back since it was found held here goes on to the new
    /// holder, as a sender told so would send it.
    pub(super) fn apply_entered(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
    ) -> Vec<ItemResult> {
        self.apply_group_from(index, shard, group, true)
    }

    fn apply_group_from(
        &self,
        index: &IndexInfo,
        shard: u32,
        group: &[Planned<'_>],
        entered: bool,
    ) -> Vec<ItemResult> {
        if !self.lease_standing() {
            return Self::lapsed_results(group);
        }
        // Before any shard is opened or woken: a refused write costs nothing.
        if let Some(reason) = self.splits.guards.frozen.refusal(&index.name) {
            // ALLOC: one outcome an item of the group.
            let refused = group
                .iter()
                .map(|_| Err(Failure::Unavailable(reason.clone())));
            return items_of(refused.collect(), index, shard);
        }
        // A unit a split here retired: its halves take the group.
        if let Some(split) = self.splits.get(&index.uuid, shard) {
            return self.apply_split(index, split, group);
        }
        let outcomes = if self.held(&index.uuid, shard) {
            let outcomes = self.group(index, shard, group);
            // Handed back or split while this group waited: nothing of it
            // was applied, so the shard's new owner is sent all of it.
            if let Some(Err(Failure::Moved(to))) = outcomes.first()
                && outcomes.iter().all(|o| matches!(o, Err(Failure::Moved(_))))
            {
                if let Some(split) = self.splits.get(&index.uuid, shard) {
                    return self.apply_split(index, split, group);
                }
                // ALLOC: one id, on a group racing a hand-back.
                let to = to.clone();
                return self.forward(&to, index, shard, group);
            }
            outcomes
        } else if let Some(to) = self.handed_to(index, shard) {
            if entered {
                return self.forward(&to, index, shard, group);
            }
            super::moved(group.len(), &to)
        } else if let Some(holder) = self.redirect(&index.uuid, shard) {
            return self.forward(&holder, index, shard, group);
        } else {
            match self.slot_or_open(index, shard) {
                Ok(slot) => self.group_on(slot, index, shard, group),
                Err(OpenRefused {
                    holder: Some(holder),
                    ..
                }) => {
                    self.learn_holder(index, shard, &holder);
                    return self.forward(&holder, index, shard, group);
                }
                Err(refused) => unavailable(group.len(), || refused.reason.clone()),
            }
        };
        self.answer(index, shard, group, outcomes)
    }
}

/// What a take after a refusal came to.
enum Taken {
    /// The group's answer: applied here, sent to the holder the head named,
    /// or the refusal, when the open failed for another reason.
    Answered(Vec<ItemResult>),
    /// The refusal: the head still names the node that refused.
    HeldBy(Vec<ItemResult>),
}

/// Whether a node refused a forward because it is stopping.
fn refused_as_leaving(result: &ItemResult) -> bool {
    matches!(result, ItemResult::Failed { error, .. } if error.reason().contains("[serverless:leaving]"))
}

/// The longest a group waits for a leaving node to give its shard back.
const LEAVING_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// How long it waits before the second read of the head; each wait after it
/// doubles, to [`LEAVING_PAUSE_MAX`], so a group reads the head about ten
/// times in [`LEAVING_WAIT`] and not once every few milliseconds.
const LEAVING_PAUSE: std::time::Duration = std::time::Duration::from_millis(25);

/// The longest wait between two reads of the head.
const LEAVING_PAUSE_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// The wait after the `read`th read of the head.
fn leaving_pause(read: u32) -> std::time::Duration {
    LEAVING_PAUSE
        .saturating_mul(1u32.checked_shl(read).unwrap_or(u32::MAX))
        .min(LEAVING_PAUSE_MAX)
}

/// Whether a forward found its owner gone before sending anything.
fn refused_as_gone(result: &ItemResult) -> bool {
    matches!(result, ItemResult::Failed { error, .. } if error.kind() == crate::cluster_owner::OWNER_GONE)
}

/// Whether a forward reached no one: the owner refused the connection, its
/// host could not be reached before anything was sent, or its lease is
/// gone. Nothing was applied, so the group may be placed again.
fn reached_no_one(result: &ItemResult) -> bool {
    refused_as_gone(result)
        || matches!(result, ItemResult::Failed { status: 503, error }
            if error.reason().ends_with(crate::cluster_owner::REFUSED_MARK)
                || error.reason().ends_with(crate::cluster_owner::UNREACHED_MARK))
}

/// Whether a forward was refused because the peer does not own the shard.
fn refused_as_not_owner(result: &ItemResult) -> bool {
    matches!(result, ItemResult::Failed { error, .. } if error.kind() == NOT_OWNER)
}

/// The type a refused write answers with: a pinned module that could not run
/// the shard's open or its replay is named, so a caller can tell it from the
/// node log's own failures.
fn unavailable_kind(reason: &str) -> &'static str {
    if reason.starts_with("extension_replay_failed") {
        "extension_replay_failed"
    } else if reason.starts_with("extension_unavailable") {
        "extension_unavailable"
    } else if reason.starts_with(super::migrate::moving::FROZEN) {
        super::migrate::moving::FROZEN
    } else if reason.starts_with(super::migrate::moving::SEALED) {
        super::migrate::moving::SEALED
    } else {
        "node_log_exception"
    }
}

/// The items of a group as a bulk answers them.
pub(super) fn items_of(
    outcomes: Vec<Result<Written, Failure>>,
    index: &IndexInfo,
    shard: u32,
) -> Vec<ItemResult> {
    outcomes
        .into_iter()
        .map(|outcome| match outcome {
            Ok(w) => item_result(Ok(w), index, shard),
            Err(Failure::Refused(r)) => item_result(Err(r), index, shard),
            Err(Failure::Throttled(reason)) => ItemResult::Failed {
                status: 429,
                error: Exception::new("es_rejected_execution_exception", reason)
                    // ALLOC: three short fields an item that failed.
                    .with_meta("index", Meta::Str(index.name.clone()))
                    .with_meta("shard", Meta::Str(shard.to_string()))
                    .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
            },
            Err(Failure::Diverted(..)) => ItemResult::Failed {
                status: 503,
                // ALLOC: error path; one message.
                error: Exception::new(
                    NOT_OWNER,
                    "the index is migrating: write through its alias again",
                ),
            },
            Err(Failure::Moved(node)) => ItemResult::Failed {
                status: 503,
                error: Exception::new(
                    NOT_OWNER,
                    // ALLOC: error path; one message.
                    format!("[{}][{shard}] was handed back to node [{node}]", index.name),
                )
                // ALLOC: three short fields an item that failed.
                .with_meta("index", Meta::Str(index.name.clone()))
                .with_meta("shard", Meta::Str(shard.to_string()))
                .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
            },
            Err(Failure::Unavailable(reason)) => ItemResult::Failed {
                status: 503,
                error: Exception::new(unavailable_kind(&reason), reason)
                    // ALLOC: three short fields an item that failed.
                    .with_meta("index", Meta::Str(index.name.clone()))
                    .with_meta("shard", Meta::Str(shard.to_string()))
                    .with_meta("index_uuid", Meta::Str(index.uuid.clone())),
            },
        })
        .collect()
}

#[cfg(test)]
mod tests;
