//! The nodes a holder copies an `ebs` commit from (docs/specs/ebs-accept,
//! EA-ii-c and EA-v designs): this node first (the writer, or a draining
//! node, holds the commit's sets), then the holders it last saw confirm
//! this commit or an earlier one, newest first, while that same process is
//! live; never the object store. A repair's or drain's ask names the
//! holders and writer the commit's register names, live, after this node
//! when it holds the shard (a repair's coordinator may hold nothing), and
//! the shard's ranking last.

use oss_transport::actions::copy_confirm::{MAX_CONFIRM_SOURCE_BYTES, MAX_CONFIRM_SOURCES};

use std::sync::PoisonError;

use oss_cluster::copies::WriterCopy;

use super::plan::Key;
use super::{ShardGate, lease_of};

impl ShardGate {
    /// The sources a holder of this shard's commit copies from, when its
    /// index is on node disks: at most [`MAX_CONFIRM_SOURCES`], each id at
    /// most [`MAX_CONFIRM_SOURCE_BYTES`] (a longer one is left out), never
    /// `holder` itself, nor a holder remembered for a later commit than
    /// `key` or whose process has changed or left. `None` for a shard copied
    /// from the object store.
    pub(super) fn sources(&self, holder: &str, key: Key) -> Option<Vec<String>> {
        if !self.on_disks() {
            return None;
        }
        let leases = self.gates.leases.current();
        let now = (self.gates.clock)();
        let live = |id: &String| lease_of(&leases, id).is_some_and(|l| !l.is_expired_at(now));
        // Copied out, so no other lock of this gate is taken under it.
        // ALLOC: at most the manifest's holders and its writer, a repair's
        // or drain's ask only.
        let asked = self
            .disks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .named
            .clone();
        let (named, holds) = asked
            .as_ref()
            .map_or((&[][..], true), |(named, holds)| (named.as_slice(), *holds));
        // ALLOC: the ranking, a repair's or drain's ask only.
        let ranked: Vec<&str> = if asked.is_some() {
            let rule = self.rule(&self.gates.config());
            self.ranked(rule, WriterCopy::Absent, &leases, now)
        } else {
            Vec::new()
        };
        let state = self.state();
        let remembered = state
            .remembered
            .iter()
            .rev()
            .filter(|(node, held)| {
                held.key <= key
                    && lease_of(&leases, node).is_some_and(|l| l.ephemeral_id == held.ephemeral)
            })
            .map(|(node, _)| node);
        let me = std::iter::once(&self.gates.node_id).filter(|_| holds);
        let named = named.iter().filter(|id| live(id));
        // A repair's gates rank this node too: named only when it holds.
        let ranked = ranked
            .into_iter()
            .filter(|id| holds || *id != self.gates.node_id);
        let named = me
            .map(String::as_str)
            .chain(named.map(String::as_str))
            .chain(remembered.map(String::as_str))
            .chain(ranked)
            .filter(|id| *id != holder && !id.is_empty())
            .filter(|id| id.len() <= MAX_CONFIRM_SOURCE_BYTES);
        // ALLOC: at most MAX_CONFIRM_SOURCES ids of at most 64 bytes.
        let mut sources: Vec<String> = Vec::with_capacity(MAX_CONFIRM_SOURCES);
        for id in named {
            if sources.len() == MAX_CONFIRM_SOURCES {
                break;
            }
            if !sources.iter().any(|s| s == id) {
                // ALLOC: as above.
                sources.push(id.to_owned());
            }
        }
        Some(sources)
    }
}
