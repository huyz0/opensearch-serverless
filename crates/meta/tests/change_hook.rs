//! docs/specs/meta-change-hint/SPEC.md: a landed change reaches the process's
//! hook. One test owns the process-wide hook.

use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator};
use oss_meta::{AlertRegistry, ClusterConfig, TOPIC_SCHEDULES, TOPIC_SETTINGS, set_change_hook};

#[test]
fn a_settings_write_and_a_registration_reach_the_hook() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    set_change_hook(Arc::new(move |t: &str| {
        sink.lock().unwrap().push(t.to_owned())
    }));
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));

    let config = ClusterConfig::new(Arc::clone(&store), "").unwrap();
    let mut buf = vec![0u8; 1 << 16];
    config
        .update(&[("serverless.test.key", Some("1"))], &mut buf)
        .unwrap();
    assert_eq!(*seen.lock().unwrap(), [TOPIC_SETTINGS.to_owned()]);

    AlertRegistry::new(store, "")
        .unwrap()
        .register("acme")
        .unwrap();
    assert_eq!(
        *seen.lock().unwrap(),
        [TOPIC_SETTINGS.to_owned(), TOPIC_SCHEDULES.to_owned()]
    );
}
