//! Which requests are answered here and which go to a Java node.

use std::sync::atomic::Ordering;

use super::super::upstreams::Known;
use super::{Rig, get, recorded, rig, rig_on};

#[test]
fn what_no_route_takes_is_forwarded() {
    let rig = rig();
    for path in [
        "/rig-a/_search",
        "/_cat/nodes?v",
        "/",
        "/_cluster/state/metadata/x/y/z",
    ] {
        assert_eq!(get(&rig, path), (200, "forwarded".to_owned()), "{path}");
    }
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 4);
}

#[test]
fn with_the_security_plugin_local_reads_are_forwarded_too() {
    let rig = rig();
    super::super::view::publish(&rig.committed, recorded(16));
    assert_eq!(get(&rig, "/_cluster/health?local=true").0, 200);
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 100 << 20,
        security: true,
        checked: true,
        ..Known::default()
    });
    for path in [
        "/_cluster/health?local=true",
        "/_cluster/state/version?local=true",
    ] {
        assert_eq!(get(&rig, path), (200, "forwarded".to_owned()), "{path}");
    }
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 100 << 20,
        security: false,
        checked: true,
        ..Known::default()
    });
    assert_ne!(get(&rig, "/_cluster/health?local=true").1, "forwarded");
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 2);
}

#[test]
fn off_loopback_a_local_read_waits_until_every_node_has_answered() {
    let rig = rig_on(false);
    super::super::view::publish(&rig.committed, recorded(16));
    let unknown = |rig: &Rig| {
        let (status, body) = get(rig, "/_cluster/health?local=true");
        status == 503 && body.contains("security plugin")
    };
    assert!(unknown(&rig), "nothing said yet");
    // A node has not answered: the plugin's absence is not known.
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 1,
        security: false,
        checked: false,
        ..Known::default()
    });
    assert!(unknown(&rig), "a silent node");
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 1,
        security: false,
        checked: true,
        ..Known::default()
    });
    assert_eq!(get(&rig, "/_cluster/health?local=true").0, 200);
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
    // With the plugin, a malformed local read is the plugin's to refuse.
    rig.upstreams.set(Known {
        bases: vec!["http://127.0.0.1:1".to_owned()],
        max_body: 1,
        security: true,
        checked: false,
        ..Known::default()
    });
    assert_eq!(get(&rig, "/_cluster/health?local=maybe").1, "forwarded");
}
