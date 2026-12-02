//! docs/specs/reader-held-shards: a writer that finds a shard routed to it
//! held by another node tells its commit sink, once.

use super::*;

/// A commit sink keeping each holder this node learned.
#[derive(Default)]
struct Learned(Mutex<Vec<(String, String, u32, String)>>);

impl oss_node::writer::CommitSink for Learned {
    fn published(&self, _: &str, _: &str, _: u32, _: &[u8], _: bool) {}

    fn held_elsewhere(&self, index: &str, uuid: &str, shard: u32, holder: &str) {
        self.0.lock().expect("lock").push((
            index.to_owned(),
            uuid.to_owned(),
            shard,
            holder.to_owned(),
        ));
    }
}

#[test]
fn the_commit_sink_hears_once_of_the_holder_a_write_or_a_refresh_finds() {
    let r = rig(true);
    create(&r, "logs", "u1");
    held_by_node_2(&r);
    let learned = Arc::new(Learned::default());
    assert!(r.role.set_commit_sink(Arc::clone(&learned) as _));
    write(&r.role, "logs", "1");
    write(&r.role, "logs", "2");
    assert_eq!(
        *learned.0.lock().expect("lock"),
        [("logs".to_owned(), "u1".to_owned(), 0, "node-2".to_owned())],
        "once: the second write knows the holder"
    );
    // A refresh that finds the holder, on a node that knew none.
    let r = rig(true);
    create(&r, "logs", "u1");
    held_by_node_2(&r);
    let learned = Arc::new(Learned::default());
    assert!(r.role.set_commit_sink(Arc::clone(&learned) as _));
    assert_eq!(r.role.refresh(&info("logs", "u1"), 0), Ok(()));
    assert_eq!(learned.0.lock().expect("lock").len(), 1);
}
