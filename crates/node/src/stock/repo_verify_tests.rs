//! A member verifying a repository (`docs/specs/stock-repository-verify`):
//! it reads what the manager wrote when it reads the repository, answers
//! empty when it does not, and fails by Java's exceptions when it should
//! read it and cannot.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use oss_blob::SourceRoots;
use oss_stock_cluster_state::customs::repositories::{CryptoMetadata, Repositories, Repository};
use oss_stock_cluster_state::{Map, SettingValue, Settings};
use oss_testkit::TempDir;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::frame::VariableHeader;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Output, TaskId};
use oss_transport::version::WireVersion;

use super::super::committed::Committed;
use super::super::data_plane::{Sources, test_state};
use super::repo_check::{Verdict, check};
use super::{VERIFY, Verify, read};

const SEED: &str = "q6tlFJQcRUS97oE_eOaE7Q";
const NODE: &str = "{rust-1}{abc}";

fn repository(kind: &str, settings: &[(&str, &str)]) -> Repository {
    let mut map = Map::new();
    for (key, value) in settings {
        map.insert((*key).to_owned(), SettingValue::String((*value).to_owned()));
    }
    Repository {
        name: "backups".into(),
        kind: kind.into(),
        settings: Settings(map),
        generation: 1,
        pending_generation: 1,
        crypto: None,
    }
}

/// A root directory holding repository `repo`, with the manager's
/// `master.dat` for `seed` under `base` holding `content`.
fn root_with(base: &str, seed: &str, content: &str) -> (TempDir, String) {
    let root = TempDir::new("repo-verify");
    let repo = root.path().join("repo");
    let tests = repo.join(base).join(format!("tests-{seed}"));
    std::fs::create_dir_all(&tests).unwrap();
    std::fs::write(tests.join("master.dat"), content).unwrap();
    let location = repo.canonicalize().unwrap().display().to_string();
    (root, location)
}

fn sources(root: &Path) -> Sources {
    Sources {
        roots: SourceRoots::parse(&root.display().to_string(), ""),
        s3: None,
    }
}

fn fs(location: &str) -> Repository {
    repository("fs", &[("location", location)])
}

#[test]
fn a_member_reading_the_managers_test_file_verifies_it() {
    let (root, location) = root_with("", SEED, SEED);
    assert_eq!(
        check(&fs(&location), SEED, &sources(root.path()), NODE),
        Verdict::Verified
    );
    // Under the repository's base path, as Java's fs repository puts it.
    let (root, location) = root_with("a/b", SEED, SEED);
    let based = repository("fs", &[("location", &location), ("base_path", "a/b")]);
    assert_eq!(
        check(&based, SEED, &sources(root.path()), NODE),
        Verdict::Verified
    );
    assert!(matches!(
        check(&fs(&location), SEED, &sources(root.path()), NODE),
        Verdict::Failed(_)
    ));
}

#[test]
fn a_member_set_up_to_read_the_repository_fails_what_it_cannot_read() {
    let (root, location) = root_with("", SEED, "another-seed");
    let Verdict::Failed(why) = check(&fs(&location), SEED, &sources(root.path()), NODE) else {
        panic!("a different seed fails");
    };
    assert_eq!(
        why,
        format!("Seed read from master.dat was [another-seed] but expected seed [{SEED}]")
    );
    let Verdict::Failed(why) = check(&fs(&location), "otherSeed", &sources(root.path()), NODE)
    else {
        panic!("no test file fails");
    };
    assert!(
        why.starts_with("a file written by cluster-manager to the store"),
        "{why}"
    );
    assert!(why.contains(NODE), "{why}");
    // A location under a root that is not a directory.
    let gone = root.path().canonicalize().unwrap().join("gone");
    let Verdict::Failed(why) = check(
        &fs(&gone.display().to_string()),
        SEED,
        &sources(root.path()),
        NODE,
    ) else {
        panic!("a missing location under a root fails");
    };
    assert!(why.contains("not a directory"), "{why}");
    // A token that is not one the manager sends is never a path.
    let Verdict::Failed(why) = check(&fs(&location), "../x", &sources(root.path()), NODE) else {
        panic!("a bad token fails");
    };
    assert!(why.contains("verification token"), "{why}");
}

#[test]
fn a_repository_the_member_does_not_read_is_not_checked() {
    let (root, location) = root_with("", SEED, "another-seed");
    let elsewhere = TempDir::new("repo-verify-other");
    let unchecked = |repo: &Repository, roots: &Path| {
        matches!(
            check(repo, SEED, &sources(roots), NODE),
            Verdict::Unchecked(_)
        )
    };
    // Outside the roots, relative, another type, s3 on an fs store.
    assert!(unchecked(&fs(&location), elsewhere.path()));
    assert!(unchecked(&fs("repo"), root.path()));
    assert!(unchecked(&repository("azure", &[]), root.path()));
    assert!(unchecked(
        &repository("s3", &[("bucket", "b")]),
        root.path()
    ));
    // What the manager writes no test file for, or puts elsewhere.
    for flag in ["system_repository", "prefix_mode_verification"] {
        let repo = repository("fs", &[("location", &location), (flag, "true")]);
        assert!(unchecked(&repo, root.path()), "{flag}");
    }
    let mut encrypted = fs(&location);
    encrypted.crypto = Some(CryptoMetadata {
        key_provider_name: "k".into(),
        key_provider_type: "aws-kms".into(),
        settings: Settings::default(),
    });
    assert!(unchecked(&encrypted, root.path()));
}

