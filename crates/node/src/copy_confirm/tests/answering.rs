//! docs/specs/ebs-disk-shed AC-3: the holder tells its copier a shard is
//! being answered from before its copy until after its record write.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_transport::actions::copy_confirm::{CopyConfirmResponse, Refusal};

use super::{CopyFailure, ask, fixture, recorded, refused};

// docs/specs/ebs-disk-shed AC-3
#[test]
fn a_shard_is_answering_from_before_its_copy_until_after_its_record_write() {
    let f = fixture();
    let state = Arc::clone(&f.state);
    *f.copier.at_end.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(recorded(&state), ["uuid/0"], "recorded before the end");
    }));
    let answers = Arc::clone(&f.copier);
    *f.copier.during.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(*answers.answers.lock().unwrap(), ["begin uuid/0"]);
    }));
    assert!(matches!(
        f.holder.confirm(&ask(0)),
        CopyConfirmResponse::Confirmed { .. }
    ));
    assert_eq!(
        *f.copier.answers.lock().unwrap(),
        ["begin uuid/0", "end uuid/0"]
    );
    // A failed copy ends too; a refusal before the copy never begins.
    *f.copier.at_end.lock().unwrap() = None;
    *f.copier.fail.lock().unwrap() = Some(CopyFailure::Busy);
    assert_eq!(f.holder.confirm(&ask(1)), refused(Refusal::Busy));
    f.node.draining.store(true, Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&ask(2)), refused(Refusal::Draining));
    assert_eq!(
        *f.copier.answers.lock().unwrap(),
        ["begin uuid/0", "end uuid/0", "begin uuid/1", "end uuid/1"]
    );
}
