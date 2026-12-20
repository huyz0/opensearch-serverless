//! The splits a group applies, as the starter hears of them: a child this
//! node is a replica of starts from its cut, and a split taken back drops
//! the child.

use std::sync::PoisonError;
use std::thread;

use oss_state::{Kv, NodeId};

use super::{ChildStarter, SplitSink};

impl SplitSink for ChildStarter {
    fn split_cancelled(&self, _parent: u64, child: u64) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        // Stopping a driver waits for it: not on the parent's driver.
        let _ = thread::Builder::new()
            .name(format!("state-drop-{child}"))
            .spawn(move || me.drop_child(child));
    }

    fn split(&self, _parent: u64, child: u64, replicas: Vec<NodeId>, kv: Box<Kv>) {
        self.known
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(child, replicas.clone());
        if !replicas.contains(&self.settings.me) || self.groups.get(child).is_some() {
            return;
        }
        let Some(me) = self.me.upgrade() else {
            return;
        };
        // The driver must not wait for a disk: the child starts on a thread
        // of its own.
        let _ = thread::Builder::new()
            .name(format!("state-child-{child}"))
            .spawn(move || {
                let _ = me.start(child, &replicas, Some(&kv));
            });
    }
}
