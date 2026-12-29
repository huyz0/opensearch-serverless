//! docs/specs/replication AC-13: a follower shard no writer holds is swept
//! by the janitor of the node its follow steps landed on.

use oss_blob::BlobStore;

use super::{LIVE, PATH, published_with_an_orphan, requests, rig};
use oss_node::writer::JanitorReport;

#[test]
fn a_follower_shard_a_step_landed_on_is_swept_until_its_follow_ends() {
    let r = rig();
    // A published shard with an older term's orphan, then let go by its
    // writer: from here on only follow steps land on it.
    let orphan = published_with_an_orphan(&r);
    let mut named = Vec::new();
    // LIST: the test reads which files the manifest names, before any sweep.
    r.store
        .list_prefix(PATH, None, 1000, &mut |key, _| {
            if key != orphan {
                named.push(key.to_owned());
            }
        })
        .expect("lists");
    assert!(!named.is_empty());
    assert_eq!(r.role.hibernate_idle(0, 10_000).hibernated, 1);
    assert_eq!(r.pass.run(LIVE), JanitorReport::default(), "nothing held");

    r.role.follow_landed("logs", "logs-uuid", 0, 2);
    assert_eq!(r.pass.run(LIVE).swept, 1);
    let second = r.pass.run(LIVE);
    assert_eq!((second.swept, second.deleted), (1, 1), "{second:?}");
    assert!(r.store.head(&orphan).expect("heads").is_none());
    for key in &named {
        assert!(r.store.head(key).expect("heads").is_some(), "{key} kept");
    }
    let before = requests(&r);
    assert_eq!(r.pass.run(LIVE), JanitorReport::default(), "rests");
    assert_eq!(requests(&r), before);

    // A later step makes it due again; once the follow ends it is forgotten.
    r.role.follow_landed("logs", "logs-uuid", 0, 3);
    r.role.follow_ended("logs-uuid");
    assert!(r.role.followed_shards().is_empty());
    let before = requests(&r);
    assert_eq!(r.pass.run(LIVE), JanitorReport::default());
    assert_eq!(requests(&r), before);
}
