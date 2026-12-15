//! Cross-process gateway lifecycle over a loopback object store.
use super::*;
#[test]
fn gateway_processes_acknowledge_independently() {
    use oss_blob::{Credentials, S3Config, S3Store, emulator::http::S3Server};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};
    use std::time::Duration;

    const PORT: &str = "OSS_TEST_GATEWAY_EMULATOR_PORT";
    let credentials = || Credentials::new("test-access", "test-secret");
    if let Ok(port) = std::env::var(PORT) {
        let port: u16 = port.parse().unwrap();
        let mut config = S3Config::new(
            &format!("http://127.0.0.1:{port}"),
            "test-bucket",
            "us-east-1",
            credentials(),
        );
        config.retry.max_attempts = 1;
        config.connect_timeout = Duration::from_millis(500);
        let s3 = S3Store::new(config).unwrap();
        let access = LiveStore::open(Arc::new(s3), "main/").unwrap().access();
        let active: Vec<_> = (0..32)
            .map(|_| access.enter("dev", "logs", "sam", false).unwrap())
            .collect();
        println!("GATEWAY_READY");
        std::io::stdout().flush().unwrap();
        let mut mode = [0];
        std::io::stdin().read_exact(&mut mode).unwrap();
        if mode[0] == 2 {
            assert!(access.accepting().is_err());
            assert!(access.enter("dev", "logs", "sam", false).is_err());
            std::process::exit(0);
        }
        assert!(!access.accepting().unwrap());
        drop(active);
        return;
    }
    let e = Arc::new(emulator());
    let server = S3Server::start(e.clone(), "test-bucket", "us-east-1", credentials()).unwrap();
    LiveStore::initialize(&*e, "main/").unwrap();
    let access = LiveStore::open(e.clone(), "main/").unwrap().access();
    access
        .set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let launch = || {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "live::logical::lifetime::process::gateway_processes_acknowledge_independently",
                "--nocapture",
            ])
            .env(
                PORT,
                server.endpoint().strip_prefix("http://127.0.0.1:").unwrap(),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        assert!(
            output
                .by_ref()
                .lines()
                .any(|line| line.unwrap().ends_with("GATEWAY_READY"))
        );
        move |mode| {
            child.stdin.take().unwrap().write_all(&[mode]).unwrap();
            std::io::copy(&mut output, &mut std::io::sink()).unwrap();
            assert!(child.wait().unwrap().success());
        }
    };
    let mut first = launch();
    let mut delayed = launch();
    assert!(
        access
            .set("dev", "logs", "sam", None, Duration::ZERO)
            .is_err()
    );
    first(1);
    let n = e.meter().total();
    let state = LiveStore::access_at(e.clone(), "main/")
        .unwrap()
        .status()
        .unwrap();
    assert_eq!(e.meter().total() - n, 2);
    assert_eq!(
        (state.phase, state.registrations, state.overflow),
        ("draining", 1, false)
    );
    assert!(!access.accepting().unwrap());
    delayed(1);
    assert!(access.accepting().unwrap());
    assert!(access.enter("dev", "logs", "sam", false).is_err());
    access
        .set("dev", "logs", "sam", Some(false), Duration::ZERO)
        .unwrap();
    let mut lost = launch();
    // Disconnect the child from storage before its next output check.
    drop(server);
    lost(2);
    let open = access.status().unwrap();
    assert_eq!(open.registrations, 1);
    assert!(access.finish_offline_drain(open.generation).is_err());
    assert!(
        access
            .set("dev", "logs", "sam", None, Duration::ZERO)
            .is_err()
    );
    assert!(access.finish_offline_drain(state.generation).is_err());
    let stranded = access.status().unwrap();
    assert_eq!(stranded.phase, "draining");
    let before = e.meter().total();
    access.finish_offline_drain(stranded.generation).unwrap();
    assert_eq!(e.meter().total() - before, 2);
    assert!(access.finish_offline_drain(stranded.generation).is_err());
    assert!(access.accepting().unwrap());
    assert!(access.enter("dev", "logs", "sam", false).is_err());
}

