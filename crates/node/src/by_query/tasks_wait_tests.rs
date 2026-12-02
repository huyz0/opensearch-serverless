use std::time::{Duration, Instant};

use oss_rest::RestError;

use super::*;

/// The tests share the node-wide slot count and maximum.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn running() -> Result<(u16, String), RestError> {
    Ok((200, r#"{"completed":false,"task":{}}"#.to_owned()))
}

#[test]
fn a_wait_answers_when_the_task_has_ended_and_not_before() {
    let _serial = serial();
    let mut reads = 0;
    let (status, body) = wait_for("n:1", Duration::from_secs(5), || {
        reads += 1;
        if reads < 3 {
            running()
        } else {
            Ok((200, r#"{"completed":true,"task":{}}"#.to_owned()))
        }
    })
    .expect("ended");
    assert_eq!((status, reads), (200, 3));
    assert!(ended(&body));
}

#[test]
fn a_wait_past_its_deadline_is_a_504_timeout_exception_naming_the_task() {
    let _serial = serial();
    let started = Instant::now();
    let error = wait_for("n:7", Duration::from_millis(250), running).expect_err("timeout");
    assert_eq!(error.status(), 504);
    let mut out = Vec::new();
    let _ = error.write_body(&mut out);
    let text = String::from_utf8(out).expect("utf8");
    assert!(text.contains("timeout_exception"), "{text}");
    assert!(
        text.contains("Timed out waiting for completion of [n:7]"),
        "{text}"
    );
    assert!(started.elapsed() >= Duration::from_millis(250));
}

#[test]
fn a_refusal_is_answered_at_once_but_a_503_is_retried_until_the_deadline() {
    let _serial = serial();
    let mut reads = 0;
    let error = wait_for("n:1", Duration::from_secs(5), || {
        reads += 1;
        Err(RestError::simple(404, "gone"))
    })
    .expect_err("404");
    assert_eq!((error.status(), reads), (404, 1));
    let mut reads = 0;
    let error = wait_for("n:1", Duration::from_millis(300), || {
        reads += 1;
        Err(RestError::simple(503, "no answer"))
    })
    .expect_err("503");
    assert_eq!(error.status(), 503);
    assert!(reads >= 2, "{reads}");
    // A body that is not a 200 is the answer.
    let got =
        wait_for("n:1", Duration::from_secs(1), || Ok((404, "x".to_owned()))).expect("answer");
    assert_eq!(got.0, 404);
}

#[test]
fn the_timeout_is_clamped_to_the_node_maximum_and_a_slot_is_released_on_every_exit() {
    let _serial = serial();
    set_wait_max_secs(1);
    let started = Instant::now();
    let _ = wait_for("n:1", Duration::from_secs(3600), running);
    let took = started.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(3),
        "{took:?}"
    );
    set_wait_max_secs(300);
    // Every exit above released its slot: a full set of slots is then taken
    // and the next is refused with 429; dropping one frees it.
    let held: Vec<Slot> = (0..MAX_WAITERS)
        .map(|_| Slot::take().expect("slot"))
        .collect();
    assert_eq!(
        wait_for("n:1", Duration::ZERO, running)
            .expect_err("full")
            .status(),
        429
    );
    drop(held);
    assert_eq!(
        wait_for("n:1", Duration::ZERO, running)
            .expect_err("room")
            .status(),
        504
    );
}
