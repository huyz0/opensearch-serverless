//! docs/specs/ebs-disk-shed AC-3: the holder tells its copier a shard is
//! being answered from before its copy until after its record write; and
//! docs/specs/ebs-open-items AC-4: every answer is counted.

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

// docs/specs/ebs-repair-walk AC-2
#[test]
fn the_record_names_the_index_a_writer_said() {
    let f = fixture();
    assert!(matches!(
        f.holder.confirm(&ask(0)),
        CopyConfirmResponse::Confirmed { .. }
    ));
    let unnamed = oss_transport::actions::copy_confirm::CopyConfirmRequest {
        index_name: None,
        ..ask(1)
    };
    assert!(matches!(
        f.holder.confirm(&unnamed),
        CopyConfirmResponse::Confirmed { .. }
    ));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read_lines(&*f.state, "b/", "node-1", &mut |s, i| {
        found.push((s.to_owned(), i.map(str::to_owned)));
    })
    .unwrap();
    found.sort();
    assert_eq!(
        found,
        [
            ("uuid/0".to_owned(), Some("logs".to_owned())),
            ("uuid/1".to_owned(), None)
        ]
    );
}

// docs/specs/ebs-open-items AC-4
#[test]
fn every_answer_is_counted_by_outcome_and_class() {
    use std::time::Duration;

    use oss_transport::actions::copy_confirm::CopyConfirmRequest;

    let f = fixture();
    let answers = f.activity.answers();
    assert!(!answers.any(), "nothing answered yet");
    assert!(matches!(
        f.holder.confirm(&ask(0)),
        CopyConfirmResponse::Confirmed { .. }
    ));
    let bulk = CopyConfirmRequest {
        bulk: true,
        ..ask(1)
    };
    assert!(matches!(
        f.holder.confirm(&bulk),
        CopyConfirmResponse::Confirmed { .. }
    ));
    *f.copier.fail.lock().unwrap() = Some(CopyFailure::NoRoom);
    assert_eq!(f.holder.confirm(&ask(2)), refused(Refusal::NoRoom));
    *f.copier.fail.lock().unwrap() = None;
    f.node.draining.store(true, Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&bulk), refused(Refusal::Draining));
    // Waited past its deadline for a worker: refused before any copy.
    let late = CopyConfirmRequest {
        deadline_millis: Some(5),
        ..ask(3)
    };
    let answer = f.holder.confirm_after(&late, Duration::from_millis(5));
    assert_eq!(answer, refused(Refusal::Expired));
    let release = CopyConfirmRequest {
        release: true,
        ..ask(0)
    };
    assert!(matches!(
        f.holder.confirm(&release),
        CopyConfirmResponse::Confirmed { .. }
    ));
    assert!(answers.any());
    let copies = crate::copy_confirm::HolderCopies {
        gets: 4,
        runs: 3,
        bytes: 30,
    };
    assert_eq!(
        answers.json(copies),
        concat!(
            r#"{"confirmed":2,"released":1,"release_failed":0,"refused":{"draining":1,"#,
            r#""not_owned":0,"#,
            r#""not_valid":0,"busy":0,"copy_failed":0,"off":0,"no_room":1,"stale":0,"#,
            r#""need_whole":0,"expired":1,"no_peer_copy":0},"publish":3,"bulk":2,"gets":4,"runs":3,"#,
            r#""bytes":30}"#
        )
    );
    assert_eq!(f.activity.expired_count(), 1, "the drain's count too");
}