#[test]
fn a_read_only_repository_is_read_without_a_test_file() {
    let (root, location) = root_with("", SEED, SEED);
    let read_only = repository("fs", &[("location", &location), ("readonly", "true")]);
    // No index.latest: an empty repository, as Java reads it.
    assert_eq!(
        check(&read_only, "read-only", &sources(root.path()), NODE),
        Verdict::Verified
    );
    std::fs::write(Path::new(&location).join("index.latest"), [0u8; 8]).unwrap();
    assert_eq!(
        check(&read_only, "read-only", &sources(root.path()), NODE),
        Verdict::Verified
    );
}

fn verify(committed: &Arc<Committed>, root: &Path, deadline: Duration) -> Verify {
    Verify {
        node: NODE.to_owned(),
        committed: Arc::clone(committed),
        sources: Arc::new(sources(root)),
        reads: Arc::new(AtomicUsize::new(0)),
        deadline,
    }
}

fn ask(handler: &Verify, repository: &str, seed: &str) -> Result<(), RemoteException> {
    let mut message = Vec::new();
    let mut out = Output::new(&mut message, 1 << 10);
    TaskId::EMPTY.write(&mut out).unwrap();
    out.string(repository).unwrap();
    out.string(seed).unwrap();
    assert_eq!(
        read(&message).unwrap(),
        (repository.to_owned(), seed.to_owned())
    );
    let variable = VariableHeader::default();
    let request = Request {
        action: VERIFY,
        variable: &variable,
        message: &message,
        version: WireVersion::SHELL,
    };
    let mut answer = Vec::new();
    let result = handler.handle(&request, &mut Output::new(&mut answer, 1 << 10));
    assert!(answer.is_empty(), "an empty response");
    result
}

fn applied(repositories: Vec<Repository>) -> Arc<Committed> {
    let committed = Arc::new(Committed::default());
    let mut state = test_state(3, "rust-1", &[]);
    state.metadata.customs.insert(
        "repositories".to_owned(),
        Box::new(Repositories { repositories }),
    );
    committed.applied(Arc::new(state));
    committed
}

#[test]
fn the_handler_answers_empty_or_javas_repository_exceptions() {
    let (root, location) = root_with("", SEED, SEED);
    let committed = applied(vec![fs(&location)]);
    let handler = verify(&committed, root.path(), Duration::from_secs(10));
    assert_eq!(ask(&handler, "backups", SEED), Ok(()));
    let failed = ask(&handler, "backups", "otherSeed").unwrap_err();
    assert_eq!(failed.kind, Some(ExceptionKind::OpenSearch(120)));
    assert_eq!(failed.repository(), Some("backups"));
    assert!(
        failed
            .message
            .unwrap()
            .starts_with("[backups] a file written by cluster-manager")
    );
    let named = ask(&handler, "backups", "otherSeed").unwrap_err();
    assert!(
        named
            .message
            .unwrap()
            .contains(&format!("the store [{location}/]"))
    );
    let missing = ask(&handler, "other", SEED).unwrap_err();
    assert_eq!(missing.kind, Some(ExceptionKind::OpenSearch(107)));
    assert_eq!(missing.message.as_deref(), Some("[other] missing"));
    // A member not set up to read it answers empty.
    let elsewhere = TempDir::new("repo-verify-other");
    assert_eq!(
        ask(
            &verify(&committed, elsewhere.path(), Duration::from_secs(10)),
            "backups",
            SEED
        ),
        Ok(())
    );
    // A malformed request is an illegal argument.
    let variable = VariableHeader::default();
    let request = Request {
        action: VERIFY,
        variable: &variable,
        message: &[0],
        version: WireVersion::SHELL,
    };
    let bad = handler
        .handle(&request, &mut Output::new(&mut Vec::new(), 1 << 10))
        .unwrap_err();
    assert_eq!(bad.kind, Some(ExceptionKind::Jdk(6)));
}

/// A store that never answers (a FIFO nobody writes reads forever) fails
/// the verification at the deadline, and once checks pile up past their
/// deadlines the member answers at once.
#[cfg(unix)]
#[test]
fn a_store_that_never_answers_fails_at_the_deadline() {
    let (root, location) = root_with("", SEED, SEED);
    let fifo = Path::new(&location)
        .join(format!("tests-{SEED}"))
        .join("master.dat");
    std::fs::remove_file(&fifo).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let outside = TempDir::new("repo-verify-outside");
    let mut elsewhere = fs(&outside.path().to_string_lossy());
    elsewhere.name = "elsewhere".into();
    let committed = applied(vec![fs(&location), elsewhere]);
    let handler = verify(&committed, root.path(), Duration::from_millis(200));
    for _ in 0..4 {
        let failed = ask(&handler, "backups", SEED).unwrap_err();
        assert!(failed.message.unwrap().contains("did not answer"));
    }
    let failed = ask(&handler, "backups", SEED).unwrap_err();
    assert!(
        failed
            .message
            .unwrap()
            .contains("still wait on their stores")
    );
    // A repository the member does not read is still answered.
    assert_eq!(ask(&handler, "elsewhere", SEED), Ok(()));
    // Opening the FIFO to read and write never blocks; closing it ends
    // the hung reads, which give their places back.
    drop(
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&fifo)
            .unwrap(),
    );
    let until = std::time::Instant::now() + Duration::from_secs(10);
    while handler.reads.load(std::sync::atomic::Ordering::Acquire) > 0 {
        assert!(std::time::Instant::now() < until, "the reads never ended");
        std::thread::sleep(Duration::from_millis(10));
    }
}
