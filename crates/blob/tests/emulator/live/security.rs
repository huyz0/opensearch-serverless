//! A fork carries the source's security as of its cut, and each side then
//! changes its own copy (ADR 0216).
use super::*;

const ROLES: &str = "main/security/roles/_version";
const ROLE_DOC: &str = "main/security/roles/blob-abc";
const USERS_SHARD: &str = "main/shards/security/internalusers/0001/security/internalusers/_version";
const USER_DOC: &str = "main/shards/security/internalusers/0001/security/internalusers/blob-u1";

fn secured() -> (Arc<Emulator>, LiveStore) {
    let (e, s) = catalog();
    create(&s, ROLES, b"roles-1");
    put(&s, ROLE_DOC, b"role body");
    create(&s, USERS_SHARD, b"users-1");
    put(&s, USER_DOC, b"user body");
    (e, s)
}

#[test]
fn forks_carry_security_at_the_cut_and_diverge() {
    let (_, s) = secured();
    assert!(s.security_journaled());
    s.fork("cluster", None, |_| panic!()).unwrap();
    create(&s, "main/indices/logs", b"logs");
    s.fork("dev", Some("logs"), |_| Ok(())).unwrap();
    let source_gen = s
        .read_register(ROLES, &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    assert!(matches!(
        s.swap_register(ROLES, source_gen, b"roles-source").unwrap(),
        SwapOutcome::Applied(_)
    ));
    for name in ["cluster", "dev"] {
        let child = s.mount(name).unwrap();
        assert_eq!(read(&child, &ROLES[5..]), b"roles-1", "{name} sees the cut");
        assert_eq!(read(&child, &USERS_SHARD[5..]), b"users-1", "{name}");
        assert_eq!(
            get_all(&child, &ROLE_DOC[5..], ByteRange::Full).unwrap(),
            b"role body"
        );
        assert_eq!(
            get_all(&child, &USER_DOC[5..], ByteRange::Full).unwrap(),
            b"user body"
        );
    }
    let child = s.mount("cluster").unwrap();
    let g = child
        .read_register(&ROLES[5..], &mut [0; 64])
        .unwrap()
        .unwrap()
        .generation;
    assert!(matches!(
        child.swap_register(&ROLES[5..], g, b"roles-child").unwrap(),
        SwapOutcome::Applied(_)
    ));
    put(&child, "security/roles/blob-new", b"child role");
    assert_eq!(read(&child, &ROLES[5..]), b"roles-child");
    assert_eq!(read(&s, ROLES), b"roles-source", "the source keeps its own");
    assert!(s.head("main/security/roles/blob-new").unwrap().is_none());
    assert_eq!(read(&s.mount("dev").unwrap(), &ROLES[5..]), b"roles-1");
}

/// Strips the journaled-security line, as a source provisioned before
/// ADR 0216 has no such line.
fn legacy(e: &Emulator) {
    let marker = "main/branch-live-v1";
    let mut buf = vec![0; 256 << 10];
    let r = e.read_register(marker, &mut buf).unwrap().unwrap();
    let text = std::str::from_utf8(&buf[..r.len])
        .unwrap()
        .replace("~:security\n", "");
    assert!(matches!(
        e.swap_register(marker, r.generation, text.as_bytes())
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
}

#[test]
fn a_legacy_source_journals_its_security_once_before_forking() {
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(!s.security_journaled());
    create(&s, ROLES, b"roles-1");
    put(&s, ROLE_DOC, b"role body");
    assert_eq!(read(&*e, ROLES), b"roles-1", "kept in the backing store");
    assert!(matches!(
        s.fork("dev", None, |_| panic!()),
        Err(BlobError::InvalidArgument(_))
    ));
    assert_eq!(s.journal_security().unwrap(), 2);
    assert!(s.security_journaled());
    assert_eq!(s.journal_security().unwrap(), 0, "once");
    let reopened = LiveStore::open(e.clone(), "main/").unwrap();
    assert!(reopened.security_journaled());
    assert_eq!(read(&reopened, ROLES), b"roles-1");
    reopened.fork("dev", None, |_| panic!()).unwrap();
    let child = reopened.mount("dev").unwrap();
    assert_eq!(read(&child, &ROLES[5..]), b"roles-1");
    assert_eq!(
        get_all(&child, &ROLE_DOC[5..], ByteRange::Full).unwrap(),
        b"role body"
    );
}

#[test]
fn an_interrupted_copy_converges_and_odd_keys_are_refused() {
    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    create(&s, ROLES, b"roles-1");
    e.fail_next(S3Op::Put, 1);
    assert!(s.journal_security().is_err());
    assert!(!s.security_journaled());
    assert_eq!(s.journal_security().unwrap(), 1);
    assert_eq!(read(&s, ROLES), b"roles-1");

    let (e, _) = catalog();
    legacy(&e);
    let s = LiveStore::open(e.clone(), "main/").unwrap();
    put(&s, "main/security/roles/stray", b"x");
    assert!(s.journal_security().is_err());
    assert!(!s.security_journaled());
}
