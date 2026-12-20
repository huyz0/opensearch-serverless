//! docs/specs/ebs-copy-confirm AC-6 to AC-10: the holder over fakes.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use oss_blob::{BlobError, BlobResult, ListPage, MemState, RegisterRead, StateStore, SwapOutcome};
use oss_cluster::holdings::Holdings;
use oss_cluster::pins::{CommitKey, Files};
use oss_transport::actions::copy_confirm::{
    COPY_CONFIRM_ACTION, CopyConfirmRequest, CopyConfirmResponse, CopyFile, Refusal,
};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;
mod answering;
mod batch;
mod flags;
mod own;
use super::{Activity, ConfirmHandler, CopyFailure, CopyFiles, GroupRecord, Holder, HolderState};

/// A `MemState` that counts swaps and can hold its next swap until let go.
struct Gated {
    inner: MemState,
    swaps: AtomicUsize,
    /// Reads of an owner register.
    reads: AtomicUsize,
    hold_next: AtomicBool,
    /// Each swap after the hold point fails with this while set.
    fail_swaps: Mutex<Option<BlobError>>,
    /// Each owner register read fails with this while set.
    fail_reads: Mutex<Option<BlobError>>,
    /// The next swap panics.
    panic_next: AtomicBool,
    held: Mutex<bool>,
    changed: Condvar,
}

impl Gated {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: MemState::new(16 << 20),
            swaps: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            hold_next: AtomicBool::new(false),
            fail_swaps: Mutex::new(None),
            fail_reads: Mutex::new(None),
            panic_next: AtomicBool::new(false),
            held: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    /// Waits until a swap is held.
    fn wait_held(&self) {
        let mut held = self.held.lock().unwrap();
        while !*held {
            held = self.changed.wait(held).unwrap();
        }
    }

    fn release(&self) {
        *self.held.lock().unwrap() = false;
        self.changed.notify_all();
    }
}

impl StateStore for Gated {
    fn read(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        if key.ends_with("/owner") {
            self.reads.fetch_add(1, Ordering::Relaxed);
        }
        if key.ends_with("/owner")
            && let Some(e) = self.fail_reads.lock().unwrap().clone()
        {
            return Err(e);
        }
        self.inner.read(key, buf)
    }

    fn swap(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.swaps.fetch_add(1, Ordering::Relaxed);
        if self.hold_next.swap(false, Ordering::Relaxed) {
            let mut held = self.held.lock().unwrap();
            *held = true;
            self.changed.notify_all();
            while *held {
                held = self.changed.wait(held).unwrap();
            }
            return self.inner.swap(key, expected, value);
        }
        assert!(
            !self.panic_next.swap(false, Ordering::Relaxed),
            "planted panic"
        );
        if let Some(e) = self.fail_swaps.lock().unwrap().clone() {
            return Err(e);
        }
        self.inner.swap(key, expected, value)
    }

    fn create(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.inner.create(key, value)
    }

    fn delete(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.inner.delete(key, expected)
    }

    fn list(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        // LIST: the fake passes it through; the holder never lists.
        self.inner.list(prefix, start_after, max_keys, visit)
    }
}

