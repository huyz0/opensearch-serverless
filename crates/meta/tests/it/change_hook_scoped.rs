//! docs/specs/meta-change-hint/SPEC.md AC-7: a change reaches the hook
//! installed for the store it was written through. Its own binary: the
//! hooks are process-wide.

use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator};
use oss_meta::{ClusterConfig, TOPIC_SETTINGS, install_change_hook};

type Seen = Arc<Mutex<Vec<String>>>;

fn hook(seen: &Seen) -> Arc<dyn Fn(&str) + Send + Sync> {
    let sink = Arc::clone(seen);
    Arc::new(move |t: &str| sink.lock().unwrap().push(t.to_owned()))
}

fn write(store: &Arc<dyn BlobStore>) {
    let config = ClusterConfig::new(Arc::clone(store), "").unwrap();
    let mut buf = vec![0u8; 1 << 16];
    config
        .update(&[("serverless.test.key", Some("1"))], &mut buf)
        .unwrap();
}

fn store() -> Arc<dyn BlobStore> {
    Arc::new(Emulator::new(64 << 20, 1))
}

#[test]
fn a_change_reaches_its_own_stores_hook_and_a_lone_hook_hears_every_store() {
    let (a, b, foreign) = (store(), store(), store());
    let (seen_a, seen_b): (Seen, Seen) = Default::default();
    let guard_a = install_change_hook(&a, hook(&seen_a));
    let _guard_b = install_change_hook(&b, hook(&seen_b));

    write(&a);
    assert_eq!(*seen_a.lock().unwrap(), [TOPIC_SETTINGS]);
    assert!(seen_b.lock().unwrap().is_empty());

    // Neither node wrote it: with two nodes in the process, nobody is told.
    write(&foreign);
    assert_eq!(*seen_a.lock().unwrap(), [TOPIC_SETTINGS]);
    assert!(seen_b.lock().unwrap().is_empty());

    // With one node left, a change through any store reaches it, as with a
    // single hook; the dropped one hears nothing more.
    drop(guard_a);
    write(&a);
    write(&foreign);
    assert_eq!(seen_a.lock().unwrap().len(), 1);
    assert_eq!(*seen_b.lock().unwrap(), [TOPIC_SETTINGS; 2]);
}
