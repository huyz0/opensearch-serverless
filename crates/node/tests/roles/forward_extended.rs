//! docs/specs/index-migration AC-6: where a forwarded bulk with the
//! extension may go.

use std::sync::{Arc, Mutex};

use oss_node::forward::ForwardError;
use oss_transport::actions::write::{BULK_ACTION, BULK_EXTENDED_ACTION, Versioned};

use super::forward::{Owner, lease_at, over, owner, request, serve_all, settled, world};

/// docs/specs/index-migration AC-6: a bulk carrying a client version or a
/// migration run goes only to an owner that reads it: a Java owner, which
/// refuses a message it did not read whole, is sent nothing, and a Rust
/// owner of an older build knows no action for it and refuses it.
#[test]
fn a_versioned_bulk_goes_only_to_an_owner_that_reads_it() {
    let mut versioned = request();
    versioned.migration = Some(3);
    versioned.operations[0].version = Some(Versioned::ExternalGte(4));
    let (old, taken) = owner();
    let address = old.address().to_string();
    let world = world(&address, true, settled());
    assert!(matches!(
        world.forwarder.bulk("owner", &versioned),
        Err(ForwardError::Unread)
    ));
    assert!(taken.lock().expect("lock").is_empty(), "nothing was sent");
    let rust = |address: &str| {
        let mut lease = lease_at(address);
        lease.version = Some(format!("{}test", oss_node::read_forward::BUILD_PREFIX));
        lease
    };
    let refused = over(&world, vec![rust(&address)]).bulk("owner", &versioned);
    assert!(
        matches!(refused, Err(ForwardError::Failed(_))),
        "an older build refuses the action: {refused:?}"
    );
    assert!(
        taken.lock().expect("lock").is_empty(),
        "nothing was applied"
    );
    let taken = Arc::new(Mutex::new(Vec::new()));
    let new = serve_all(
        Owner(Arc::clone(&taken)),
        &[BULK_ACTION, BULK_EXTENDED_ACTION],
    );
    let forwarder = over(&world, vec![rust(&new.address().to_string())]);
    for sent in [&versioned, &request()] {
        forwarder.bulk("owner", sent).expect("answered");
    }
    assert_eq!(*taken.lock().expect("lock"), [versioned, request()]);
}
