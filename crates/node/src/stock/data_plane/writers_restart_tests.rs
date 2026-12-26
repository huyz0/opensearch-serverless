use std::sync::Arc;

use oss_blob::Emulator;

use super::super::engine::Engine;
use super::tests::{copy, found, hybrid, member, member_as, write};

/// After a full restart every member is back under its `node.name`, so a
/// head's holder is listed again: the head names the dead process, whose
/// lease the new process has replaced, so the shard is taken over at once,
/// by another member or by the member itself, and its acknowledged writes
/// replayed.
#[test]
fn a_head_held_by_a_restarted_members_old_process_is_taken_over() {
    let state = hybrid();
    for by_itself in [false, true] {
        let store = Arc::new(Emulator::new(1 << 30, 7));
        let old = member_as(&store, "member-1", "process-1");
        old.writers.open(&state, &copy(&state, true)).unwrap();
        assert!(write(&old.writers, "a").failure.is_none());
        // The process dies; its node comes back under the same name.
        let back = member_as(&store, "member-1", "process-2");
        let taker = if by_itself {
            back
        } else {
            let two = member(&store, "member-2");
            two.writers.open(&state, &copy(&state, false)).unwrap();
            two
        };
        if by_itself {
            taker.writers.open(&state, &copy(&state, true)).unwrap();
        } else {
            taker.writers.promote(&state, &copy(&state, true)).unwrap();
        }
        assert!(
            found(&taker.writers, "a"),
            "the acknowledged write survives"
        );
        assert!(write(&taker.writers, "b").failure.is_none());
        drop(old);
    }
}
