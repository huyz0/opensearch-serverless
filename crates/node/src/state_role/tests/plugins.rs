//! The plugins' registers on the state group over the real transport
//! (`#[cfg(test)]`, docs/specs/ebs-state-role AC-33).

use super::*;
use oss_blob::{BlobStore, Emulator, StateStore};

const BASE: &str = "b/";

#[test]
fn plugin_registers_live_in_the_group_not_the_bucket() {
    let cluster = Cluster::new("plugins", settings());
    cluster.wait("a leader", |c| c.leader().is_some());
    let blob: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    // The registers go through the root map to the first range, as on a node.
    let ranges = super::split::started(&cluster);
    super::split::retry("bootstrap", || ranges.bootstrap(GROUP).ok());
    let state: Arc<dyn StateStore> = Arc::new(ranges);
    let _guard = oss_meta::install_plugin_state(&blob, Arc::clone(&state));

    // The schedule registry and its claims.
    let registry = oss_meta::AlertRegistry::new(Arc::clone(&blob), BASE).unwrap();
    registry.register("acme").unwrap();
    assert!(registry.is_registered("acme").unwrap());
    let first = registry.claim("acme", "m1", 1, None).unwrap();
    assert!(first.won);
    let second = registry
        .claim("acme", "m1", 2, Some(first.generation))
        .unwrap();
    assert!(second.won);

    // Monitors and their alerts.
    let monitors = oss_meta::Monitors::new(&blob, BASE, "acme").unwrap();
    let put = monitors
        .put(
            "m1",
            b"{}",
            true,
            "period:1:MINUTES",
            1,
            oss_meta::PutGuard::Any,
        )
        .unwrap();
    assert!(matches!(put, oss_meta::PutOutcome::Stored(_)));
    let alerts = oss_meta::Alerts::new(&blob, BASE, "acme", "m1").unwrap();
    assert!(alerts.change(|_| Ok(Some(b"a".to_vec()))).unwrap());
    assert!(monitors.delete("m1").unwrap().is_some());

    // The registers are in the group; the bucket holds none of them.
    let index = oss_format::monitor_index_key(BASE, "acme").unwrap();
    let set = oss_format::alert_set_key(BASE, "acme", "m1").unwrap();
    let mut buf = vec![0u8; 1 << 20];
    for key in [&index, &set] {
        assert!(
            blob.read_register(key, &mut buf).unwrap().is_none(),
            "{key}"
        );
        assert!(state.read(key, &mut buf).unwrap().is_some(), "{key}");
    }
}
