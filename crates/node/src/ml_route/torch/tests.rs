//! The worker over shell scripts that answer in canned frames: no libtorch is needed, and
//! each script is one way a worker behaves.

use super::*;
use std::path::{Path, PathBuf};
use std::time::Instant;

const HELLO: &str = r"\000\000\000\005\201\000\000\000\001";
const OK: &str = r"\000\000\000\001\202";
/// One output: no name, group 0, shape [1], INT64 [1].
const OUTPUTS: &str = r"\000\000\000\042\204\000\000\000\001\000\000\000\000\000\000\000\000\000\000\000\001\000\000\000\001\000\000\000\000\001\000\000\000\000\000\000\000\001";

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oss-torch-{tag}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A worker running `body` as a shell script, which writes its pid to `pid` first.
fn start(tag: &str, body: &str, call: Duration) -> Result<(Worker, PathBuf), String> {
    let dir = scratch(tag);
    let pid = dir.join("pid");
    let script = dir.join("worker.sh");
    std::fs::write(&script, format!("echo $$ > '{}'\n{body}\n", pid.display())).unwrap();
    let mut command = Command::new("sh");
    command.arg(&script).env_clear();
    Worker::start(
        command,
        Path::new("/model.pt"),
        Duration::from_secs(5),
        call,
    )
    .map(|w| (w, pid))
}

fn say(frames: &[&str]) -> String {
    frames.iter().map(|f| format!("printf '{f}'\n")).collect()
}

fn inputs() -> Vec<(String, Vec<i64>)> {
    vec![("input_ids".into(), vec![1, 2])]
}

fn alive(pid: &Path) -> bool {
    let mut buf = [0u8; 32];
    let n = std::io::Read::read(&mut std::fs::File::open(pid).unwrap(), &mut buf).unwrap();
    let pid = String::from_utf8_lossy(&buf[..n]).into_owned();
    Path::new(&format!("/proc/{}", pid.trim())).exists()
}

#[test]
fn a_worker_that_answers_gives_its_outputs() {
    let body = format!("{}exec sleep 30", say(&[HELLO, OK, OUTPUTS]));
    let (w, _) = start("ok", &body, Duration::from_secs(5)).expect("starts");
    let outs = w.forward(&inputs()).expect("answers");
    assert_eq!(outs.len(), 1);
    assert_eq!(outs[0].data, oss_ml::torch_proto::Data::I64(vec![1]));
}

#[test]
fn a_pass_that_takes_too_long_fails_and_the_worker_is_killed_and_reaped() {
    let body = format!("{}exec sleep 30", say(&[HELLO, OK]));
    let (w, pid) = start("slow", &body, Duration::from_millis(300)).expect("starts");
    assert!(alive(&pid));
    let began = Instant::now();
    let err = w.forward(&inputs()).unwrap_err();
    assert!(err.contains("took too long"), "{err}");
    assert!(began.elapsed() < Duration::from_secs(5));
    assert!(!alive(&pid), "the worker was killed and reaped");
    assert_eq!(
        w.forward(&inputs()).unwrap_err(),
        "the model worker has stopped"
    );
}

#[test]
fn dropping_the_worker_kills_its_process() {
    let body = format!("{}exec sleep 30", say(&[HELLO, OK]));
    let (w, pid) = start("drop", &body, Duration::from_secs(5)).expect("starts");
    assert!(alive(&pid));
    drop(w);
    assert!(!alive(&pid));
}

#[test]
fn a_worker_that_exits_mid_session_fails_the_pass_with_what_it_wrote() {
    let body = format!(
        "{}echo 'out of memory' >&2\nsleep 0.5\nexit 3",
        say(&[HELLO, OK])
    );
    let (w, _) = start("crash", &body, Duration::from_secs(5)).expect("starts");
    let err = w.forward(&inputs()).unwrap_err();
    assert!(err.contains("out of memory"), "{err}");
}

#[test]
fn a_frame_the_protocol_refuses_fails_the_pass_and_ends_the_worker() {
    // A frame of length 0, then a length past the bound.
    let body = format!(
        "{}printf '\\000\\000\\000\\000'\nexec sleep 30",
        say(&[HELLO, OK])
    );
    let (w, pid) = start("bad", &body, Duration::from_secs(5)).expect("starts");
    let err = w.forward(&inputs()).unwrap_err();
    assert!(err.contains("worker frame"), "{err}");
    assert!(!alive(&pid));
}

#[test]
fn a_worker_that_will_not_load_or_speaks_another_version_never_starts() {
    let load_fails = r"\000\000\000\007\203\000\000\000\002no";
    let err = start(
        "noload",
        &format!("{}exec sleep 30", say(&[HELLO, load_fails])),
        Duration::from_secs(5),
    )
    .err()
    .expect("refused");
    assert_eq!(err, "no");
    let other = r"\000\000\000\005\201\000\000\000\002";
    let err = start(
        "version",
        &format!("{}exec sleep 30", say(&[other])),
        Duration::from_secs(5),
    )
    .err()
    .expect("refused");
    assert_eq!(err, "the model worker speaks another protocol version");
    let err = start(
        "dies",
        "echo 'no libtorch' >&2\nexit 1",
        Duration::from_secs(5),
    )
    .err()
    .expect("refused");
    assert!(err.contains("no libtorch"), "{err}");
    let mut command = Command::new("/nonexistent/worker");
    command.env_clear();
    let err = Worker::start(
        command,
        Path::new("/m.pt"),
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .err()
    .expect("refused");
    assert!(err.starts_with("the model worker would not start"), "{err}");
}

#[test]
fn the_eighteenth_pass_is_refused_while_seventeen_wait() {
    let body = format!("{}exec sleep 30", say(&[HELLO, OK]));
    let (w, _) = start("busy", &body, Duration::from_secs(3)).expect("starts");
    let w = Arc::new(w);
    let held: Vec<_> = (0..QUEUE + 1)
        .map(|_| {
            let w = Arc::clone(&w);
            std::thread::spawn(move || w.forward(&inputs()))
        })
        .collect();
    let began = Instant::now();
    while w.pending.load(Ordering::SeqCst) < QUEUE + 1 {
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "the queue never filled"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(w.forward(&inputs()).unwrap_err(), BUSY);
    for h in held {
        assert!(h.join().unwrap().is_err());
    }
    assert_eq!(w.pending.load(Ordering::SeqCst), 0);
}