/// A copier recording what it was asked, failing as told, and running a
/// hook while it copies.
#[derive(Default)]
struct FakeCopier {
    asked: Mutex<Vec<(String, usize)>>,
    shapes: Mutex<Vec<(CommitKey, Files)>>,
    fail: Mutex<Option<CopyFailure>>,
    during: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    released: Mutex<Vec<(String, u64)>>,
    /// Each `begin` and `end`, in order.
    answers: Mutex<Vec<String>>,
    /// Run at each `end`.
    at_end: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl CopyFiles for FakeCopier {
    fn copy(
        &self,
        (shard, _): (&str, Option<&str>),
        key: CommitKey,
        shape: Files,
        files: &[CopyFile],
    ) -> Result<(), CopyFailure> {
        self.shapes.lock().unwrap().push((key, shape));
        self.asked
            .lock()
            .unwrap()
            .push((shard.to_owned(), files.len()));
        if let Some(hook) = self.during.lock().unwrap().take() {
            hook();
        }
        self.fail.lock().unwrap().map_or(Ok(()), Err)
    }

    fn release(&self, shard: &str, generation: u64) -> Result<(), CopyFailure> {
        self.released
            .lock()
            .unwrap()
            .push((shard.to_owned(), generation));
        self.fail.lock().unwrap().map_or(Ok(()), Err)
    }

    fn begin(&self, shard: &str) {
        self.answers.lock().unwrap().push(format!("begin {shard}"));
    }

    fn end(&self, shard: &str) {
        if let Some(hook) = &*self.at_end.lock().unwrap() {
            hook();
        }
        self.answers.lock().unwrap().push(format!("end {shard}"));
    }
}

#[derive(Default)]
struct FakeState {
    draining: AtomicBool,
    invalid: AtomicBool,
    /// When set, the draining check asserts the request is in flight.
    watched: Mutex<Option<Arc<crate::copy_confirm::Activity>>>,
}

impl HolderState for FakeState {
    fn draining(&self) -> bool {
        if let Some(activity) = &*self.watched.lock().unwrap() {
            assert_eq!(activity.quiet_for(), None, "in flight before the check");
        }
        self.draining.load(Ordering::Relaxed)
    }

    fn self_valid(&self) -> bool {
        !self.invalid.load(Ordering::Relaxed)
    }
}

struct Fixture {
    state: Arc<Gated>,
    copier: Arc<FakeCopier>,
    node: Arc<FakeState>,
    record: Arc<GroupRecord>,
    holder: Holder,
    activity: Arc<Activity>,
}

fn fixture() -> Fixture {
    let state = Gated::new();
    let holdings = Holdings::claim(
        Arc::clone(&state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        "e1",
    )
    .unwrap();
    let record = Arc::new(GroupRecord::new(Arc::new(holdings)));
    let copier = Arc::new(FakeCopier::default());
    let node = Arc::new(FakeState::default());
    let activity = Arc::new(Activity::default());
    let holder = Holder::new(
        Arc::clone(&copier) as Arc<dyn CopyFiles>,
        Arc::clone(&record),
        Arc::clone(&node) as Arc<dyn HolderState>,
        Arc::clone(&activity),
    );
    Fixture {
        state,
        copier,
        node,
        record,
        holder,
        activity,
    }
}

fn ask(shard: u32) -> CopyConfirmRequest {
    CopyConfirmRequest {
        index_uuid: "uuid".to_owned(),
        index_name: Some("logs".to_owned()),
        shard,
        term: 1,
        generation: 1,
        files: vec![
            CopyFile {
                key: "k".to_owned(),
                offset: 0,
                len: 10
            };
            3
        ],
        ..CopyConfirmRequest::default()
    }
}

fn recorded(state: &Gated) -> Vec<String> {
    let mut names = Vec::new();
    Holdings::read(state, "b/", "node-1", &mut |s| names.push(s.to_owned())).unwrap();
    names.sort();
    names
}

fn refused(reason: Refusal) -> CopyConfirmResponse {
    CopyConfirmResponse::Refused(reason)
}

// docs/specs/ebs-copy-confirm AC-6
#[test]
fn ac6_a_confirmation_comes_after_every_file_is_copied_and_the_shard_recorded() {
    let f = fixture();
    let state = Arc::clone(&f.state);
    *f.copier.during.lock().unwrap() = Some(Box::new(move || {
        assert!(
            recorded(&state).is_empty(),
            "nothing recorded before the copy is done"
        );
    }));
    let answer = f.holder.confirm(&ask(3));
    assert_eq!(
        answer,
        CopyConfirmResponse::Confirmed {
            ephemeral_id: "e1".to_owned()
        }
    );
    assert_eq!(*f.copier.asked.lock().unwrap(), [("uuid/3".to_owned(), 3)]);
    let key = CommitKey {
        term: 1,
        generation: 1,
    };
    assert_eq!(*f.copier.shapes.lock().unwrap(), [(key, Files::Whole)]);
    let over = CopyConfirmRequest {
        base: Some((1, 0)),
        ..ask(3)
    };
    assert_eq!(f.holder.confirm(&over), answer);
    let base = CommitKey {
        term: 1,
        generation: 0,
    };
    assert_eq!(f.copier.shapes.lock().unwrap()[1], (key, Files::Over(base)));
    assert_eq!(recorded(&f.state), ["uuid/3"]);
    let swaps = f.state.swaps.load(Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&ask(3)), answer);
    assert_eq!(
        f.state.swaps.load(Ordering::Relaxed),
        swaps,
        "a shard recorded already: no write"
    );
}

// docs/specs/ebs-copy-confirm AC-7
#[test]
fn ac7_a_draining_or_invalid_holder_or_a_failed_copy_is_refused() {
    let f = fixture();
    f.node.draining.store(true, Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&ask(1)), refused(Refusal::Draining));
    f.node.draining.store(false, Ordering::Relaxed);
    f.node.invalid.store(true, Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&ask(1)), refused(Refusal::NotValid));
    assert!(
        f.copier.asked.lock().unwrap().is_empty(),
        "refused before copying"
    );
    f.node.invalid.store(false, Ordering::Relaxed);
    for (failure, reason) in [
        (CopyFailure::NoRoom, Refusal::NoRoom),
        (CopyFailure::Busy, Refusal::Busy),
        (CopyFailure::Failed, Refusal::CopyFailed),
        (CopyFailure::Stale, Refusal::Stale),
        (CopyFailure::NeedWhole, Refusal::NeedWhole),
    ] {
        *f.copier.fail.lock().unwrap() = Some(failure);
        assert_eq!(f.holder.confirm(&ask(1)), refused(reason));
    }
    assert!(
        recorded(&f.state).is_empty(),
        "a failed copy records nothing"
    );
    *f.copier.fail.lock().unwrap() = None;
    // Draining or losing validity while copying: recorded, never confirmed.
    for (flag, reason) in [
        (&f.node.draining, Refusal::Draining),
        (&f.node.invalid, Refusal::NotValid),
    ] {
        let node = Arc::clone(&f.node);
        let draining = std::ptr::eq(flag, &f.node.draining);
        *f.copier.during.lock().unwrap() = Some(Box::new(move || {
            if draining {
                node.draining.store(true, Ordering::Relaxed);
            } else {
                node.invalid.store(true, Ordering::Relaxed);
            }
        }));
        assert_eq!(f.holder.confirm(&ask(2)), refused(reason));
        flag.store(false, Ordering::Relaxed);
    }
    assert_eq!(recorded(&f.state), ["uuid/2"]);
}

