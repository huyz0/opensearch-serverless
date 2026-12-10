//! docs/specs/ebs-recopy-time AC-2 and AC-4, the holder's side: an ask
//! that waited for a worker past the time its asker gave it copies nothing
//! and is refused, one in time copies as before, and an ask with the bulk
//! mark copies as the bulk class.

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

/// Records which class each copy came as.
#[derive(Default)]
struct Classes(std::sync::Mutex<Vec<bool>>);

impl crate::copy_confirm::CopyFiles for Classes {
    fn copy(
        &self,
        _: (&str, Option<&str>),
        _: oss_cluster::pins::CommitKey,
        _: oss_cluster::pins::Files,
        _: &[oss_transport::actions::copy_confirm::CopyFile],
    ) -> Result<(), crate::copy_confirm::CopyFailure> {
        self.0.lock().unwrap().push(false);
        Ok(())
    }

    fn copy_bulk(
        &self,
        _: (&str, Option<&str>),
        _: oss_cluster::pins::CommitKey,
        _: oss_cluster::pins::Files,
        _: &[oss_transport::actions::copy_confirm::CopyFile],
    ) -> Result<(), crate::copy_confirm::CopyFailure> {
        self.0.lock().unwrap().push(true);
        Ok(())
    }

    fn release(&self, _: &str, _: u64) -> Result<(), crate::copy_confirm::CopyFailure> {
        Ok(())
    }
}

// docs/specs/ebs-recopy-time AC-4
#[test]
fn a_bulk_ask_copies_as_the_bulk_class_and_a_writers_ask_as_the_publish_class() {
    use std::sync::Arc;
    let f = fixture();
    let classes = Arc::new(Classes::default());
    let holder = crate::copy_confirm::Holder::new(
        Arc::clone(&classes) as Arc<dyn crate::copy_confirm::CopyFiles>,
        Arc::clone(&f.record),
        Arc::clone(&f.node) as Arc<dyn crate::copy_confirm::HolderState>,
        Arc::default(),
    );
    let bulk = with_deadline(10_000);
    let publish = CopyConfirmRequest {
        bulk: false,
        ..with_deadline(10_000)
    };
    for ask in [&bulk, &publish] {
        assert!(matches!(
            holder.confirm(ask),
            CopyConfirmResponse::Confirmed { .. }
        ));
    }
    assert_eq!(*classes.0.lock().unwrap(), [true, false]);
}
