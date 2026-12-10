//! docs/specs/ebs-recopy-time AC-2, the holder's side: an ask that waited
//! for a worker past the time its asker gave it copies nothing and is
//! refused; one in time copies as before.

use std::time::Duration;

use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse, Refusal};

use super::{ask, fixture, recorded, refused};

fn with_deadline(millis: u64) -> CopyConfirmRequest {
    CopyConfirmRequest {
        deadline_millis: Some(millis),
        bulk: true,
        ..ask(3)
    }
}

#[test]
fn an_ask_that_waited_past_its_deadline_copies_nothing_and_is_refused() {
    let f = fixture();
    let late = f
        .holder
        .confirm_after(&with_deadline(100), Duration::from_millis(100));
    assert_eq!(late, refused(Refusal::Expired));
    assert!(f.copier.asked.lock().unwrap().is_empty(), "no copy");
    assert!(recorded(&f.state).is_empty(), "no record written");
    assert_eq!(f.activity.expired_count(), 1);
    assert_eq!(
        f.activity.quiet_for(),
        Some(Duration::MAX),
        "never in flight, nothing confirmed"
    );
}

#[test]
fn an_ask_in_time_or_without_a_deadline_copies_as_before() {
    let f = fixture();
    let confirmed = CopyConfirmResponse::Confirmed {
        ephemeral_id: "e1".to_owned(),
    };
    let in_time = f
        .holder
        .confirm_after(&with_deadline(100), Duration::from_millis(99));
    assert_eq!(in_time, confirmed);
    let unbounded = f.holder.confirm_after(&ask(4), Duration::from_secs(3600));
    assert_eq!(unbounded, confirmed);
    assert_eq!(f.copier.asked.lock().unwrap().len(), 2);
    assert_eq!(recorded(&f.state), ["uuid/3", "uuid/4"]);
    assert_eq!(f.activity.expired_count(), 0);
}

#[test]
fn a_release_is_applied_however_long_it_waited() {
    let f = fixture();
    let release = CopyConfirmRequest {
        files: Vec::new(),
        release: true,
        ..with_deadline(1)
    };
    let answer = f.holder.confirm_after(&release, Duration::from_secs(60));
    assert!(matches!(answer, CopyConfirmResponse::Confirmed { .. }));
    assert_eq!(f.copier.released.lock().unwrap().len(), 1);
    assert_eq!(f.activity.expired_count(), 0);
}