// docs/specs/ebs-copy-confirm AC-8
#[test]
fn ac8_a_holder_whose_record_another_process_owns_confirms_nothing() {
    let f = fixture();
    assert!(matches!(
        f.holder.confirm(&ask(1)),
        CopyConfirmResponse::Confirmed { .. }
    ));
    let newer = Holdings::claim(
        Arc::clone(&f.state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        "e2",
    )
    .unwrap();
    assert_eq!(
        f.holder.confirm(&ask(1)),
        refused(Refusal::NotOwned),
        "a cached no-op still checks ownership"
    );
    newer.add("uuid/1").unwrap();
    assert_eq!(f.holder.confirm(&ask(5)), refused(Refusal::NotOwned));
    let cleared = Holdings::clear(&*f.state, "b/", "node-1", "e2", &|_: &str| true).unwrap();
    assert!(!cleared.live);
    assert_eq!(
        f.holder.confirm(&ask(1)),
        refused(Refusal::NotOwned),
        "a cleared record"
    );
}

fn handle(handler: &ConfirmHandler, message: &[u8]) -> Result<CopyConfirmResponse, String> {
    let variable = VariableHeader::default();
    let request = Request {
        action: COPY_CONFIRM_ACTION,
        variable: &variable,
        message,
        version: WireVersion::SHELL,
    };
    let mut reply = Vec::new();
    handler
        .handle(&request, &mut Output::new(&mut reply, 1 << 16))
        .map_err(|e| format!("{e:?}"))?;
    Ok(CopyConfirmResponse::read(&mut Input::new(&reply)).unwrap())
}

// docs/specs/ebs-copy-confirm AC-10
#[test]
fn ac10_the_handler_answers_with_the_holder_or_off_and_refuses_a_malformed_request() {
    let mut message = Vec::new();
    ask(4)
        .write(&mut Output::new(&mut message, 1 << 16))
        .unwrap();
    let off = ConfirmHandler::new(None);
    assert_eq!(handle(&off, &message), Ok(refused(Refusal::Off)));
    let f = fixture();
    let on = ConfirmHandler::new(Some(Arc::new(f.holder)));
    assert_eq!(
        handle(&on, &message),
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: "e1".to_owned()
        })
    );
    assert!(
        handle(&on, &message[..message.len() - 1])
            .unwrap_err()
            .contains("BAD_REQUEST")
    );
    assert_eq!(recorded(&f.state), ["uuid/4"]);
}