#[test]
fn gateway_capacity_leaves_space_to_revoke_and_rejoin() {
    use std::time::Duration;
    let (e, source, other) = setup();
    let admin = source.access();
    for i in 0..100 {
        admin
            .set(
                "stage",
                "logs",
                &format!("reader{i:060}"),
                Some(false),
                Duration::ZERO,
            )
            .unwrap();
    }
    assert!(admin.status().unwrap().overflow);
    let n = e.meter().total();
    let mut active = Vec::new();
    for _ in 0..6000 {
        match other.access().output() {
            Ok(ticket) => active.push(ticket),
            Err(BlobError::Conflict) => break,
            Err(e) => panic!("{e:?}"),
        }
    }
    let total = active.len();
    assert_eq!(total, 6000);
    assert!(e.meter().total() - n < (total as u64) * 5);
    assert_eq!(admin.status().unwrap().registrations, total);
    assert!(
        admin
            .set(
                "stage",
                "logs",
                &format!("reader{:060}", 99),
                None,
                Duration::ZERO
            )
            .is_err()
    );
    assert_eq!(admin.status().unwrap().phase, "draining");
    drop(active);
    assert!(admin.accepting().unwrap());
    assert!(
        admin
            .enter("stage", "logs", &format!("reader{:060}", 99), false)
            .is_err()
    );
    assert!(
        admin
            .enter("stage", "logs", &format!("reader{:060}", 98), false)
            .is_ok()
    );
}

/// Simulate an abrupt exit with destructors skipped, including the last permit.
#[test]
fn supervised_process_exit_reclaims_only_the_dead_owner() {
    use oss_blob::{Credentials, S3Config, S3Store, SwapOutcome, emulator::http::S3Server};
    use std::{process::Command, time::Duration};
    let credentials = || Credentials::new("test-access", "test-secret");
    const ENDPOINT: &str = "OSS_TEST_SUPERVISED_GATEWAY";
    const POLICY: &str = "OSS_TEST_WRITER";
    let marker = "main/security/roles/_version";
    if let Ok(endpoint) = std::env::var(ENDPOINT) {
        let store = S3Store::new(S3Config::new(
            &endpoint,
            "test-bucket",
            "us-east-1",
            credentials(),
        ))
        .unwrap();
        let live = LiveStore::open(Arc::new(store), "main/")
            .unwrap()
            .supervised()
            .unwrap();
        let a = live.access();
        if std::env::var_os(POLICY).is_some() {
            let _writer = a.fence(Duration::ZERO).unwrap();
            assert!(matches!(
                live.create_register(marker, b"changed").unwrap(),
                SwapOutcome::Applied(_)
            ));
            std::process::exit(23);
        }
        let _mount = live.mount("dev").unwrap();
        let _active = a.output().unwrap();
        assert!(
            a.set("dev", "logs", "reader", None, Duration::ZERO)
                .is_err()
        );
        assert!(!a.accepting().unwrap());
        std::process::exit(23);
    }
    let e = Arc::new(emulator());
    let server = S3Server::start(e.clone(), "test-bucket", "us-east-1", credentials()).unwrap();
    LiveStore::initialize_logical(&*e, "main/").unwrap();
    let source = LiveStore::open(e.clone(), "main/").unwrap();
    let source = source.recoverable();
    source.fork("dev", None, |_| panic!()).unwrap();
    let admin = source.access();
    admin
        .set("dev", "logs", "reader", Some(false), Duration::ZERO)
        .unwrap();
    let launch = |writer| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact","live::logical::lifetime::process::supervised_process_exit_reclaims_only_the_dead_owner","--nocapture"]).env(ENDPOINT,server.endpoint());
        if writer {
            command.env(POLICY, "yes");
        }
        assert_eq!(admin.supervise(&mut command).unwrap().code(), Some(23));
    };
    let survivor = source.access().output().unwrap();
    launch(false);
    let s = admin.status().unwrap();
    assert_eq!((s.phase, s.registrations), ("draining", 1));
    drop(survivor);
    assert!(admin.accepting().unwrap());
    assert!(admin.enter("dev", "logs", "reader", false).is_err());
    source.retire("dev").unwrap();
    source.purge("dev").unwrap();
    launch(true);
    let mut buf = [0; 7];
    assert!(source.read_register(marker, &mut buf).unwrap().is_some());
    assert_eq!(&buf, b"changed");
    assert!(admin.accepting().unwrap());
    drop(admin.fence(Duration::ZERO).unwrap());
}
