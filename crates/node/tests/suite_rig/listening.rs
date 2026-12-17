//! Starting the node binary as a process of its own on ports it binds
//! itself. A port the test picked and freed first can be taken by another
//! test before the process binds it; that process then never answers, and
//! the test fails 30 s later with nothing said (frozen_process, CI run
//! 50001421705).

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// How long a process has to print the address it listens on.
const LISTEN_WITHIN: Duration = Duration::from_secs(30);

/// Starts `command` (the node binary, its environment set but for its
/// addresses) on HTTP and transport ports it binds itself, and answers it
/// with the HTTP address it printed. What it says on stderr goes into the
/// failure message when it does not listen in time.
pub fn spawn_listening(mut command: Command, id: &str) -> (Child, SocketAddr) {
    let mut child = command
        .env("OSS_HTTP_ADDR", "127.0.0.1:0")
        .env("OSS_TRANSPORT_ADDR", "127.0.0.1:0")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the node binary starts");
    let stdout = child.stdout.take().expect("stdout");
    let stderr = child.stderr.take().expect("stderr");
    let (tx, rx) = mpsc::sync_channel::<SocketAddr>(1);
    std::thread::spawn(move || {
        // Read to the end, so the process never blocks on a full pipe.
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            if let Some(addr) = line
                .rsplit_once(" listening on ")
                .and_then(|(_, a)| a.trim().parse().ok())
            {
                let _ = tx.try_send(addr);
            }
        }
    });
    let said = Arc::new(Mutex::new(String::new()));
    {
        let said = Arc::clone(&said);
        std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                let mut said = said.lock().unwrap_or_else(PoisonError::into_inner);
                said.push_str(&line);
                said.push('\n');
            }
        });
    }
    let Ok(http) = rx.recv_timeout(LISTEN_WITHIN) else {
        let exited = child.try_wait().ok().flatten();
        let _ = child.kill();
        let _ = child.wait();
        let said = said.lock().unwrap_or_else(PoisonError::into_inner);
        panic!(
            "node {id} did not listen within {LISTEN_WITHIN:?} (exited: {exited:?}); it said:\n{said}"
        );
    };
    (child, http)
}