// docs/specs/ebs-drain AC-10
#[test]
fn ac10_a_request_is_in_flight_from_before_its_draining_check_to_its_answer() {
    let f = fixture();
    let activity = Arc::new(crate::copy_confirm::Activity::default());
    let holder = Holder::new(
        Arc::clone(&f.copier) as Arc<dyn CopyFiles>,
        Arc::clone(&f.record),
        Arc::clone(&f.node) as Arc<dyn HolderState>,
        Arc::clone(&activity),
    );
    let seen = Arc::clone(&activity);
    *f.copier.during.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(seen.quiet_for(), None, "in flight while copying");
    }));
    assert!(matches!(
        holder.confirm(&ask(0)),
        CopyConfirmResponse::Confirmed { .. }
    ));
    assert!(
        activity
            .quiet_for()
            .is_some_and(|q| q < std::time::Duration::from_secs(5)),
        "the confirmation restarts the quiet"
    );
    // Draining: refused, and nothing confirmed.
    let fresh = Arc::new(crate::copy_confirm::Activity::default());
    let holder = Holder::new(
        Arc::clone(&f.copier) as Arc<dyn CopyFiles>,
        Arc::clone(&f.record),
        Arc::clone(&f.node) as Arc<dyn HolderState>,
        Arc::clone(&fresh),
    );
    f.node.draining.store(true, Ordering::Relaxed);
    *f.node.watched.lock().unwrap() = Some(Arc::clone(&fresh));
    assert_eq!(holder.confirm(&ask(1)), refused(Refusal::Draining));
    assert_eq!(fresh.quiet_for(), Some(std::time::Duration::MAX));
}

// docs/specs/ebs-disk-weights AC-10
#[test]
fn a_release_is_applied_whatever_the_holder_stands_and_copies_nothing() {
    let f = fixture();
    let release = CopyConfirmRequest {
        generation: 9,
        files: Vec::new(),
        release: true,
        ..ask(3)
    };
    let confirmed = CopyConfirmResponse::Confirmed {
        ephemeral_id: "e1".to_owned(),
    };
    // Draining and not self-valid: still applied.
    f.node.draining.store(true, Ordering::Relaxed);
    f.node.invalid.store(true, Ordering::Relaxed);
    assert_eq!(f.holder.confirm(&release), confirmed);
    assert_eq!(
        *f.copier.released.lock().unwrap(),
        [("uuid/3".to_owned(), 9)]
    );
    assert!(f.copier.asked.lock().unwrap().is_empty(), "no copy");
    assert!(recorded(&f.state).is_empty(), "no record written");
    // A failed log answers a failure; a bad uuid is refused before it.
    *f.copier.fail.lock().unwrap() = Some(CopyFailure::Failed);
    assert_eq!(f.holder.confirm(&release), refused(Refusal::CopyFailed));
    let bad = CopyConfirmRequest {
        index_uuid: "a/b".to_owned(),
        ..release
    };
    assert_eq!(f.holder.confirm(&bad), refused(Refusal::CopyFailed));
    assert_eq!(f.copier.released.lock().unwrap().len(), 2);
}
