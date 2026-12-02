//! docs/specs/job-framework AC-17: the `schedule.*` operations and the
//! `job_run` call, as bytes.

use std::sync::{Arc, Mutex};

use oss_ext::host::{Backend, HostError, NoBackend, Who};
use oss_ext::rest::CodecError;
use oss_ext::schedule::{
    JobRun, MAX_ID_BYTES, MAX_TENANT_BYTES, ScheduleBackend, ScheduleSink, decode_interval,
    decode_key, decode_put, decode_run, encode_interval, encode_key, encode_put, encode_run,
};

/// Remembers what it was asked and answers fixed values.
#[derive(Default)]
struct Sink(Mutex<Vec<String>>);

impl ScheduleSink for Sink {
    fn put(&self, who: &Who<'_>, kind: &str, id: &str, interval_s: u32) -> Result<(), HostError> {
        self.0.lock().expect("log").push(format!(
            "put {}/{}/{kind}/{id}/{interval_s}",
            who.plugin, who.tenant
        ));
        if id == "full" {
            return Err(HostError::Budget);
        }
        Ok(())
    }

    fn delete(&self, _: &Who<'_>, kind: &str, id: &str) -> Result<(), HostError> {
        self.0
            .lock()
            .expect("log")
            .push(format!("delete {kind}/{id}"));
        Ok(())
    }

    fn get(&self, _: &Who<'_>, kind: &str, id: &str) -> Result<u32, HostError> {
        self.0.lock().expect("log").push(format!("get {kind}/{id}"));
        if id == "gone" {
            return Err(HostError::Invalid);
        }
        Ok(60)
    }
}

fn who() -> Who<'static> {
    Who {
        plugin: "p",
        tenant: "t",
        grants: &[],
    }
}

fn backend() -> (ScheduleBackend, Arc<Sink>) {
    let sink = Arc::new(Sink::default());
    (
        ScheduleBackend::new(
            Arc::clone(&sink) as Arc<dyn ScheduleSink>,
            Arc::new(NoBackend),
        ),
        sink,
    )
}

#[test]
fn every_call_and_answer_round_trips() {
    assert_eq!(
        decode_put(&encode_put("monitor", "m-1", 60)).expect("put"),
        ("monitor".to_owned(), "m-1".to_owned(), 60)
    );
    assert_eq!(
        decode_key(&encode_key("monitor", "m 1")).expect("key"),
        ("monitor".to_owned(), "m 1".to_owned())
    );
    assert_eq!(decode_interval(&encode_interval(90)).expect("n"), 90);
    let run = JobRun {
        kind: "monitor".into(),
        tenant: "acme".into(),
        id: "m-1".into(),
        slot_start_ms: 1_700_000_000_000,
        slot_end_ms: 1_700_000_060_000,
    };
    assert_eq!(decode_run(&encode_run(&run)).expect("run"), run);
}

#[test]
fn bytes_that_are_not_a_call_are_refused() {
    let good = encode_put("k", "i", 5);
    assert_eq!(decode_put(&good[..good.len() - 1]), Err(CodecError::Short));
    let mut other = good.clone();
    other[0] = 2;
    assert_eq!(decode_put(&other), Err(CodecError::Version));
    let mut long = good;
    long.push(0);
    assert_eq!(decode_put(&long), Err(CodecError::Trailing));
    let huge = encode_key("k", &"x".repeat(MAX_ID_BYTES + 1));
    assert_eq!(decode_key(&huge), Err(CodecError::Bound));
    let bad = [1_u8, 2, 0, 0xff, 0xfe, 1, 0, b'i'];
    assert_eq!(decode_key(&bad), Err(CodecError::Text));
    // A run whose slot ends before it starts is not a run.
    let mut run = JobRun {
        kind: "k".into(),
        tenant: "t".into(),
        id: "i".into(),
        slot_start_ms: 10,
        slot_end_ms: 10,
    };
    assert_eq!(decode_run(&encode_run(&run)), Err(CodecError::Value));
    run.slot_end_ms = 11;
    assert!(decode_run(&encode_run(&run)).is_ok());
    // A zero interval is refused: a job with no period never runs.
    assert_eq!(decode_put(&encode_put("k", "i", 0)), Err(CodecError::Value));
}

#[test]
fn the_backend_serves_the_schedule_operations_and_defers_the_rest() {
    let (b, sink) = backend();
    b.call(&who(), "schedule.put", &encode_put("monitor", "m-1", 60))
        .expect("put");
    let n = b
        .call(&who(), "schedule.get", &encode_key("monitor", "m-1"))
        .expect("get");
    assert_eq!(decode_interval(&n).expect("n"), 60);
    b.call(&who(), "schedule.delete", &encode_key("monitor", "m-1"))
        .expect("delete");
    assert_eq!(
        *sink.0.lock().expect("log"),
        [
            "put p/t/monitor/m-1/60",
            "get monitor/m-1",
            "delete monitor/m-1"
        ]
    );
    assert_eq!(
        b.call(&who(), "state.get", &[]),
        Err(HostError::Unavailable)
    );
}

#[test]
fn a_refusal_of_the_sink_and_bad_bytes_are_the_hosts_errors() {
    let (b, _) = backend();
    assert_eq!(
        b.call(&who(), "schedule.put", &encode_put("k", "full", 5)),
        Err(HostError::Budget)
    );
    assert_eq!(
        b.call(&who(), "schedule.get", &encode_key("k", "gone")),
        Err(HostError::Invalid)
    );
    assert_eq!(
        b.call(&who(), "schedule.put", &[9]),
        Err(HostError::Invalid)
    );
}

#[test]
fn the_ceilings_are_inclusive() {
    let id = "i".repeat(MAX_ID_BYTES);
    assert!(decode_key(&encode_key("k", &id)).is_ok());
    let kind = "k".repeat(48);
    assert!(decode_key(&encode_key(&kind, "i")).is_ok());
    assert_eq!(
        decode_key(&encode_key(&"k".repeat(49), "i")),
        Err(CodecError::Bound)
    );
    let tenant = "t".repeat(MAX_TENANT_BYTES);
    let run = |tenant: &str| JobRun {
        kind: "k".into(),
        tenant: tenant.into(),
        id: "i".into(),
        slot_start_ms: 0,
        slot_end_ms: 1,
    };
    assert!(decode_run(&encode_run(&run(&tenant))).is_ok());
    assert_eq!(
        decode_run(&encode_run(&run(&"t".repeat(MAX_TENANT_BYTES + 1)))),
        Err(CodecError::Bound)
    );
    assert_eq!(decode_put(&encode_put("k", "i", 1)).expect("one").2, 1);
    assert_eq!(decode_interval(&[1, 1, 0]), Err(CodecError::Short));
}
